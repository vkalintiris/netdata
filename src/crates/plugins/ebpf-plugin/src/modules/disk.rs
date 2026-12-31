// SPDX-License-Identifier: GPL-3.0-or-later
//! How long disks take to complete requests. The programs run where the block layer of the kernel starts a request and where it
//! ends it, and count the time between under the disk.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

use aya::maps::{HashMap, Map, PerCpuHashMap};
use nd_plugin::{
    ChartDef, ChartType, Cx, Device, Devices, DynChart, DynTable, Env, Failure, Instance, Module,
};

use super::histogram::{self, BUCKETS, Histogram};
use crate::{
    Shared, core, counters,
    kernel::{Kernel, Version},
    programs::{Method, Opened, Subject, unread},
};

/// The map that counts.
const MAP: &str = "tbl_disk_iocall";
/// Its key: the bucket, then the number of the device.
type Key = [u32; 2];

/// Devices up to this major number are not disks worth a chart (RAM, loop, floppy and the like).
const LAST_MAJOR_WITHOUT_CHARTS: u32 = 7;

/// From this kernel on the legacy programs find the disk of a request again.
const LEGACY_AGAIN: Version = Version::new(6, 12, 0);
/// And they found it before this one.
const LEGACY_UNTIL: Version = Version::new(4, 0, 0);

static CHART: ChartDef<()> = ChartDef {
    type_id: "disk_latency_io",
    id: "{}",
    context: "disk.latency_io",
    family: "{}",
    title: "Disk latency",
    units: "calls/s",
    priority: 2095,
    kind: ChartType::Stacked,
    ..ChartDef::LINE
};

/// Where the numbers come from: the kernel, or a test.
trait Source {
    /// The counter of each pair of bucket and device.
    fn rows(&mut self) -> Result<BTreeMap<Key, u64>, Failure>;
    fn remove(&mut self, rows: &[Key]) -> Result<(), Failure>;
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let source = load(env)?;
    let running = Running::new(env, Box::new(source), Files::of(env))?;
    Ok(Box::new(running))
}

/// Legacy programs of the kernels between read the request at the wrong places and would show nothing, or disks that do not
/// exist.
fn legacy_counts(version: Version) -> bool {
    version < LEGACY_UNTIL || version >= LEGACY_AGAIN
}

fn load(env: &Env<Shared>) -> Result<Programs, Failure> {
    let version = Kernel::running()?.version;
    let extras = core::disk_extras();
    let points = |_| core::disk();
    let subject = Subject {
        legacy: "disk",
        legacy_extras: &extras,
        core: "disk",
        points: &points,
        processes: None,
    };
    let shared = env.shared();
    let module = shared.module("disk")?;
    // not `Shared::open`: programs that are refused here must not count as loaded
    let opened = shared.programs.open(&subject, &module.settings)?;
    if opened.method == Method::Legacy && !legacy_counts(version) {
        return Err(Failure::disable(format!(
            "no latency of disks: on Linux {}.{} it needs the CO-RE programs, which this kernel did not take",
            version.major, version.minor
        )));
    }
    module.opened().push(opened.in_kernel());
    Ok(Programs(opened))
}

struct Programs(Opened);

impl Source for Programs {
    fn rows(&mut self) -> Result<BTreeMap<Key, u64>, Failure> {
        let rows = counters::hash::<Key, [u64; 1]>(self.0.map(MAP)?).map_err(unread)?;
        let added_up = rows.into_iter().map(|(key, copies)| {
            let [count] = counters::sum(&copies);
            (key, count)
        });
        Ok(added_up.collect())
    }

    fn remove(&mut self, rows: &[Key]) -> Result<(), Failure> {
        let map = self.0.map_mut(MAP)?;
        for key in rows {
            // a row that is gone already is what we want
            let _ = match map {
                Map::PerCpuHashMap(_) => PerCpuHashMap::<_, Key, u64>::try_from(&mut *map)
                    .map_err(unread)?
                    .remove(key),
                _ => HashMap::<_, Key, u64>::try_from(&mut *map)
                    .map_err(unread)?
                    .remove(key),
            };
        }
        Ok(())
    }
}

/// What tells which disks there are.
struct Files {
    /// `/proc/partitions`.
    partitions: PathBuf,
    /// `/sys/class/block`.
    classes: PathBuf,
}

impl Files {
    fn of(env: &Env<Shared>) -> Self {
        Self {
            partitions: env.host_path("/proc/partitions"),
            classes: env.host_path("/sys/class/block"),
        }
    }

    /// The programs count under the whole disk, so a partition would only ever show zeros.
    fn is_partition(&self, name: &str) -> bool {
        // sysfs has no `/` in names
        let name = name.replace('/', "!");
        self.classes.join(name).join("partition").exists()
    }
}

/// One line of `/proc/partitions`: `major minor blocks name`.
#[derive(Debug, PartialEq, Eq)]
struct BlockDevice<'a> {
    major: u32,
    number: u32,
    name: &'a str,
}

fn block_devices(partitions: &str) -> impl Iterator<Item = BlockDevice<'_>> {
    partitions.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let major = words.next()?.parse().ok()?;
        let minor = words.next()?.parse().ok()?;
        let name = words.nth(1)?;
        Some(BlockDevice {
            major,
            number: device_number(major, minor),
            name,
        })
    })
}

/// As the programs write it: the `new_encode_dev` of the kernel.
fn device_number(major: u32, minor: u32) -> u32 {
    (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12)
}

struct Disk(DynChart);

impl Device for Disk {
    fn gone(&mut self) {
        self.0.obsolete();
    }
}

struct Running {
    every: u32,
    source: Box<dyn Source>,
    files: Files,
    table: DynTable,
    /// By number and name: another disk that gets the number of one that went away has charts of its own.
    disks: Devices<(u32, String), Disk>,
}

impl Running {
    fn new(env: &Env<Shared>, source: Box<dyn Source>, files: Files) -> Result<Self, Failure> {
        Ok(Self {
            every: env.shared().module("disk")?.settings.every,
            source,
            files,
            table: env.dynamic(&CHART),
            disks: Devices::default(),
        })
    }
}

impl Module for Running {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // the rows first: then a device that has one is in the list, unless it went away
        let rows = self.source.rows()?;
        let partitions = fs::read_to_string(&self.files.partitions)?;

        let mut counts: BTreeMap<u32, Histogram> = BTreeMap::new();
        for ([bucket, device], count) in &rows {
            let histogram = counts.entry(*device).or_insert([0; BUCKETS]);
            if let Some(slot) = histogram.get_mut(*bucket as usize) {
                *slot = *count;
            }
        }

        let Self {
            files,
            table,
            disks,
            ..
        } = self;
        let mut present = BTreeSet::new();
        disks.scan(|disks| {
            for device in block_devices(&partitions) {
                present.insert(device.number);
                if device.major <= LAST_MAJOR_WITHOUT_CHARTS || files.is_partition(device.name) {
                    continue;
                }
                let new = || {
                    let instance = Instance::new(device.name).family(device.name);
                    Disk(table.chart(instance))
                };
                let disk = disks.visit(&(device.number, device.name.to_owned()), new);
                let counts = counts.get(&device.number).copied();
                histogram::update(&mut disk.0, cx, &counts.unwrap_or([0; BUCKETS]));
            }
            Ok::<_, Failure>(())
        })?;

        // the map has room for only so many rows
        let gone: Vec<Key> = rows
            .into_keys()
            .filter(|[_, device]| !present.contains(device))
            .collect();
        if gone.is_empty() {
            return Ok(());
        }
        self.source.remove(&gone)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use nd_plugin::Rig;

    use super::*;
    use crate::test_host::{TestHost, settings};

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<BTreeMap<Key, u64>>>);

    impl Source for Fake {
        fn rows(&mut self) -> Result<BTreeMap<Key, u64>, Failure> {
            Ok(self.0.borrow().clone())
        }
        fn remove(&mut self, rows: &[Key]) -> Result<(), Failure> {
            self.0.borrow_mut().retain(|key, _| !rows.contains(key));
            Ok(())
        }
    }

    const HEADER: &str = "major minor  #blocks  name\n\n";

    fn rig(fake: &Fake, directory: &std::path::Path) -> Rig {
        let host = TestHost::new("disk", settings(), "");
        let files = Files {
            partitions: directory.join("partitions"),
            classes: directory.join("class"),
        };
        host.rig(|env| {
            let running = Running::new(env, Box::new(fake.clone()), files)?;
            Ok(Box::new(running))
        })
    }

    #[test]
    fn numbers_as_the_kernel_encodes_them() {
        assert_eq!(device_number(8, 0), 0x800);
        assert_eq!(device_number(259, 0x105), 0x10_0000 | (259 << 8) | 5);
        let text = format!("{HEADER}   8        1    1024 sda1\n");
        let devices: Vec<_> = block_devices(&text).collect();
        assert_eq!(devices.len(), 1);
        assert_eq!((devices[0].number, devices[0].name), (0x801, "sda1"));
    }

    #[test]
    fn disks_come_and_go() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join("class/sda1")).unwrap();
        fs::write(directory.path().join("class/sda1/partition"), "1\n").unwrap();
        let list = |lines: &str| {
            let text = format!("{HEADER}{lines}");
            fs::write(directory.path().join("partitions"), text).unwrap();
        };
        list("7 0 4 loop0\n8 0 9 sda\n8 1 8 sda1\n8 16 9 sdb\n");
        let fake = Fake::default();
        fake.0.borrow_mut().extend([
            ([1, 0x800], 5),
            ([23, 0x810], 6),
            // a loop device: no chart, but it is there
            ([0, 0x700], 1),
        ]);
        let mut rig = rig(&fake, directory.path());
        rig.collect().unwrap();
        let chart = rig.recorder.chart("disk_latency_io.sda").unwrap();
        assert_eq!(chart.context, "disk.latency_io");
        assert_eq!((&*chart.family, chart.priority), ("sda", 2095));
        assert_eq!(chart.dimensions.len(), BUCKETS);
        assert_eq!(chart.value("1us->2us"), Some(5));
        assert_eq!(chart.value("0us->1us"), Some(0));
        assert!(rig.recorder.chart("disk_latency_io.sda1").is_none());
        assert!(rig.recorder.chart("disk_latency_io.loop0").is_none());
        assert_eq!(fake.0.borrow().len(), 3);

        list("7 0 4 loop0\n8 0 9 sda\n");
        rig.after(10).unwrap();
        assert!(rig.recorder.chart("disk_latency_io.sdb").unwrap().obsolete);
        assert!(!rig.recorder.chart("disk_latency_io.sda").unwrap().obsolete);
        let kept: Vec<Key> = fake.0.borrow().keys().copied().collect();
        assert_eq!(kept, [[0, 0x700], [1, 0x800]]);
    }

    #[test]
    fn legacy_programs_count_on_the_oldest_and_newest_kernels() {
        let counts = |major, minor| legacy_counts(Version::new(major, minor, 0));
        assert!(counts(3, 10) && counts(6, 12) && counts(7, 0));
        assert!(!counts(4, 18) && !counts(5, 14) && !counts(5, 15) && !counts(6, 8));
    }
}
