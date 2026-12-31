// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
};

use super::*;

/// Rows of one letter four times.
#[derive(Debug, PartialEq)]
struct Letter(u8);

impl Row for Letter {
    const SEGMENT: &'static str = "letters";
    const SEMAPHORE: &'static str = "letters-lock";
    const SIZE: usize = 4;
    const MAX: usize = 100;
    fn read(row: &[u8]) -> Self {
        assert_eq!(row, [row[0]; 4]);
        Self(row[0])
    }
}

#[derive(Clone, Default)]
struct TestLock(Arc<AtomicBool>);

impl Lock for TestLock {
    fn try_lock(&self) -> io::Result<bool> {
        Ok(!self.0.swap(true, Relaxed))
    }
    fn unlock(&self) {
        self.0.store(false, Relaxed);
    }
}

/// The writer, and one that reads.
struct Rig {
    directory: tempfile::TempDir,
    lock: TestLock,
    now: Arc<AtomicU64>,
    segment: Segment<Letter>,
}

impl Rig {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let (lock, now) = (TestLock::default(), Arc::new(AtomicU64::new(0)));
        let (its_lock, its_now) = (lock.clone(), now.clone());
        Self {
            segment: Segment::new(
                directory.path().join("rows"),
                Box::new(move || Ok(Box::new(its_lock.clone()))),
                Box::new(move || its_now.load(Relaxed)),
            ),
            directory,
            lock,
            now,
        }
    }

    fn path(&self) -> PathBuf {
        self.directory.path().join("rows")
    }

    /// Publishes at 10 seconds, every 10 seconds, with `live` in the header.
    fn write(&self, live: u32, letters: &str) {
        let mut bytes = Vec::new();
        bytes.extend(2u32.to_ne_bytes());
        bytes.extend(10u32.to_ne_bytes());
        bytes.extend(10_000_000u64.to_ne_bytes());
        bytes.extend(live.to_ne_bytes());
        bytes.extend(1u32.to_ne_bytes());
        bytes.extend(letters.bytes().flat_map(|letter| [letter; 4]));
        fs::write(self.path(), bytes).unwrap();
    }

    /// The letters that are read at a time in seconds.
    fn read(&mut self, now: u64) -> Option<String> {
        self.now.store(now * 1_000_000, Relaxed);
        let published = self.segment.refresh()?;
        assert_eq!(published.age, (now - 10) * 1_000_000);
        Some(published.rows.iter().map(|row| row.0 as char).collect())
    }
}

#[test]
fn only_live_rows_of_a_live_writer() {
    let mut rig = Rig::new();
    assert_eq!(rig.read(11), None);
    assert_eq!(rig.segment.refused(), None);
    rig.write(2, "abc");
    assert_eq!(rig.read(11).as_deref(), Some("ab"));
    assert!(!rig.lock.0.load(Relaxed), "it was not given back");
    // more than there is room for
    rig.write(9, "xyz");
    assert_eq!(rig.read(35).as_deref(), Some("xyz"));
    assert_eq!(rig.read(36), None);
    assert_eq!(rig.read(20).as_deref(), Some("xyz"));
}

#[test]
fn more_rows_than_are_read_at_once() {
    let mut rig = Rig::new();
    let letters = "abcdefghij".repeat(10);
    rig.write(100, &letters);
    assert_eq!(rig.read(11), Some(letters));
}

#[test]
fn what_the_writer_does_not_make_is_refused() {
    let mut rig = Rig::new();
    fs::write(rig.path(), []).unwrap();
    assert_eq!(rig.read(11), None);
    assert_eq!(rig.segment.refused(), None, "it is just being made");
    for length in [10, Header::SIZE, Header::SIZE + 5, Header::SIZE + 101 * 4] {
        fs::write(rig.path(), vec![0; length]).unwrap();
        assert_eq!(rig.read(11), None);
        assert!(rig.segment.refused().is_some(), "{length} bytes");
    }
    fs::remove_file(rig.path()).unwrap();
    let other = rig.directory.path().join("other");
    fs::write(&other, vec![0; Header::SIZE + 4]).unwrap();
    std::os::unix::fs::symlink(other, rig.path()).unwrap();
    assert_eq!(rig.read(11), None);
    assert_eq!(rig.segment.refused(), Some("it cannot be opened"));
}

#[test]
fn a_new_segment_is_found() {
    let mut rig = Rig::new();
    rig.write(1, "a");
    assert_eq!(rig.read(11).as_deref(), Some("a"));
    fs::rename(rig.path(), rig.directory.path().join("old")).unwrap();
    rig.write(2, "bc");
    assert_eq!(rig.read(11).as_deref(), Some("bc"));
    fs::remove_file(rig.path()).unwrap();
    assert_eq!(rig.read(11), None);
}

#[test]
fn a_writer_that_died_with_the_lock() {
    let mut rig = Rig::new();
    rig.write(1, "a");
    assert_eq!(rig.read(11).as_deref(), Some("a"));
    rig.write(1, "b");
    rig.lock.0.store(true, Relaxed);
    // the last copy, until it is too old
    for _ in 0..4 {
        assert_eq!(rig.read(12).as_deref(), Some("a"));
    }
    assert_eq!(rig.read(36), None);
    rig.lock.unlock();
    assert_eq!(rig.read(13).as_deref(), Some("b"));
}

#[test]
fn a_semaphore_that_others_can_write_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let directory = tempfile::tempdir().unwrap();
    assert_eq!(lock::open(directory.path(), "x").err(), Some(None));
    let file = directory.path().join("sem.x");
    fs::write(&file, [0; 64]).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(matches!(lock::open(directory.path(), "x"), Err(Some(_))));
}
