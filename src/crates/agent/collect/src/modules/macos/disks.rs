// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks, from the statistics that their drivers keep in the registry of IOKit.

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use nd_sys::macos::iokit;

use super::macos_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Failure, Instance, Module, ModuleDef, Start, Table,
    Value, dim,
};

pub(super) const MODULE: ModuleDef = macos_module("iokit", "iokit", "iokit", Start::Module(start));

/// What the driver of a drive has counted. Times are in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counters {
    read_bytes: u64,
    written_bytes: u64,
    reads: u64,
    writes: u64,
    read_time: u64,
    write_time: u64,
    read_latent_time: u64,
    write_latent_time: u64,
}

impl Counters {
    fn all(&self) -> [u64; 8] {
        [
            self.read_bytes,
            self.written_bytes,
            self.reads,
            self.writes,
            self.read_time,
            self.write_time,
            self.read_latent_time,
            self.write_latent_time,
        ]
    }

    /// Whether these can be what `before` became: counters only grow.
    fn follow(&self, before: &Self) -> bool {
        self.all()
            .iter()
            .zip(before.all())
            .all(|(now, before)| *now >= before)
    }
}

#[derive(Clone, Debug)]
struct Drive {
    /// Of the driver in the registry: another one has taken the name when it differs.
    id: u64,
    /// The BSD name, as `disk0`.
    name: String,
    counters: Counters,
}

/// The drives that have a disk with a name and statistics.
fn drives() -> io::Result<Vec<Drive>> {
    let drivers = iokit::services(c"IOBlockStorageDriver")?;
    // a drive that goes away meanwhile lacks something, and is left out
    let drive = |driver: &iokit::Entry| {
        let children = driver.children().ok()?;
        let media = children.iter().find(|child| child.is_a(c"IOMedia"))?;
        let name = media.property("BSD Name")?.text()?.to_owned();
        let statistics = driver.property("Statistics")?;
        let table = statistics.table()?;
        let count = |key| table.unsigned(key).unwrap_or(0);
        Some(Drive {
            id: driver.id()?,
            name,
            counters: Counters {
                read_bytes: count("Bytes (Read)"),
                written_bytes: count("Bytes (Write)"),
                reads: count("Operations (Read)"),
                writes: count("Operations (Write)"),
                read_time: count("Total Time (Read)"),
                write_time: count("Total Time (Write)"),
                read_latent_time: count("Latency Time (Read)"),
                write_latent_time: count("Latency Time (Write)"),
            },
        })
    };
    Ok(drivers.iter().filter_map(drive).collect())
}

/// Two samples of one drive. What is computed from both needs both.
struct Sample {
    now: Counters,
    /// With the time between the two.
    before: Option<(Counters, Duration)>,
}

impl Sample {
    fn compared(&self, per: impl FnOnce(&Counters, &Counters, Duration) -> u64) -> Value {
        Value::or_absent(
            self.before
                .as_ref()
                .map(|(before, elapsed)| per(&self.now, before, *elapsed)),
        )
    }

    /// The growth of `amount` for each operation that `operations` counted meanwhile.
    fn each(&self, amount: fn(&Counters) -> u64, operations: fn(&Counters) -> u64) -> Value {
        self.compared(|now, before, _| {
            let grown = amount(now).saturating_sub(amount(before));
            let count = operations(now).saturating_sub(operations(before));
            grown.checked_div(count).unwrap_or(0)
        })
    }

    /// Whole percent of the time between the samples. The times of requests that ran together add up, so it is cut.
    fn utilization(&self) -> Value {
        let busy = |c: &Counters| c.read_time.saturating_add(c.write_time);
        match &self.before {
            Some((_, elapsed)) if elapsed.is_zero() => Value::Gap,
            _ => self.compared(|now, before, elapsed| {
                let grown = u128::from(busy(now).saturating_sub(busy(before)));
                u64::try_from(grown * 100 / elapsed.as_nanos().max(1))
                    .unwrap_or(100)
                    .min(100)
            }),
        }
    }
}

fn reading_time(c: &Counters) -> u64 {
    c.read_time.saturating_add(c.read_latent_time)
}

fn writing_time(c: &Counters) -> u64 {
    c.write_time.saturating_add(c.write_latent_time)
}

const fn of_disk(base: ChartDef<Sample>) -> ChartDef<Sample> {
    ChartDef { id: "{}", ..base }
}

static CHARTS: [ChartDef<Sample>; 7] = [
    of_disk(ChartDef {
        type_id: "disk",
        context: "disk.io",
        family: "io",
        title: "Disk I/O Bandwidth",
        units: "KiB/s",
        priority: 2000,
        dims: &[
            dim("reads")
                .scale(1, 1024)
                .incremental(|s: &Sample| s.now.read_bytes.into()),
            dim("writes")
                .scale(-1, 1024)
                .incremental(|s: &Sample| s.now.written_bytes.into()),
        ],
        ..ChartDef::AREA
    }),
    of_disk(ChartDef {
        type_id: "disk_ops",
        context: "disk.ops",
        family: "ops",
        title: "Disk Completed I/O Operations",
        units: "operations/s",
        priority: 2010,
        dims: &[
            dim("reads").incremental(|s: &Sample| s.now.reads.into()),
            dim("writes")
                .scale(-1, 1)
                .incremental(|s: &Sample| s.now.writes.into()),
        ],
        ..ChartDef::LINE
    }),
    of_disk(ChartDef {
        type_id: "disk_util",
        context: "disk.util",
        family: "utilization",
        title: "Disk Utilization Time",
        units: "% of time working",
        priority: 2040,
        dims: &[dim("utilization").absolute(Sample::utilization)],
        ..ChartDef::AREA
    }),
    of_disk(ChartDef {
        type_id: "disk_iotime",
        context: "disk.iotime",
        family: "utilization",
        title: "Disk Total I/O Time",
        units: "milliseconds/s",
        priority: 2090,
        dims: &[
            dim("reads")
                .scale(1, 1_000_000)
                .incremental(|s: &Sample| reading_time(&s.now).into()),
            dim("writes")
                .scale(-1, 1_000_000)
                .incremental(|s: &Sample| writing_time(&s.now).into()),
        ],
        ..ChartDef::LINE
    }),
    of_disk(ChartDef {
        type_id: "disk_await",
        context: "disk.await",
        family: "latency",
        title: "Average Completed I/O Operation Time",
        units: "milliseconds/operation",
        priority: 2050,
        dims: &[
            dim("reads")
                .scale(1, 1_000_000)
                .absolute(|s: &Sample| s.each(reading_time, |c| c.reads)),
            dim("writes")
                .scale(-1, 1_000_000)
                .absolute(|s: &Sample| s.each(writing_time, |c| c.writes)),
        ],
        ..ChartDef::LINE
    }),
    of_disk(ChartDef {
        type_id: "disk_avgsz",
        context: "disk.avgsz",
        family: "io",
        title: "Average Completed I/O Operation Bandwidth",
        units: "KiB/operation",
        priority: 2060,
        dims: &[
            dim("reads")
                .scale(1, 1024)
                .absolute(|s: &Sample| s.each(|c| c.read_bytes, |c| c.reads)),
            dim("writes")
                .scale(-1, 1024)
                .absolute(|s: &Sample| s.each(|c| c.written_bytes, |c| c.writes)),
        ],
        ..ChartDef::AREA
    }),
    of_disk(ChartDef {
        type_id: "disk_svctm",
        context: "disk.svctm",
        family: "latency",
        title: "Average Service Time",
        units: "milliseconds/operation",
        priority: 2070,
        dims: &[dim("svctm").scale(1, 1_000_000).absolute(|s: &Sample| {
            s.each(
                |c| c.read_time.saturating_add(c.write_time),
                |c| c.reads.saturating_add(c.writes),
            )
        })],
        ..ChartDef::LINE
    }),
];

/// All drives together, in bytes.
#[derive(Clone, Copy, Default)]
struct Total {
    read: u64,
    written: u64,
}

static SYSTEM: [ChartDef<Total>; 1] = [ChartDef {
    type_id: "system",
    id: "io",
    family: "disk",
    title: "Disk I/O",
    units: "KiB/s",
    priority: 150,
    dims: &[
        dim("in")
            .scale(1, 1024)
            .incremental(|t: &Total| t.read.into()),
        dim("out")
            .scale(-1, 1024)
            .incremental(|t: &Total| t.written.into()),
    ],
    ..ChartDef::AREA
}];

/// The sum grows by what each drive grew since it was seen first: it does not fall when a drive goes, and does not jump
/// when one comes with all that it has counted.
#[derive(Default)]
struct Sum {
    total: Total,
    /// What each drive had counted, by its id.
    counted: HashMap<u64, (u64, u64)>,
}

impl Sum {
    fn add(&mut self, drives: &[Drive]) -> Total {
        let mut counted = HashMap::with_capacity(drives.len());
        for drive in drives {
            let (read, written) = (drive.counters.read_bytes, drive.counters.written_bytes);
            if let Some(before) = self.counted.get(&drive.id) {
                let read = read.saturating_sub(before.0);
                let written = written.saturating_sub(before.1);
                self.total.read = self.total.read.wrapping_add(read);
                self.total.written = self.total.written.wrapping_add(written);
            }
            counted.insert(drive.id, (read, written));
        }
        self.counted = counted;
        self.total
    }
}

struct Disk {
    charts: Charts<Sample>,
    /// The last sample, with the id of its drive and the time.
    before: Option<(u64, Counters, Duration)>,
}

impl Device for Disk {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Disk {
    fn update(&mut self, cx: &Cx<'_>, drive: &Drive) {
        let now = drive.counters;
        let before = match self.before.take() {
            Some((id, counters, at)) if id == drive.id && now.follow(&counters) => {
                Some((counters, cx.tick.uptime.saturating_sub(at)))
            }
            Some(_) => {
                self.charts.restart_rates();
                None
            }
            None => None,
        };
        self.charts.update(cx, &Sample { now, before });
        self.before = Some((drive.id, now, cx.tick.uptime));
    }
}

struct Disks<S> {
    source: S,
    table: Table<Sample>,
    system: Charts<Total>,
    sum: Sum,
    disks: Devices<String, Disk>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    start_with(env, drives)
}

fn start_with(
    env: &Env,
    source: impl FnMut() -> io::Result<Vec<Drive>> + Send + 'static,
) -> Result<Box<dyn Module>, Failure> {
    if !env.options().boolean("disk i/o", true) {
        return Err(Failure::disable("disk i/o is switched off"));
    }
    Ok(Box::new(Disks {
        source,
        table: env.table(&CHARTS),
        system: env.table(&SYSTEM).charts(Instance::default()),
        sum: Sum::default(),
        disks: Devices::default(),
    }))
}

impl<S: FnMut() -> io::Result<Vec<Drive>> + Send> Module for Disks<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let drives = (self.source)()?;
        let total = self.sum.add(&drives);
        let Self { table, disks, .. } = self;
        disks.scan(|scan| {
            for drive in &drives {
                let name = drive.name.as_str();
                let new = || {
                    let instance = Instance::new(name).label("device", name);
                    let mut charts = table.charts(instance);
                    // a drive that comes back finds its old charts
                    charts.restart_rates();
                    Disk {
                        charts,
                        before: None,
                    }
                };
                scan.visit(name, new).update(cx, drive);
            }
            Ok::<(), Failure>(())
        })?;
        self.system.update(cx, &total);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::Rig;

    fn drive(id: u64, name: &str, read_bytes: u64, reads: u64) -> Drive {
        Drive {
            id,
            name: name.to_owned(),
            counters: Counters {
                read_bytes,
                reads,
                read_time: reads * 2_000_000,
                ..Counters::default()
            },
        }
    }

    /// Each dimension of a chart with its last value.
    fn last(rig: &Rig, id: &str) -> Vec<Option<i64>> {
        let charts = rig.recorder.charts();
        let values = charts[id].dimensions.iter().map(|d| d.value);
        values.collect()
    }

    #[test]
    fn drives_come_change_go_and_fail() {
        type Answer = Arc<Mutex<Option<Vec<Drive>>>>;
        let answer: Answer = Arc::default();
        let seen = answer.clone();
        let source = move || {
            seen.lock()
                .unwrap()
                .clone()
                .ok_or_else(|| io::Error::other("no"))
        };
        let none: [(&str, &str, &str); 0] = [];
        let mut rig = Rig::start_with(&MODULE, std::path::Path::new(""), none, |env| {
            start_with(env, source)
        })
        .unwrap();
        let give = |rig: &mut Rig, drives| {
            *answer.lock().unwrap() = drives;
            rig.after(1)
        };

        give(&mut rig, Some(vec![drive(1, "disk0", 4096, 10)])).unwrap();
        let charts = rig.recorder.charts();
        // what needs two samples is not there yet
        assert!(charts.contains_key("disk.disk0") && !charts.contains_key("disk_await.disk0"));

        let both = vec![drive(1, "disk0", 12288, 12), drive(2, "disk4", 1 << 30, 5)];
        give(&mut rig, Some(both)).unwrap();
        assert_eq!(last(&rig, "disk_await.disk0"), [Some(2_000_000), Some(0)]);
        assert_eq!(last(&rig, "disk_avgsz.disk0"), [Some(4096), Some(0)]);
        assert_eq!(last(&rig, "disk_svctm.disk0"), [Some(2_000_000)]);
        assert_eq!(last(&rig, "disk_util.disk0"), [Some(0)]);
        // a new drive adds nothing of what it counted before
        assert_eq!(last(&rig, "system.io"), [Some(8192), Some(0)]);

        assert!(give(&mut rig, None).is_err());
        assert!(!rig.recorder.charts()["disk.disk4"].obsolete);

        // another drive under the old name, and one drive gone
        give(&mut rig, Some(vec![drive(3, "disk0", 100, 1)])).unwrap();
        assert!(rig.recorder.charts()["disk.disk4"].obsolete);
        let charts = rig.recorder.charts();
        // its counters begin anew: no rate, and nothing that compares two samples
        assert_eq!(charts["disk.disk0"].restarts, 2);
        assert_eq!(charts["disk_await.disk0"].updates, 1);
        assert_eq!(last(&rig, "system.io"), [Some(8192), Some(0)]);
    }

    #[test]
    fn busy_time_is_a_part_of_the_time_between_samples() {
        let before = Counters::default();
        let now = Counters {
            read_time: 300_000_000,
            write_time: 55_000_000,
            ..before
        };
        let of = |millis| Sample {
            now,
            before: Some((before, Duration::from_millis(millis))),
        };
        assert_eq!(of(1000).utilization(), Value::Is(35));
        assert_eq!(of(100).utilization(), Value::Is(100));
        assert_eq!(of(0).utilization(), Value::Gap);
        assert!(now.follow(&before) && !before.follow(&now));
    }

    #[test]
    fn the_switch_leaves_no_chart_of_disks() {
        let off = [("plugin:macos:iokit", "disk i/o", "no")];
        assert!(Rig::start(&MODULE, std::path::Path::new(""), off).is_err());
    }

    #[test]
    fn the_disks_of_this_mac_answer() {
        let drives = drives().unwrap();
        let first = drives.iter().find(|d| d.name == "disk0").unwrap();
        assert!(first.counters.read_bytes > 0 && first.counters.reads > 0);
    }
}
