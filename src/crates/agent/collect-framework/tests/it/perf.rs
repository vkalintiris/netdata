// SPDX-License-Identifier: GPL-3.0-or-later
//! Performance counters of a made-up machine.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use nd_collect_framework::{
    Failure, Value,
    perf::{CounterType, Fake, FakeObject, Object, Perflib, Reader, Row, Source},
};

static MEMORY: Object = Object {
    name: "Memory",
    counters: &["Available Bytes", "Pool Paged Bytes"],
};

static DISK: Object = Object {
    name: "PhysicalDisk",
    counters: &["% Idle Time", "Avg. Disk sec/Read"],
};

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn names(rows: &[Row]) -> Vec<(&str, usize)> {
    rows.iter().map(|row| (row.name(), row.nth())).collect()
}

#[test]
fn an_object_without_instances_and_a_counter_that_lacks() {
    let machine = Fake::default();
    machine.set([FakeObject::new("Memory")
        .counters(&["Available Bytes"])
        .row(&[77])]);
    let mut query = Perflib::new(machine.clone()).query(&[&MEMORY]);
    let mut memory = Reader::new(&MEMORY);

    let snapshot = query.read(at(0)).unwrap();
    let Some([row]) = memory.read(&snapshot).unwrap() else {
        panic!("not one row");
    };
    assert_eq!(row.name(), "");
    assert_eq!(row.raw("Available Bytes"), Value::Is(77));
    assert_eq!(row.value("Available Bytes"), Some(77.0));
    assert_eq!(row.raw("Pool Paged Bytes"), Value::Gap);
    assert_eq!(row.scaled("Pool Paged Bytes", 10.0), Value::Gap);
}

#[test]
fn computed_values_need_the_sample_of_the_same_instance_before() {
    let disks = |rows: &[(&str, u64, u64, u64)]| {
        let object = FakeObject::new("PhysicalDisk")
            .counter("% Idle Time", CounterType::TIMER_100NS_INV)
            .counter("Avg. Disk sec/Read", CounterType::AVERAGE_TIMER)
            .counter("base", CounterType::AVERAGE_BASE);
        rows.iter()
            .fold(object, |object, &(name, idle, ticks, reads)| {
                object.instance(name, &[idle, ticks, reads])
            })
    };
    let machine = Fake::default();
    let mut query = Perflib::new(machine.clone()).query(&[&DISK]);
    let mut reader = Reader::new(&DISK);
    let mut read = |rows: &[(&str, u64, u64, u64)]| {
        machine.set([disks(rows)]);
        let snapshot = query.read(at(0)).unwrap();
        reader.read(&snapshot).unwrap().unwrap().to_vec()
    };

    // two of one name, as programs of .NET have them
    let first = read(&[("a", 0, 0, 0), ("a", 0, 0, 0), ("_Total", 0, 0, 0)]);
    assert_eq!(names(&first), [("a", 0), ("a", 1), ("_Total", 0)]);
    assert!(first.iter().all(Row::is_new));
    assert!(first[2].is_total() && !first[0].is_total());
    assert_eq!(first[0].value("% Idle Time"), None);

    // a second passes: one was idle for a quarter of it, the other for all of it
    let next = read(&[("a", 2_500_000, 0, 0), ("a", 10_000_000, 40_000_000, 2)]);
    assert_eq!(next[0].value("% Idle Time"), Some(75.0));
    assert_eq!(next[1].value("% Idle Time"), Some(0.0));
    assert_eq!(
        next[1].scaled("Avg. Disk sec/Read", 1000.0),
        Value::Is(2000)
    );
    assert!(!next[0].is_new());
    let idle = next[0].sample("% Idle Time").unwrap();
    let before = next[0].before("% Idle Time").unwrap();
    assert_eq!(idle.increase(&before), Some(2_500_000));
    assert_eq!(next[0].raw("% Idle Time"), Value::Is(2_500_000));

    // another order, one that came and one that went
    let last = read(&[("b", 1, 0, 0), ("a", 7_500_000, 0, 0)]);
    assert_eq!(names(&last), [("b", 0), ("a", 0)]);
    assert!(last[0].is_new() && !last[1].is_new());
    assert_eq!(last[1].value("% Idle Time"), Some(50.0));
    assert!(last[0].before("% Idle Time").is_none());

    // one that went and came back starts again
    assert!(read(&[("a", 0, 0, 0), ("_Total", 0, 0, 0)])[1].is_new());
}

/// A machine that counts how often it is asked, and can give bytes that are damaged.
#[derive(Clone, Default)]
struct Watched {
    machine: Fake,
    names_read: Arc<AtomicUsize>,
    is_damaged: Arc<AtomicBool>,
}

impl Source for Watched {
    fn data(&self, objects: &[u32], into: &mut Vec<u8>) -> io::Result<()> {
        self.machine.data(objects, into)?;
        if self.is_damaged.load(Relaxed) {
            into.truncate(100);
        }
        Ok(())
    }
    fn names(&self) -> io::Result<Vec<u8>> {
        self.names_read.fetch_add(1, Relaxed);
        self.machine.names()
    }
}

#[test]
fn a_role_that_is_installed_later_is_found() {
    let watched = Watched::default();
    let memory = || {
        FakeObject::new("Memory")
            .counters(MEMORY.counters)
            .row(&[1, 2])
    };
    watched.machine.set([memory()]);
    let mut query = Perflib::new(watched.clone()).query(&[&MEMORY, &DISK]);
    let mut disk = Reader::new(&DISK);
    let reads = || watched.names_read.load(Relaxed);
    let mut has_disks = |now| {
        let snapshot = query.read(at(now)).unwrap();
        disk.read(&snapshot).unwrap().is_some()
    };

    assert!(!has_disks(0));
    assert_eq!(reads(), 1);
    assert!(!has_disks(59));
    assert_eq!(reads(), 1);
    // the names are old enough to be read again
    assert!(!has_disks(60));
    assert_eq!(reads(), 2);

    watched.machine.set([
        memory(),
        FakeObject::new("PhysicalDisk")
            .counters(DISK.counters)
            .instance("0", &[1, 2]),
    ]);
    assert!(!has_disks(61));
    assert!(has_disks(120));
    assert_eq!(reads(), 3);
    assert!(has_disks(300));
    assert_eq!(reads(), 3);

    // and one that goes is looked for, no more often
    watched.machine.set([memory()]);
    assert!(!has_disks(301));
    assert!(!has_disks(302));
    assert_eq!(reads(), 4);
}

#[test]
fn damaged_bytes_are_an_error_and_forget_nothing() {
    let watched = Watched::default();
    let disk = |idle| {
        FakeObject::new("PhysicalDisk")
            .counters(DISK.counters)
            .instance("0", &[idle, 0])
    };
    watched.machine.set([disk(1)]);
    let mut query = Perflib::new(watched.clone()).query(&[&DISK]);
    let mut reader = Reader::new(&DISK);
    reader.read(&query.read(at(0)).unwrap()).unwrap();

    watched.is_damaged.store(true, Relaxed);
    let result = query.read(at(1)).and_then(|snapshot| {
        reader.read(&snapshot)?;
        Ok(())
    });
    assert!(matches!(result, Err(Failure::Skip(_))));

    watched.is_damaged.store(false, Relaxed);
    let snapshot = query.read(at(2)).unwrap();
    assert!(!reader.read(&snapshot).unwrap().unwrap()[0].is_new());
}

#[test]
fn names_that_cannot_be_read() {
    struct Silent;
    impl Source for Silent {
        fn data(&self, _: &[u32], _: &mut Vec<u8>) -> io::Result<()> {
            Ok(())
        }
        fn names(&self) -> io::Result<Vec<u8>> {
            Ok(Vec::new())
        }
    }
    let mut query = Perflib::new(Silent).query(&[&MEMORY]);
    assert!(matches!(query.read(at(0)), Err(Failure::Skip(_))));
}
