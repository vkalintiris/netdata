// SPDX-License-Identifier: GPL-3.0-or-later
use std::{io::Write as _, time::Instant};

use super::*;

fn record(id: u32, parent: u32, started: u64) -> sys::Process {
    sys::Process {
        id,
        parent,
        started,
        name: "none.exe".into(),
        threads: 1,
        handles: 2,
        user: 3,
        system: 4,
        page_faults: 5,
        hard_faults: 6,
        virtual_size: 7,
        working_set: 9,
        private_working_set: 8,
        committed: 10,
        read_operations: 11,
        write_operations: 12,
        read_bytes: 13,
        written_bytes: 14,
    }
}

#[test]
fn a_parent_is_older_than_its_children() {
    // no process has this id, so that nobody tells its user or program
    let child = |old, parent| Process::new(record(3, 9, 100), old, parent);
    assert_eq!(child(None, Some((50, false))).parent, 9);
    // the real one is gone: its id can be free, or that of another process
    assert_eq!(child(None, None).parent, 9);
    assert_eq!(child(None, Some((150, false))).parent, 0);
    // the clock was set back before the child started
    assert_eq!(child(None, Some((150, true))).parent, 9);

    let first = Process::new(record(3, KERNEL, 100), None, Some((150, false)));
    assert_eq!(first.parent, KERNEL);

    let known = child(None, Some((50, false)));
    assert_eq!(child(Some(known), Some((170, true))).parent, 0);
    let known = child(None, None);
    assert_eq!(child(Some(known), Some((170, true))).parent, 0);
}

#[test]
fn page_faults_go_on_after_32_bits() {
    let mut first = record(3, 0, 1);
    first.page_faults = u32::MAX - 1;
    let first = Process::new(first, None, None);
    let second = Process::new(record(3, 0, 1), Some(first), None);
    assert_eq!(second.stat().own.faults.minor, u64::from(u32::MAX) + 6);
}

#[test]
fn we_find_ourselves() {
    let own = std::process::id();
    let mut system = Windows::new(Path::new(""), false).unwrap();
    system.begin_scan().unwrap();
    let mut ids = Vec::new();
    system.processes(&mut ids).unwrap();
    assert!(ids.contains(&own) && ids.contains(&4) && !ids.contains(&0));

    // whatever the scan waits for, the counters are as old as the list
    let counted_at = system.counted_at();
    assert!(counted_at > 0 && counted_at <= now());
    assert_eq!(system.counted_at(), counted_at);

    let stat = system.stat(own).unwrap();
    assert!(stat.command.starts_with(b"apps"), "{:?}", stat.command);
    assert!(!stat.kernel && stat.threads > 0 && stat.parent != 0);
    let age = system.uptime().saturating_sub(stat.started) / system.ticks();
    assert!(age < 3600, "{age}");
    let status = system.status(own).unwrap();
    assert!(status.user != UNKNOWN && status.handles > 0);
    assert!(status.memory.resident > 0 && status.memory.swap > 0);
    assert!(system.total_memory() > status.memory.resident);
    let line = system.arguments_reader()(&own).unwrap();
    assert!(String::from_utf8(line.into()).unwrap().contains("apps"));

    let kernel = system.stat(4).unwrap();
    assert!(kernel.kernel && &*kernel.command == b"System");

    // what this test writes is counted
    let io = system.io_reader()(&own).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[1; 1 << 20]).unwrap();
    system.begin_scan().unwrap();
    let later = system.io_reader()(&own).unwrap();
    assert!(later.logical_written >= io.logical_written + (1 << 20));
    assert_eq!(
        system.io_reader()(&1).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn processes_have_titles_and_users() {
    let mut system = Windows::new(Path::new(""), false).unwrap();
    system.begin_scan().unwrap();
    let mut ids = Vec::new();
    system.processes(&mut ids).unwrap();
    let titles: Vec<_> = ids.iter().filter_map(|id| system.title(*id)).collect();
    let services = titles.iter().filter(|title| title.is_service).count();
    assert!(services > 10 && titles.len() > services, "{services}");
}

/// Shows what the parts of a scan take: run it with `--ignored --nocapture`.
#[test]
#[ignore = "it only measures"]
fn costs() {
    fn time<T>(what: &str, count: usize, mut work: impl FnMut() -> T) {
        let start = Instant::now();
        for _ in 0..20 {
            work();
        }
        println!("{what} of {count}: {:?}", start.elapsed() / 20);
    }
    let ids: Vec<_> = sys::processes().unwrap().iter().map(|p| p.id).collect();
    let count = ids.len();
    let mut list = ProcessList::default();
    time("processes", count, || list.read().unwrap().len());
    time("services", sys::services().unwrap().len(), sys::services);
    time("users", count, || {
        ids.iter().filter_map(|id| process_user(*id).ok()).count()
    });
    time("arguments", count, || {
        ids.iter().filter_map(|id| command_line(*id).ok()).count()
    });
    let paths = || ids.iter().filter_map(|id| process_path(*id).ok());
    time("paths", count, || paths().count());
    let mut all: Vec<_> = paths().collect();
    all.sort();
    all.dedup();
    for path in &all {
        let start = Instant::now();
        let _ = sys::file_description(path);
        if start.elapsed().as_millis() > 20 {
            println!("first look at {}: {:?}", path.display(), start.elapsed());
        }
    }
    time("descriptions", all.len(), || {
        all.iter()
            .filter_map(|path| sys::file_description(path).ok())
            .count()
    });
    let start = Instant::now();
    let mut system = Windows::new(Path::new(""), false).unwrap();
    system.begin_scan().unwrap();
    println!("first scan of {count}: {:?}", start.elapsed());
    time("later scan", count, || system.begin_scan().unwrap());
}
