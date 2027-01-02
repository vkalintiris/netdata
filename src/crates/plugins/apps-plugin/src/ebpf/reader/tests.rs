// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use ebpf_shm::{Lock, SAMPLE};

use super::*;
use crate::{
    ebpf::Calls,
    process::Process,
    targets::{Family, Limits, TargetId},
};

/// Where the one row of the sample starts.
const ROW: usize = 24;
/// Where in the row the numbers stand that the tests change: the page cache and the files tell by `ct` that an interval
/// is new, and the directory cache has three numbers for now and three for before.
const PAGE_CACHE_CT: usize = 104;
const DIRECTORY_NOW: usize = 200;
const DIRECTORY_BEFORE: usize = 224;
const FILES_CT: usize = 256;
/// When it was published.
const PUBLISHED: u64 = 123_456_789_012;
/// Which numbers there are.
const DCSTAT: u32 = 4;
const FD: u32 = 8;
const ALL: u32 = 1 | DCSTAT | FD | 16;

struct Free;

impl Lock for Free {
    fn try_lock(&self) -> io::Result<bool> {
        Ok(true)
    }
    fn unlock(&self) {}
}

struct Rig {
    directory: tempfile::TempDir,
    bytes: Vec<u8>,
    now: Arc<AtomicU64>,
    ebpf: Ebpf,
    table: Table,
    apps: Family<String>,
    app: TargetId,
}

impl Rig {
    /// One process, with what the fixture has for it.
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("segment");
        let mut apps = Family::new(
            "app",
            Limits {
                targets: 9,
                retire_after: 9,
            },
        );
        let app = apps.add_permanent("app".into(), "app");
        let mut table = Table::default();
        let mut process = Process::new(1001);
        process.member.app = Some(app);
        table.push(process);
        table.push(Process::new(5));
        table.arrange();
        let now = Arc::new(AtomicU64::new(PUBLISHED));
        let clock = now.clone();
        let clock = Box::new(move || clock.load(Relaxed));
        Self {
            ebpf: Ebpf {
                segment: Segment::new(path, Box::new(|| Ok(Box::new(Free))), clock),
            },
            now,
            directory,
            bytes: SAMPLE.to_vec(),
            table,
            apps,
            app,
        }
    }

    fn path(&self) -> std::path::PathBuf {
        self.directory.path().join("segment")
    }

    fn flags(&mut self, flags: u32) {
        self.bytes[..4].copy_from_slice(&flags.to_ne_bytes());
    }

    fn set(&mut self, at: usize, value: u64) {
        self.bytes[ROW + at..ROW + at + 8].copy_from_slice(&value.to_ne_bytes());
    }

    fn update(&mut self, now: u64) -> Available {
        write(&self.path(), &self.bytes);
        self.now.store(now, Relaxed);
        self.ebpf.update(&mut self.table, &mut self.apps.targets)
    }

    fn totals(&self) -> Totals {
        self.apps.targets.get(self.app).unwrap().usage.ebpf
    }
}

/// In place, as the plugin does.
fn write(path: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
}

#[test]
fn an_interval_is_added_once() {
    let mut rig = Rig::new();
    rig.flags(ALL);
    let available = rig.update(PUBLISHED);
    assert!(available.page_cache && available.directory_cache && available.failed_calls);
    let totals = rig.totals();
    let cache = totals.page_cache;
    assert_eq!(
        (cache.hits, cache.misses, cache.dirty, cache.ratio()),
        (14, 15, 13, 48)
    );
    let calls = Calls {
        opened: 42,
        closed: 43,
        open_failed: 44,
        close_failed: 45,
    };
    assert_eq!(totals.calls, calls);

    // the same once more: counters stay, and what is of an interval ends
    rig.update(PUBLISHED);
    let totals = rig.totals();
    assert_eq!(
        (totals.page_cache.hits, totals.page_cache.ratio()),
        (14, 100)
    );
    assert_eq!(totals.calls, calls);

    // the next interval
    rig.set(PAGE_CACHE_CT, 12);
    rig.set(FILES_CT, 42);
    rig.update(PUBLISHED + 1);
    let totals = rig.totals();
    assert_eq!((totals.page_cache.hits, totals.calls.opened), (28, 84));
}

#[test]
fn the_directory_cache_is_of_one_interval() {
    let mut rig = Rig::new();
    rig.flags(DCSTAT);
    // references, slow and not found
    for (at, numbers) in [
        (DIRECTORY_NOW, [110, 25, 12]),
        (DIRECTORY_BEFORE, [10, 5, 2]),
    ] {
        for (i, number) in numbers.into_iter().enumerate() {
            rig.set(at + i * 8, number);
        }
    }
    let available = rig.update(PUBLISHED);
    assert!(!available.page_cache && !available.calls);
    let cache = rig.totals().directory_cache;
    assert_eq!(
        (cache.references, cache.slow, cache.not_found, cache.ratio()),
        (100, 20, 10, 90)
    );
    rig.update(PUBLISHED);
    let cache = rig.totals().directory_cache;
    assert_eq!((cache, cache.ratio()), (DirectoryCache::default(), 0));
}

#[test]
fn failed_calls_need_their_own_flag() {
    let mut rig = Rig::new();
    rig.flags(FD);
    let available = rig.update(PUBLISHED);
    assert!(available.calls && !available.failed_calls);
    let calls = rig.totals().calls;
    assert_eq!((calls.opened, calls.open_failed), (42, 0));
}

#[test]
fn nothing_is_there_without_a_plugin_that_lives() {
    let mut rig = Rig::new();
    let missing = rig.ebpf.update(&mut rig.table, &mut rig.apps.targets);
    assert_eq!(missing, Available::default());
    // the fixture says 7 seconds between two publications
    let limit = 19_000_000;
    assert!(rig.update(PUBLISHED + limit).page_cache);
    assert_eq!(rig.update(PUBLISHED + limit + 1), Available::default());
}
