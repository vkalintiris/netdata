// SPDX-License-Identifier: GPL-3.0-or-later
//! The sums over a file that stands for the segment, with the cases of the tests of C
//! (`tests/test_cgroup_ebpfgo_*.c`).

use std::{fs, os::unix::fs::FileExt, path::PathBuf, sync::Arc};

use ebpf_shm::Lock;
use tempfile::TempDir;

use super::{charts::Charts, *};
use crate::{
    Cx, MemoryOptions, Recorder, Setup, Tick,
    modules::linux::cgroups::{Cgroup, Hierarchy, MODULE, State, collector::Source},
};

/// The segment has a header and rows. The first number of the header tells what the rows have.
const HEADER: usize = 24;
const ROW: usize = 584;
const CACHESTAT: u32 = 1;
const SOCKET: u32 = 2;
const DCSTAT: u32 = 4;
const FD: u32 = 8;
const FD_ERRORS: u32 = 16;

/// The time at which all is read.
const NOW: u64 = 1_000_000_000;

struct Free;

impl Lock for Free {
    fn try_lock(&self) -> std::io::Result<bool> {
        Ok(true)
    }
    fn unlock(&self) {}
}

/// The fields of a row, at their offsets.
#[derive(Clone, Copy)]
struct Process([u8; ROW]);

impl Process {
    fn new(pid: u32) -> Self {
        let mut process = Self([0; ROW]);
        process.set32(0, pid);
        process
    }
    fn set32(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    }
    fn set(&mut self, at: usize, value: u64) {
        self.0[at..at + 8].copy_from_slice(&value.to_ne_bytes());
    }
    fn cachestat(&mut self, ct: u64, hit: u64, miss: u64, dirty: u64) {
        let at = 104;
        self.set(at, ct);
        self.set(at + 16, dirty);
        self.set(at + 24, hit);
        self.set(at + 32, miss);
        // the counters at both ends move on
        let previous: [u8; 16] = self.0[at + 40..at + 56].try_into().unwrap();
        self.0[at + 56..at + 72].copy_from_slice(&previous);
        let count = u64::from_ne_bytes(previous[..8].try_into().unwrap());
        self.set(at + 40, count + hit + miss + dirty);
    }
    fn dc(&mut self, ct: u64, references: u64, slow: u64, not_found: u64) {
        let at = 176;
        self.set(at, ct);
        for (i, value) in [references, slow, not_found].into_iter().enumerate() {
            self.set(at + 24 + i * 8, value + 100);
            self.set(at + 48 + i * 8, 100);
        }
    }
    fn fd(&mut self, ct: u64, every: u32, calls: [u32; 4]) {
        let at = 256;
        self.set(at, ct);
        for (i, value) in calls.into_iter().enumerate() {
            self.set32(at + 8 + i * 4, value);
        }
        self.set32(at + 24, every);
    }
    fn socket(&mut self, every: u32, received: u64) {
        self.set(392 + 8, received);
        self.set32(392 + 80, every);
    }
}

struct Plugin {
    dir: TempDir,
}

const CAPACITY: usize = 16;

impl Plugin {
    fn new() -> Self {
        let plugin = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let file = fs::File::create(plugin.segment_path()).unwrap();
        file.set_len((HEADER + CAPACITY * ROW) as u64).unwrap();
        plugin
    }
    fn segment_path(&self) -> PathBuf {
        self.dir.path().join("segment")
    }
    fn segment(&self) -> Segment<ebpf_shm::Process> {
        let open_lock = Box::new(|| Ok(Box::new(Free) as Box<dyn Lock>));
        Segment::new(self.segment_path(), open_lock, Box::new(|| NOW))
    }
    fn write(&self, at: usize, bytes: &[u8]) {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(self.segment_path())
            .unwrap();
        file.write_all_at(bytes, at as u64).unwrap();
    }
    fn header(&self, flags: u32, every: u32, published: u64, live: u32) {
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(&flags.to_ne_bytes());
        header[4..8].copy_from_slice(&every.to_ne_bytes());
        header[8..16].copy_from_slice(&published.to_ne_bytes());
        header[16..20].copy_from_slice(&live.to_ne_bytes());
        self.write(0, &header);
    }
    /// The rows, sorted by process.
    fn publish(&self, flags: u32, rows: &[Process]) {
        for (at, row) in rows.iter().enumerate() {
            self.write(HEADER + at * ROW, &row.0);
        }
        self.header(flags, 1, NOW, rows.len() as u32);
    }
}

/// Cgroups over a tree with the processes of each.
struct Tree {
    dir: TempDir,
    snapshot: Snapshot,
}

impl Tree {
    fn new(cgroups: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = Snapshot {
            generation: 1,
            hierarchy: Hierarchy::Unified(Some(dir.path().into())),
            in_kubernetes: false,
            cgroups: (0..cgroups)
                .map(|at| {
                    Arc::new(Cgroup {
                        instance: at as u64,
                        id: format!("/c{at}"),
                        chart_id: format!("c{at}"),
                        state: State::Enabled,
                        ..Cgroup::default()
                    })
                })
                .collect(),
        };
        let tree = Self { dir, snapshot };
        (0..cgroups).for_each(|at| tree.holds(at, &[]));
        tree
    }
    fn holds(&self, cgroup: usize, pids: &[u32]) {
        let dir = self.dir.path().join(format!("c{cgroup}"));
        fs::create_dir_all(&dir).unwrap();
        let text: String = pids.iter().map(|pid| format!("{pid}\n")).collect();
        fs::write(dir.join("cgroup.procs"), text).unwrap();
    }
}

fn read(reader: &mut Reader, tree: &Tree) -> Round {
    reader.read(&tree.snapshot, 1).expect("a plugin that lives")
}

#[test]
fn page_cache_counts_each_interval_once() {
    let (plugin, tree) = (Plugin::new(), Tree::new(2));
    let mut reader = Reader::of(plugin.segment());
    let mut of = |plugin: &Plugin, rows: &[Process]| {
        plugin.publish(CACHESTAT, rows);
        let round = read(&mut reader, &tree);
        [0, 1].map(|at| {
            let sum = round.cgroups[&at].cachestat.unwrap();
            (sum.ratio, sum.dirty, sum.hit, sum.miss)
        })
    };
    let idle = (100, 0, 0, 0);
    let (mut stays, mut moves) = (Process::new(42), Process::new(43));
    stays.cachestat(100, 9, 1, 1);
    moves.cachestat(100, 10, 81, 2);
    // listed twice, and in both
    tree.holds(0, &[42, 43, 43]);
    tree.holds(1, &[43]);
    assert_eq!(of(&plugin, &[stays, moves]), [(18, 3, 19, 82), idle]);
    assert_eq!(of(&plugin, &[stays, moves]), [idle, idle]);
    // the same time with other counters is another interval
    stays.cachestat(100, 1, 4, 0);
    assert_eq!(of(&plugin, &[stays, moves]), [(20, 0, 1, 4), idle]);

    // a move does not count again, and outside of all it is not forgotten
    tree.holds(0, &[]);
    assert_eq!(of(&plugin, &[stays, moves]), [idle, idle]);
    tree.holds(1, &[]);
    assert_eq!(of(&plugin, &[stays, moves]), [idle, idle]);
    tree.holds(1, &[43]);
    assert_eq!(of(&plugin, &[stays, moves]), [idle, idle]);
    // what was published while it was outside counts when it enters
    tree.holds(1, &[]);
    moves.cachestat(100, 3, 1, 0);
    assert_eq!(of(&plugin, &[stays, moves]), [idle, idle]);
    tree.holds(1, &[43]);
    assert_eq!(of(&plugin, &[stays, moves]), [idle, (75, 0, 3, 1)]);
}

#[test]
fn the_directory_cache_counts_of_a_process_that_moves_go_to_the_new_cgroup() {
    let (plugin, tree) = (Plugin::new(), Tree::new(2));
    let mut reader = Reader::of(plugin.segment());
    let mut of = |row: Process| {
        plugin.publish(DCSTAT, &[row]);
        let round = read(&mut reader, &tree);
        [0, 1].map(|at| {
            let sum = round.cgroups[&at].dcstat.unwrap();
            (sum.ratio, sum.reference, sum.slow, sum.not_found)
        })
    };
    let idle = (0, 0, 0, 0);
    let mut mover = Process::new(5);
    mover.dc(100, 10, 4, 2);
    tree.holds(0, &[5]);
    assert_eq!(of(mover), [(80, 10, 4, 2), idle]);
    assert_eq!(of(mover), [idle, idle]);
    tree.holds(0, &[]);
    tree.holds(1, &[5]);
    assert_eq!(of(mover), [idle, idle]);
    mover.dc(120, 8, 5, 3);
    assert_eq!(of(mover), [idle, (62, 8, 5, 3)]);
}

#[test]
fn files_have_rates_that_are_held() {
    let (plugin, tree) = (Plugin::new(), Tree::new(2));
    let mut reader = Reader::of(plugin.segment());
    let mut of = |flags, row: Process| {
        plugin.publish(flags, &[row]);
        let round = read(&mut reader, &tree);
        [0, 1].map(|at| {
            let sum = round.cgroups[&at].fd.unwrap();
            let per = |rate: i64| rate / FD_SCALE as i64;
            (per(sum.open), per(sum.close), per(sum.open_errors))
        })
    };
    let idle = (0, 0, 0);
    let mut row = Process::new(9);
    row.fd(1, 6, [600, 300, 12, 6]);
    tree.holds(0, &[9]);
    for _ in 0..5 {
        assert_eq!(of(FD | FD_ERRORS, row), [(100, 50, 2), idle]);
    }
    // the rest of the window follows the process
    tree.holds(0, &[]);
    tree.holds(1, &[9]);
    assert_eq!(of(FD | FD_ERRORS, row), [idle, (100, 50, 2)]);
    assert_eq!(of(FD | FD_ERRORS, row), [idle, idle]);
    // long outside of all, the same publication does not count again
    tree.holds(1, &[]);
    for _ in 0..9 {
        assert_eq!(of(FD | FD_ERRORS, row), [idle, idle]);
    }
    tree.holds(1, &[9]);
    assert_eq!(of(FD | FD_ERRORS, row), [idle, idle]);

    // seen in both at once, it counts once
    row.fd(2, 2, [600, 600, 12, 6]);
    tree.holds(0, &[9]);
    assert_eq!(of(FD | FD_ERRORS, row), [(300, 300, 6), idle]);
    // the plugin stops to count errors: the held rate of errors goes
    assert_eq!(of(FD, row), [(300, 300, 0), idle]);
}

#[test]
fn traffic_lasts_as_long_as_its_interval() {
    let (plugin, tree) = (Plugin::new(), Tree::new(1));
    let mut reader = Reader::of(plugin.segment());
    let (mut with, mut without) = (Process::new(1), Process::new(2));
    with.socket(10, 100);
    without.socket(0, 7);
    tree.holds(0, &[1, 2]);
    let mut of = |age: u64| {
        plugin.publish(SOCKET, &[with, without]);
        plugin.header(SOCKET, 10, NOW - age, 2);
        let sum = read(&mut reader, &tree).cgroups[&0].socket.unwrap();
        (sum.bytes_received, sum.update_every)
    };
    assert_eq!(of(0), (107, 10));
    // a process that says no interval has that of the charts
    assert_eq!(of(1_500_000), (100, 10));
    assert_eq!(of(11_000_000), (0, 10));
}

#[test]
fn what_is_not_published_is_not_given() {
    let (plugin, tree) = (Plugin::new(), Tree::new(1));
    let mut reader = Reader::of(plugin.segment());
    assert!(reader.read(&tree.snapshot, 1).is_none());
    plugin.publish(0, &[]);
    let round = read(&mut reader, &tree);
    assert!(round.cgroups.is_empty() && round.fd_errors.is_none());
    plugin.publish(SOCKET, &[]);
    let values = read(&mut reader, &tree).cgroups[&0];
    assert!(values.socket.is_some() && values.cachestat.is_none() && values.fd.is_none());
}

#[test]
fn charts_begin_with_their_group_and_end_with_their_cgroup() {
    let (plugin, mut tree) = (Plugin::new(), Tree::new(2));
    let service = Cgroup {
        instance: 1,
        id: "/c1".to_owned(),
        chart_id: "c1".to_owned(),
        service: true,
        state: State::Enabled,
        ..Cgroup::default()
    };
    tree.snapshot.cgroups[1] = Arc::new(service);
    let recorder = Recorder::new();
    let setup = Setup::bare(MemoryOptions::new([]), tree.dir.path().into(), 1);
    let mut charts = Charts::of(&setup.env(&MODULE), Reader::of(plugin.segment()));
    let mut tick = |plugin: &Plugin, flags, rows: &[Process]| {
        plugin.publish(flags, rows);
        let cx = Cx {
            sink: &*recorder,
            tick: Tick::read(1),
        };
        charts.tick(&cx, &tree.snapshot);
        for cgroup in &tree.snapshot.cgroups {
            charts.update(&cx, &tree.snapshot, cgroup);
        }
        recorder.charts()
    };
    let all = CACHESTAT | SOCKET | DCSTAT | FD | FD_ERRORS;
    tree.holds(1, &[5]);
    let mut row = Process::new(5);
    let found = tick(&plugin, all, &[row]);
    // those of the directory cache and of files for each cgroup, the others only with activity
    assert_eq!(found.len(), 2 * (4 + 4));

    row.cachestat(1, 3, 1, 2);
    row.socket(10, 500);
    let found = tick(&plugin, all, &[row]);
    assert_eq!(found.len(), 2 * (4 + 4) + 4 + 8);
    let chart = |id: &str| {
        let found = found.iter().find(|(known, _)| known.ends_with(id));
        found.map(|(_, chart)| chart.clone()).expect(id)
    };
    let ratio = chart(".cachestat_ratio");
    assert_eq!(ratio.context, "systemd.service.cachestat_ratio");
    assert_eq!((ratio.module.as_str(), ratio.priority), ("systemd", 24_200));
    assert_eq!(ratio.value("ratio"), Some(75));
    let bandwidth = chart(".total_bandwidth");
    let received = bandwidth.dimension("received").unwrap();
    assert_eq!(
        (received.value, received.multiplier, received.divisor),
        (Some(500), 8, 10_000)
    );
    assert_eq!(
        chart(".fd_open").dimension("calls").unwrap().divisor,
        1_000_000_000
    );

    let found = tick(&plugin, FD, &[row]);
    let gone = |id: &str| {
        let found = found.iter().find(|(known, _)| known.ends_with(id));
        found.is_some_and(|(_, chart)| chart.obsolete)
    };
    assert!(gone(".fd_open_error") && !gone(".fd_open") && !gone(".total_bandwidth"));

    charts.remove(1);
    let found = recorder.charts();
    let alive = found.values().filter(|chart| !chart.obsolete).count();
    // the container keeps its charts of the directory cache and of files
    assert_eq!(alive, 4 + 2);
}
