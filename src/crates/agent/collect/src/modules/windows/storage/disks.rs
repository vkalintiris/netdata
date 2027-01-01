// SPDX-License-Identifier: GPL-3.0-or-later
//! The physical disks, and all of them together.

use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::system;
use crate::{
    ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim,
    modules::{
        common::probe::{Call, Prober, Wait},
        windows::{Collector, Env},
    },
};

static PHYSICAL_DISK: Object = Object {
    name: "PhysicalDisk",
    counters: &[
        "Disk Read Bytes/sec",
        "Disk Write Bytes/sec",
        "Disk Reads/sec",
        "Disk Writes/sec",
        "Current Disk Queue Length",
        "% Disk Time",
        "% Idle Time",
        "% Disk Read Time",
        "% Disk Write Time",
        "Avg. Disk sec/Read",
        "Avg. Disk sec/Write",
        "Avg. Disk sec/Transfer",
        "Avg. Disk Bytes/Read",
        "Avg. Disk Bytes/Write",
        "Split IO/Sec",
    ],
};

/// Windows counts time in units of 100 ns.
fn milliseconds(disk: &Row, counter: &str) -> Value {
    Value::or_gap(disk.sample(counter).map(|time| time.value / 10_000))
}
/// From seconds to thousandths of a millisecond, for a dimension with the divisor 1000.
fn latency(disk: &Row, counter: &str) -> Value {
    disk.scaled(counter, 1_000_000.0)
}
fn utilization(disk: &Row) -> Value {
    let idle = disk.value("% Idle Time");
    Value::or_gap(idle.map(|percent| 100 - (percent as i64).clamp(0, 100)))
}

const CHART: ChartDef<Row> = ChartDef {
    id: "{}",
    ..ChartDef::LINE
};
const AREA: ChartDef<Row> = ChartDef {
    id: "{}",
    ..ChartDef::AREA
};

/// As `common::DISK`, but the plugin is another, and C has no options for them on Windows.
static DISK: [ChartDef<Row>; 10] = [
    ChartDef {
        type_id: "disk",
        context: "disk.io",
        family: "io",
        title: "Disk I/O Bandwidth",
        units: "KiB/s",
        priority: 2000,
        dims: &[
            dim("reads")
                .scale(1, 1024)
                .incremental(|d: &Row| d.raw("Disk Read Bytes/sec")),
            dim("writes")
                .scale(-1, 1024)
                .incremental(|d: &Row| d.raw("Disk Write Bytes/sec")),
        ],
        ..AREA
    },
    ChartDef {
        type_id: "disk_ops",
        context: "disk.ops",
        family: "ops",
        title: "Disk Completed I/O Operations",
        units: "operations/s",
        priority: 2010,
        dims: &[
            dim("reads").incremental(|d: &Row| d.raw("Disk Reads/sec")),
            dim("writes")
                .scale(-1, 1)
                .incremental(|d: &Row| d.raw("Disk Writes/sec")),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_util",
        context: "disk.util",
        family: "utilization",
        title: "Disk Utilization Time",
        units: "% of time working",
        priority: 2040,
        dims: &[dim("utilization").absolute(utilization)],
        ..AREA
    },
    ChartDef {
        type_id: "disk_busy",
        context: "disk.busy",
        family: "utilization",
        title: "Disk Busy Time",
        units: "milliseconds",
        priority: 2030,
        dims: &[dim("busy").incremental(|d: &Row| milliseconds(d, "% Disk Time"))],
        ..AREA
    },
    ChartDef {
        type_id: "disk_iotime",
        context: "disk.iotime",
        family: "utilization",
        title: "Disk Total I/O Time",
        units: "milliseconds/s",
        priority: 2090,
        dims: &[
            dim("reads").incremental(|d: &Row| milliseconds(d, "% Disk Read Time")),
            dim("writes")
                .scale(-1, 1)
                .incremental(|d: &Row| milliseconds(d, "% Disk Write Time")),
        ],
        ..AREA
    },
    ChartDef {
        type_id: "disk_qops",
        context: "disk.qops",
        family: "ops",
        title: "Disk Current I/O Operations",
        units: "operations",
        priority: 2015,
        dims: &[dim("operations").absolute(|d: &Row| d.raw("Current Disk Queue Length"))],
        ..CHART
    },
    ChartDef {
        type_id: "disk_await",
        context: "disk.await",
        family: "latency",
        title: "Average Completed I/O Operation Time",
        units: "milliseconds/operation",
        priority: 2050,
        dims: &[
            dim("reads")
                .scale(1, 1000)
                .absolute(|d: &Row| latency(d, "Avg. Disk sec/Read")),
            dim("writes")
                .scale(-1, 1000)
                .absolute(|d: &Row| latency(d, "Avg. Disk sec/Write")),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_svctm",
        context: "disk.svctm",
        family: "latency",
        title: "Average Service Time",
        units: "milliseconds/operation",
        priority: 2070,
        dims: &[dim("svctm")
            .scale(1, 1000)
            .absolute(|d: &Row| latency(d, "Avg. Disk sec/Transfer"))],
        ..CHART
    },
    ChartDef {
        type_id: "disk_avgsz",
        context: "disk.avgsz",
        family: "io",
        title: "Average Completed I/O Operation Bandwidth",
        units: "KiB/operation",
        priority: 2060,
        dims: &[
            dim("reads")
                .scale(1, 1024)
                .absolute(|d: &Row| d.scaled("Avg. Disk Bytes/Read", 1.0)),
            dim("writes")
                .scale(-1, 1024)
                .absolute(|d: &Row| d.scaled("Avg. Disk Bytes/Write", 1.0)),
        ],
        ..AREA
    },
    ChartDef {
        type_id: "disk_split",
        context: "disk.split",
        family: "iops",
        title: "Split I/O Operations",
        units: "operations/s",
        priority: 2096,
        dims: &[dim("discards").incremental(|d: &Row| d.raw("Split IO/Sec"))],
        ..CHART
    },
];

static SYSTEM_IO: [ChartDef<Row>; 1] = [ChartDef {
    type_id: "system",
    id: "io",
    family: "disk",
    title: "Disk I/O",
    units: "KiB/s",
    priority: 150,
    dims: &[
        dim("in")
            .named("reads")
            .scale(1, 1024)
            .incremental(|all: &Row| all.raw("Disk Read Bytes/sec")),
        dim("out")
            .named("writes")
            .scale(-1, 1024)
            .incremental(|all: &Row| all.raw("Disk Write Bytes/sec")),
    ],
    ..ChartDef::AREA
}];

/// The number of a disk and its model.
pub(super) type Model = (u32, String);
type AskModels = fn() -> io::Result<Vec<Model>>;

/// A disk whose model is not known is asked for again after this time.
const ASK_AGAIN: Duration = Duration::from_secs(60);

/// The models of the disks. They are asked for on a thread of their own, as a disk may not answer; the labels come later
/// then.
struct Models {
    prober: Prober<AskModels>,
    call: Option<Call<Vec<Model>>>,
    known: HashMap<u32, String>,
    ask_at: Duration,
    error_shown: bool,
}

impl Models {
    fn new(env: &Env, ask: AskModels) -> Self {
        Self {
            prober: Prober::new(Arc::new(ask), env.stop().clone(), 1),
            call: None,
            known: HashMap::new(),
            ask_at: Duration::ZERO,
            error_shown: false,
        }
    }

    /// Takes what came, and asks when a disk needs it.
    fn refresh(&mut self, now: Duration, disks: &[u32]) {
        // another disk may get the number of one that is gone
        self.known.retain(|number, _| disks.contains(number));
        match self.call.take().map(|call| call.wait(Instant::now())) {
            Some(Wait::Done(Ok(models), _)) => {
                self.error_shown = false;
                let wanted = models.into_iter().filter(|(n, _)| disks.contains(n));
                self.known.extend(wanted);
            }
            Some(Wait::Done(Err(error), _)) => {
                if !std::mem::replace(&mut self.error_shown, true) {
                    tracing::warn!("cannot read the models of the disks: {error}");
                }
            }
            Some(Wait::Late(call)) => self.call = Some(call),
            Some(Wait::Unasked) | None => {}
        }
        let is_wanted = disks.iter().any(|number| !self.known.contains_key(number));
        if is_wanted && self.call.is_none() && now >= self.ask_at {
            self.ask_at = now + ASK_AGAIN;
            self.call = self.prober.call(Path::new(""), |ask, _| ask());
        }
    }
}

/// The name of an instance: `0 C: D:` is the disk 0 with these mount points.
#[derive(Debug, PartialEq, Eq)]
struct Name<'a> {
    number: Option<u32>,
    device: String,
    mount_points: &'a str,
}

impl<'a> Name<'a> {
    fn of(instance: &'a str) -> Self {
        let (first, mount_points) = instance.split_once(' ').unwrap_or((instance, ""));
        let number = first.parse().ok();
        Self {
            number,
            device: number.map_or_else(|| first.to_owned(), |number| format!("Disk {number}")),
            mount_points,
        }
    }

    fn instance(&self, models: &HashMap<u32, String>) -> Instance {
        let mut instance = Instance::new(&*self.device).label("device", &*self.device);
        let mut label = |name: &str, value: &str| {
            if !value.is_empty() {
                instance = std::mem::take(&mut instance).label(name, value);
            }
        };
        label("mount_point", self.mount_points);
        if let Some((number, model)) = self.number.and_then(|n| models.get_key_value(&n)) {
            label("model", model);
            label("device_id", &format!(r"\\.\PHYSICALDRIVE{number}"));
        }
        instance
    }
}

pub(super) struct Disks {
    query: Query,
    disk: Reader,
    models: Models,
    table: Table<Row>,
    disks: Devices<String, Charts<Row>>,
    all: Charts<Row>,
}

impl Disks {
    pub(super) fn new(env: &Env, ask: AskModels) -> Self {
        Self {
            query: env.shared().perflib.query(&[&PHYSICAL_DISK]),
            disk: Reader::new(&PHYSICAL_DISK),
            models: Models::new(env, ask),
            table: env.table(&DISK),
            disks: Devices::default(),
            all: env.table(&SYSTEM_IO).charts(Instance::default()),
        }
    }
}

impl Collector for Disks {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self::new(env, system::models)))
    }
}

impl Module for Disks {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            query,
            disk,
            models,
            table,
            disks,
            all,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        // without the object the charts stay and get a gap
        let Some(rows) = disk.read(&snapshot)? else {
            return Ok(());
        };
        if let Some(total) = rows.iter().find(|row| row.is_total()) {
            all.update(cx, total);
        }
        let named: Vec<_> = rows
            .iter()
            .filter(|row| !row.is_total())
            .map(|row| (Name::of(row.name()), row))
            .collect();
        let is_known = |name: &Name<'_>| disks.iter().any(|(known, _)| *known == name.device);
        if !named.iter().all(|(name, _)| is_known(name)) {
            models.ask_at = Duration::ZERO;
        }
        let numbers: Vec<_> = named.iter().filter_map(|(name, _)| name.number).collect();
        models.refresh(cx.tick.uptime, &numbers);

        disks.scan(|disks| {
            for (name, row) in &named {
                let instance = name.instance(&models.known);
                let charts = disks.visit(&name.device, || table.charts(instance.clone()));
                charts.set_instance(instance);
                // also when only its mount points changed: then one interval is lost
                if row.is_new() {
                    charts.restart_rates();
                }
                charts.update(cx, row);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_has_the_number_and_the_mount_points() {
        let name = |instance| {
            let name = Name::of(instance);
            (name.number, name.device, name.mount_points.to_owned())
        };
        assert_eq!(name("0 C: D:"), (Some(0), "Disk 0".into(), "C: D:".into()));
        assert_eq!(name("12"), (Some(12), "Disk 12".into(), String::new()));
        assert_eq!(name("Tape x"), (None, "Tape".into(), "x".into()));
    }
}
