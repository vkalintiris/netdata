// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads a segment of shared memory: a header, and rows of one size.
//!
//! The segment is a file that is read, not mapped: a writer that cuts it cannot hurt the reader. A named semaphore keeps
//! writer and readers apart. Both must belong to the user who started this program, as the eBPF plugin makes them.

use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use nd_sys::NamedSemaphore;
use nix::{
    libc,
    time::{ClockId, clock_gettime},
    unistd::getuid,
};

use super::Bytes;

/// The writer holds the semaphore only while it copies.
const PATIENCE: Duration = Duration::from_millis(200);
const HEADER: usize = 24;
/// A writer that does not tell its interval is gone after this time.
const STALE_US: u64 = 60_000_000;

/// Where a segment is, and its form.
pub(super) struct Segment {
    dir: PathBuf,
    name: &'static str,
    semaphore: &'static str,
    row: usize,
    rows_max: usize,
}

/// A copy of what the plugin published last.
#[derive(Debug)]
pub(super) struct Published {
    /// Which columns of the rows have numbers.
    pub flags: u32,
    pub rows: Vec<u8>,
}

/// What keeps the writer out while the segment is read.
pub(super) trait Lock {
    fn try_lock(&self) -> io::Result<bool>;
    fn unlock(&self);
}

impl Lock for NamedSemaphore {
    fn try_lock(&self) -> io::Result<bool> {
        self.try_wait()
    }
    fn unlock(&self) {
        self.post();
    }
}

impl Segment {
    pub fn new(name: &'static str, semaphore: &'static str, row: usize, rows_max: usize) -> Self {
        Self {
            dir: "/dev/shm".into(),
            name,
            semaphore,
            row,
            rows_max,
        }
    }

    #[cfg(test)]
    pub fn at(self, dir: &Path) -> Self {
        Self {
            dir: dir.into(),
            ..self
        }
    }

    /// None when no writer lives.
    pub fn read(&self) -> Option<Published> {
        let file = self.open()?;
        let semaphore = open_semaphore(&self.dir, self.semaphore)?;
        self.copy(&file, &semaphore, monotonic_us)
    }

    fn open(&self) -> Option<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.dir.join(self.name))
            .ok()?;
        let meta = file.metadata().ok()?;
        (meta.is_file() && meta.uid() == getuid().as_raw()).then_some(file)
    }

    fn copy(&self, file: &File, lock: &impl Lock, now: impl Fn() -> u64) -> Option<Published> {
        let start = Instant::now();
        while !lock.try_lock().ok()? {
            // a writer that died with it
            if start.elapsed() >= PATIENCE {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let copy = self.read_rows(file);
        let now = now();
        lock.unlock();
        let (header, published) = copy?;

        let header = Bytes(&header);
        let (every, at) = (header.u32(4), header.u64(8));
        let limit = match every {
            0 => STALE_US,
            every => (u64::from(every) * 2 + 5) * 1_000_000,
        };
        // zero: the writer said that it ends
        let is_alive = at != 0 && now.checked_sub(at).is_some_and(|age| age <= limit);
        is_alive.then_some(published)
    }

    fn read_rows(&self, file: &File) -> Option<([u8; HEADER], Published)> {
        let mut header = [0; HEADER];
        file.read_exact_at(&mut header, 0).ok()?;
        let count = (Bytes(&header).u32(16) as usize).min(self.rows_max);
        let mut rows = vec![0; count * self.row];
        file.read_exact_at(&mut rows, HEADER as u64).ok()?;
        let flags = Bytes(&header).u32(0);
        Some((header, Published { flags, rows }))
    }
}

/// `sem_open` maps the file of the semaphore, so it must be one that nobody else can cut.
fn open_semaphore(dir: &Path, name: &str) -> Option<NamedSemaphore> {
    let meta = fs::symlink_metadata(dir.join(format!("sem.{name}"))).ok()?;
    let is_ours = meta.uid() == 0 || meta.uid() == getuid().as_raw();
    let is_whole = meta.len() >= size_of::<libc::sem_t>() as u64;
    if !meta.is_file() || !is_ours || !is_whole || meta.mode() & 0o002 != 0 {
        return None;
    }
    NamedSemaphore::open(&CString::new(format!("/{name}")).ok()?).ok()
}

/// The clock that the writer uses.
fn monotonic_us() -> u64 {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(0, |now| Duration::from(now).as_micros() as u64)
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    use super::*;

    /// A semaphore that is free or taken.
    pub struct Free(pub Cell<bool>);

    impl Lock for Free {
        fn try_lock(&self) -> io::Result<bool> {
            Ok(self.0.replace(false))
        }
        fn unlock(&self) {
            self.0.set(true);
        }
    }

    /// The bytes of a segment that was published at 10 seconds, every 10 seconds.
    pub fn segment(flags: u32, live: u32, rows: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for number in [flags, 10] {
            bytes.extend(number.to_ne_bytes());
        }
        bytes.extend(10_000_000u64.to_ne_bytes());
        for number in [live, 1] {
            bytes.extend(number.to_ne_bytes());
        }
        bytes.extend(rows);
        bytes
    }

    impl Segment {
        /// What a reader gets that comes at `now` seconds.
        pub fn read_at(&self, now: u64) -> Option<Published> {
            let lock = Free(Cell::new(true));
            let copy = self.copy(&self.open()?, &lock, || now * 1_000_000);
            assert!(lock.0.get(), "it was not given back");
            copy
        }
    }

    fn written(bytes: &[u8]) -> (tempfile::TempDir, Segment) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("rows"), bytes).unwrap();
        let segment = Segment::new("rows", "sem", 4, 3).at(dir.path());
        (dir, segment)
    }

    #[test]
    fn only_live_rows_of_a_live_writer_count() {
        let (_dir, segment) = written(&segment(2, 2, b"aaaabbbbcccc"));
        let found = segment.read_at(35).unwrap();
        assert_eq!((found.flags, &*found.rows), (2, &b"aaaabbbb"[..]));
        assert!(segment.read_at(36).is_none(), "stale");
        assert!(
            segment.read_at(9).is_none(),
            "from before the machine started"
        );
    }

    #[test]
    fn broken_segments_are_refused() {
        for bytes in [vec![], vec![0; 10], vec![0; 24], segment(2, 3, b"aaaa")] {
            let (_dir, segment) = written(&bytes);
            assert!(segment.read_at(11).is_none());
        }
        // more rows than the plugin makes
        let (_dir, many) = written(&segment(2, u32::MAX, b"aaaabbbbccccdddd"));
        assert_eq!(many.read_at(11).unwrap().rows.len(), 12);
    }

    #[test]
    fn links_and_dead_writers_do_not_stop_us() {
        let (dir, segment) = written(&segment(2, 0, b""));
        let held = Free(Cell::new(false));
        let file = segment.open().unwrap();
        assert!(segment.copy(&file, &held, || 11_000_000).is_none());
        fs::rename(dir.path().join("rows"), dir.path().join("other")).unwrap();
        std::os::unix::fs::symlink("other", dir.path().join("rows")).unwrap();
        assert!(segment.open().is_none());
        assert!(open_semaphore(dir.path(), "none").is_none());
    }
}
