// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks and volumes that answer as told, late, or not at all.

use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

use nd_base::lock;
use nd_collect_framework::perf::{CounterType, FakeObject};

use super::{
    disks::{Disks, Model},
    registry::{Scan, Volume},
    volumes::{FileSystem, Look, Machine, NOWHERE, OPTICAL, Space, Volumes},
};
use crate::modules::windows::{Rig, tests};

const SECOND: u64 = 10_000_000;

// -- disks

/// A disk that read and wrote for `t` seconds: 4 KiB in 2 ms 100 times a second, and it was busy for a quarter of it.
fn disk(object: FakeObject, name: &str, t: u64) -> FakeObject {
    let busy = t * SECOND / 4;
    let clock = t * SECOND;
    object.instance(
        name,
        &[
            t * 409_600,
            t * 204_800,
            t * 100,
            t * 50,
            3,
            busy,
            clock,
            clock - busy,
            clock,
            busy / 2,
            clock,
            busy / 4,
            clock,
            t * SECOND / 5,
            t * 100,
            t * SECOND / 10,
            t * 50,
            t * SECOND / 5,
            t * 100,
            t * 409_600,
            t * 100,
            t * 204_800,
            t * 50,
            t * 7,
        ],
    )
}

fn physical_disks() -> FakeObject {
    use CounterType as T;
    let mut object = FakeObject::new("PhysicalDisk")
        .counter("Disk Read Bytes/sec", T::BULK_COUNT)
        .counter("Disk Write Bytes/sec", T::BULK_COUNT)
        .counter("Disk Reads/sec", T::COUNTER)
        .counter("Disk Writes/sec", T::COUNTER)
        .counter("Current Disk Queue Length", T::RAWCOUNT);
    for name in [
        "% Disk Time",
        "% Idle Time",
        "% Disk Read Time",
        "% Disk Write Time",
    ] {
        object = object
            .counter(name, T::PRECISION_100NS_TIMER)
            .counter("Base of time", T::LARGE_RAW_BASE);
    }
    for name in [
        "Avg. Disk sec/Read",
        "Avg. Disk sec/Write",
        "Avg. Disk sec/Transfer",
    ] {
        object = object
            .counter(name, T::AVERAGE_TIMER)
            .counter("Base of an average", T::AVERAGE_BASE);
    }
    for name in ["Avg. Disk Bytes/Read", "Avg. Disk Bytes/Write"] {
        object = object
            .counter(name, T::AVERAGE_BULK)
            .counter("Base of an average", T::AVERAGE_BASE);
    }
    object.counter("Split IO/Sec", T::COUNTER)
}

fn models() -> io::Result<Vec<Model>> {
    Ok(vec![(0, "Model A".into()), (1, String::new())])
}

fn disks() -> Rig {
    tests::rig("PerflibStorage", [], |env| {
        Ok(Box::new(Disks::new(env, models)))
    })
}

/// Collects until it is as wanted; the helper threads need a moment.
fn until(rig: &mut Rig, mut is_done: impl FnMut(&Rig) -> bool) {
    let start = Instant::now();
    while !is_done(rig) {
        assert!(start.elapsed() < Duration::from_secs(20), "it never came");
        std::thread::sleep(Duration::from_millis(5));
        rig.collect().unwrap();
    }
}

#[test]
fn a_disk_has_these_values() {
    let mut rig = disks();
    let machine = rig.setup.shared.machine.clone();
    let at = |t| {
        let object = disk(physical_disks(), "0 C: D:", t);
        [disk(object, "_Total", t)]
    };
    machine.set(at(10));
    rig.collect().unwrap();
    // those that need two samples come later
    assert!(rig.recorder.chart("disk_util.Disk 0").is_none());
    machine.set(at(11));
    rig.after(1).unwrap();

    let expected: [(&str, &[(&str, i64)]); 11] = [
        ("system.io", &[("in", 4_505_600), ("out", 2_252_800)]),
        (
            "disk.Disk 0",
            &[("reads", 4_505_600), ("writes", 2_252_800)],
        ),
        ("disk_ops.Disk 0", &[("reads", 1100), ("writes", 550)]),
        ("disk_qops.Disk 0", &[("operations", 3)]),
        ("disk_util.Disk 0", &[("utilization", 25)]),
        ("disk_busy.Disk 0", &[("busy", 2750)]),
        ("disk_iotime.Disk 0", &[("reads", 1375), ("writes", 687)]),
        ("disk_await.Disk 0", &[("reads", 2000), ("writes", 2000)]),
        ("disk_svctm.Disk 0", &[("svctm", 2000)]),
        ("disk_avgsz.Disk 0", &[("reads", 4096), ("writes", 4096)]),
        ("disk_split.Disk 0", &[("discards", 77)]),
    ];
    for (id, dimensions) in expected {
        let chart = rig.recorder.chart(id).unwrap();
        for (dimension, value) in dimensions {
            assert_eq!(chart.value(dimension), Some(*value), "{id} {dimension}");
        }
        assert_eq!(chart.plugin, "windows.plugin");
        assert_eq!(chart.module, "PerflibStorage");
    }
    assert_eq!(rig.recorder.live().len(), expected.len());
}

#[test]
fn labels_follow_the_disk() {
    let mut rig = disks();
    let machine = rig.setup.shared.machine.clone();
    machine.set([disk(disk(physical_disks(), "0 C:", 1), "1", 1)]);
    rig.collect().unwrap();
    let label = |rig: &Rig, chart: &str, name: &str| {
        let chart = rig.recorder.chart(chart).unwrap();
        chart.label(name).map(str::to_owned)
    };
    until(&mut rig, |rig| label(rig, "disk.Disk 0", "model").is_some());
    assert_eq!(label(&rig, "disk.Disk 0", "model").unwrap(), "Model A");
    let id = label(&rig, "disk.Disk 0", "device_id").unwrap();
    // as labels are cleaned everywhere, and by C
    assert_eq!(id, "//./PHYSICALDRIVE0");
    assert_eq!(label(&rig, "disk.Disk 1", "device").unwrap(), "Disk 1");
    assert!(label(&rig, "disk.Disk 1", "device_id").is_some());
    for missing in ["model", "mount_point"] {
        assert_eq!(label(&rig, "disk.Disk 1", missing), None);
    }

    // another letter, and a disk less
    machine.set([disk(physical_disks(), "0 E:", 2)]);
    rig.after(1).unwrap();
    assert_eq!(label(&rig, "disk.Disk 0", "mount_point").unwrap(), "E:");
    assert!(rig.recorder.chart("disk.Disk 1").unwrap().obsolete);
    assert!(!rig.recorder.chart("disk.Disk 0").unwrap().obsolete);

    // without the object there is a gap
    machine.set([]);
    rig.after(1).unwrap();
    assert!(!rig.recorder.chart("disk.Disk 0").unwrap().obsolete);
}

// -- volumes

#[derive(Default)]
struct State {
    scan: Scan,
    sizes: HashMap<String, Space>,
    /// Calls on it do not return.
    hangs: Option<String>,
    /// Nothing is mounted there.
    nowhere: Option<String>,
    drive: Option<&'static str>,
    is_read_only: bool,
    calls: HashMap<String, usize>,
}

#[derive(Default)]
struct Fake {
    state: Mutex<State>,
    released: Condvar,
}

impl Fake {
    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.released.notify_all();
    }
    fn calls(&self, path: &str) -> usize {
        lock(&self.state).calls.get(path).copied().unwrap_or(0)
    }
}

impl Machine for Fake {
    fn scan(&self) -> io::Result<Scan> {
        Ok(lock(&self.state).scan.clone())
    }
    fn look(&self, path: &Path) -> io::Result<Look> {
        let path = path.to_str().unwrap();
        let mut state = lock(&self.state);
        *state.calls.entry(path.into()).or_default() += 1;
        let hangs = |state: &mut State| state.hangs.as_deref() == Some(path);
        let state = self.released.wait_while(state, hangs);
        let state = state.unwrap_or_else(PoisonError::into_inner);
        let space = state.sizes.get(path).copied();
        Ok(Look {
            drive: if state.nowhere.as_deref() == Some(path) {
                NOWHERE
            } else {
                state.drive.unwrap_or("fixed")
            },
            space: space.ok_or_else(|| io::ErrorKind::NotFound.into()),
            file_system: Ok(FileSystem {
                name: "NTFS".into(),
                serial: 0x141A_9FB0,
                is_read_only: state.is_read_only,
            }),
        })
    }
}

fn mounted(number: u32, path: &str) -> Volume {
    Volume {
        id: format!("id{number}"),
        device: Some(format!("HarddiskVolume{number}")),
        paths: Some(vec![path.into()]),
    }
}

const SIZE: Space = Space {
    free: 30,
    total: 100,
};

/// With these volumes.
fn volumes(mounts: &[&str], options: &[(&str, &str, &str)]) -> (Rig, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    fake.change(|state| {
        state.scan.is_complete = true;
        for (number, path) in (1..).zip(mounts) {
            state.scan.volumes.push(mounted(number, path));
            state.sizes.insert((*path).into(), SIZE);
        }
    });
    let machine = fake.clone();
    let rig = tests::rig("PerflibStorage", options.iter().copied(), |env| {
        Ok(Box::new(Volumes::new(env, machine)))
    });
    (rig, fake)
}

/// Instances of the performance counters, each with 2 of 5 MiB free.
fn logical_disks(names: &[&str]) -> FakeObject {
    let object = FakeObject::new("LogicalDisk")
        .counter("% Free Space", CounterType::RAW_FRACTION)
        .counter("Base of a fraction", CounterType::RAW_BASE);
    names
        .iter()
        .fold(object, |o, name| o.instance(name, &[2, 5]))
}

fn sizes(rig: &Rig, chart: &str) -> (i64, i64) {
    let chart = rig.recorder.chart(chart).unwrap();
    (chart.value("avail").unwrap(), chart.value("used").unwrap())
}

#[test]
fn volumes_have_space_and_labels() {
    let (mut rig, fake) = volumes(&[r"C:\", r"C:\mnt\"], &[]);
    fake.change(|state| {
        state.sizes.insert(r"\\.\HarddiskVolume9\".into(), SIZE);
    });
    let names = ["C:", "HarddiskVolume2", "HarddiskVolume9", "_Total"];
    rig.setup.shared.machine.set([logical_disks(&names)]);
    rig.collect().unwrap();
    until(&mut rig, |rig| rig.recorder.live().len() == 3);

    let chart = rig.recorder.chart("disk_space.C:").unwrap();
    assert_eq!(
        (chart.context.as_str(), chart.family.as_str()),
        ("disk.space", "C:")
    );
    assert_eq!(sizes(&rig, "disk_space.C:"), (30, 70));
    for (name, value) in [
        ("mount_point", "C:"),
        ("drive_type", "fixed"),
        ("filesystem", "ntfs"),
        ("rw_mode", "rw"),
        ("serial_number", "0x141A9FB0"),
    ] {
        assert_eq!(chart.label(name), Some(value));
    }
    assert!(rig.recorder.chart("disk_space.HarddiskVolume9").is_some());
    // a path gets the hash that C gives it
    let live = rig.recorder.live();
    let path = live.iter().find(|id| id.contains("mnt")).unwrap();
    let hash = twox_hash::XxHash3_64::oneshot(br"C:\mnt");
    assert_eq!(*path, format!("disk_space.C:/mnt_{hash:016x}"));
    assert_eq!(
        rig.recorder.chart(path).unwrap().label("mount_point"),
        Some("C:/mnt")
    );
}

#[test]
fn a_volume_that_hangs_holds_up_no_other() {
    let (mut rig, fake) = volumes(&[r"C:\", r"D:\", r"E:\"], &[]);
    rig.setup.shared.machine.set([logical_disks(&["C:", "D:"])]);
    rig.collect().unwrap();
    until(&mut rig, |rig| rig.recorder.live().len() == 3);

    fake.change(|state| state.hangs = Some(r"D:\".into()));
    rig.after(1).unwrap();
    let calls = fake.calls(r"D:\");
    let updates = |rig: &Rig| rig.recorder.chart("disk_space.E:").unwrap().updates;
    let before = updates(&rig);
    let start = Instant::now();
    for _ in 0..50 {
        rig.after(1).unwrap();
    }
    // waiting for it each time would take 10 s
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(updates(&rig) >= before + 45);
    assert_eq!(fake.calls(r"D:\"), calls);
    // what the performance counters say
    assert_eq!(sizes(&rig, "disk_space.D:"), (2 << 20, 3 << 20));

    fake.change(|state| state.hangs = None);
    until(&mut rig, |rig| sizes(rig, "disk_space.D:") == (30, 70));
}

#[test]
fn volumes_come_and_go() {
    let (mut rig, fake) = volumes(&[r"C:\", r"D:\"], &[]);
    let machine = rig.setup.shared.machine.clone();
    machine.set([logical_disks(&["C:", "Z:"])]);
    rig.collect().unwrap();
    until(&mut rig, |rig| rig.recorder.live().len() == 3);

    // only the counters had this one
    machine.set([logical_disks(&["C:"])]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live(), ["disk_space.C:", "disk_space.D:"]);
    // the counters are not there at all
    machine.set([]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 2);

    fake.change(|state| {
        state.scan.volumes = vec![mounted(1, r"C:\"), mounted(3, r"E:\")];
        state.sizes.insert(r"E:\".into(), SIZE);
    });
    rig.after(60).unwrap();
    until(&mut rig, |rig| {
        rig.recorder.live() == ["disk_space.C:", "disk_space.E:"]
    });
}

#[test]
fn a_volume_without_an_answer_keeps_its_chart_for_a_while() {
    let (mut rig, fake) = volumes(&[r"D:\"], &[]);
    rig.collect().unwrap();
    until(&mut rig, |rig| rig.recorder.live().len() == 1);
    fake.change(|state| state.sizes.clear());
    rig.after(170).unwrap();
    assert_eq!(rig.recorder.live().len(), 1);
    rig.after(20).unwrap();
    assert!(rig.recorder.live().is_empty());
    fake.change(|state| {
        state.sizes.insert(r"D:\".into(), SIZE);
    });
    rig.after(1).unwrap();
    until(&mut rig, |rig| rig.recorder.live().len() == 1);
}

#[test]
fn what_is_always_full_has_no_chart() {
    let (mut rig, fake) = volumes(&[r"D:\"], &[]);
    rig.collect().unwrap();
    until(&mut rig, |rig| rig.recorder.live().len() == 1);
    fake.change(|state| state.is_read_only = true);
    until(&mut rig, |rig| rig.recorder.live().is_empty());
    fake.change(|state| state.is_read_only = false);
    until(&mut rig, |rig| rig.recorder.live().len() == 1);
    fake.change(|state| state.drive = Some(OPTICAL));
    until(&mut rig, |rig| rig.recorder.live().is_empty());
}

#[test]
fn a_letter_that_is_gone_has_no_chart_though_the_counters_keep_it() {
    let (mut rig, fake) = volumes(&[r"R:\"], &[]);
    let machine = rig.setup.shared.machine.clone();
    machine.set([logical_disks(&["R:"])]);
    rig.collect().unwrap();
    until(&mut rig, |rig| rig.recorder.live() == ["disk_space.R:"]);

    // the volume is S: now, and the counters name both
    machine.set([logical_disks(&["R:", "S:"])]);
    fake.change(|state| {
        state.scan.volumes = vec![mounted(1, r"S:\")];
        state.sizes = [(r"S:\".into(), SIZE)].into();
        state.nowhere = Some(r"R:\".into());
    });
    until(&mut rig, |rig| rig.recorder.live() == ["disk_space.S:"]);
    rig.after(200).unwrap();
    assert_eq!(rig.recorder.live(), ["disk_space.S:"]);
}

#[test]
fn excluded_paths_are_not_even_asked() {
    let option = (
        "plugin:windows:PerflibStorage",
        "exclude space metrics on paths",
        r"d: C:\\tmp*",
    );
    let (mut rig, fake) = volumes(&[r"C:\", r"D:\", r"C:\tmp1\"], &[option]);
    let names = ["C:", "D:", "HarddiskVolume3"];
    rig.setup.shared.machine.set([logical_disks(&names)]);
    rig.collect().unwrap();
    until(&mut rig, |rig| !rig.recorder.live().is_empty());
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live(), ["disk_space.C:"]);
    assert_eq!((fake.calls(r"D:\"), fake.calls(r"C:\tmp1\")), (0, 0));
}
