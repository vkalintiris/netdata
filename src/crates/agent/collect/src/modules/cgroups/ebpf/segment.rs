// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the shared memory of the eBPF plugin.
//!
//! The segment is read with `pread` and not mapped: a writer that cuts the file cannot make the daemon fault. A writer of
//! the user of the daemon is trusted with the numbers, and with nothing else.

use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    layout::{HEADER, Header, ROW, ROWS_MAX, Row},
    sys::{self, Semaphore},
};

/// The segment and the semaphore of version 6. Another version has other names.
const SEGMENT: &str = "netdata_shm_integration_ebpfgo_v6";
const SEMAPHORE: &str = "netdata_sem_integration_ebpfgo_v6";
/// How long the writer may hold the semaphore before the last copy is used again.
const PATIENCE: Duration = Duration::from_millis(200);
const ROWS_AT_ONCE: usize = 64;
/// A writer that does not say its interval is gone after this.
const STALE: u64 = 60_000_000;

/// What keeps the writer and the readers apart.
pub(super) trait Lock: Send {
    fn try_lock(&self) -> io::Result<bool>;
    /// Only after [`Self::try_lock`] said true.
    fn unlock(&self);
}

impl Lock for Semaphore {
    fn try_lock(&self) -> io::Result<bool> {
        self.try_wait()
    }
    fn unlock(&self) {
        self.post();
    }
}

/// Opens the semaphore of a segment.
pub(super) type OpenLock = Box<dyn Fn() -> Option<Box<dyn Lock>> + Send>;

/// The semaphore as the plugin makes it. One that somebody else may write to could be cut under our feet.
fn open_semaphore(dir: &Path) -> Option<Box<dyn Lock>> {
    let file = fs::symlink_metadata(dir.join(format!("sem.{SEMAPHORE}"))).ok()?;
    let owner = file.uid() == 0 || file.uid() == sys::user();
    let whole = file.len() >= std::mem::size_of::<libc::sem_t>() as u64;
    if !file.is_file() || !owner || !whole || file.mode() & 0o002 != 0 {
        return None;
    }
    let name = CString::new(format!("/{SEMAPHORE}")).ok()?;
    let semaphore = Semaphore::open(&name).ok()?;
    Some(Box::new(semaphore))
}

/// The monotonic clock in microseconds, which the writer stamps with.
pub(super) fn monotonic() -> u64 {
    nix::time::clock_gettime(nix::time::ClockId::CLOCK_MONOTONIC).map_or(0, |time| {
        time.tv_sec() as u64 * 1_000_000 + time.tv_nsec() as u64 / 1000
    })
}

struct Open {
    file: File,
    /// Device, inode and length: another segment has other ones.
    identity: (u64, u64, u64),
    rows: usize,
    lock: Option<Box<dyn Lock>>,
}

/// The last copy of the rows.
#[derive(Default)]
struct Copy {
    header: Header,
    rows: Vec<Row>,
}

impl Copy {
    /// False when the file is shorter than it was.
    fn read(&mut self, open: &Open, buffer: &mut Vec<u8>) -> bool {
        let mut header = [0; HEADER];
        if open.file.read_exact_at(&mut header, 0).is_err() {
            return false;
        }
        self.header = Header::read(&header);
        let live = (self.header.live as usize).min(open.rows);
        self.rows.clear();
        self.rows.reserve(live);
        buffer.resize(ROWS_AT_ONCE * ROW, 0);
        while self.rows.len() < live {
            let count = (live - self.rows.len()).min(ROWS_AT_ONCE);
            let at = (HEADER + self.rows.len() * ROW) as u64;
            let Some(part) = buffer.get_mut(..count * ROW) else {
                return false;
            };
            if open.file.read_exact_at(part, at).is_err() {
                return false;
            }
            let rows = part.as_chunks::<ROW>().0;
            self.rows.extend(rows.iter().map(|row| Row::read(row)));
        }
        true
    }
}

/// What the plugin published.
pub(super) struct Published<'a> {
    pub header: Header,
    /// Microseconds since then.
    pub age: u64,
    rows: &'a [Row],
}

impl Published<'_> {
    /// The row of a process. Rows that are not sorted are not all found.
    pub fn row(&self, pid: u32) -> Option<&Row> {
        let at = self.rows.binary_search_by_key(&pid, |row| row.pid).ok()?;
        self.rows.get(at)
    }
}

pub(super) struct Segment {
    path: PathBuf,
    open_lock: OpenLock,
    open: Option<Open>,
    copy: Option<Copy>,
    buffer: Vec<u8>,
}

impl Segment {
    /// The one of the plugin, in the shared memory of the system.
    pub fn system() -> Self {
        let dir = Path::new("/dev/shm");
        Self::new(dir.join(SEGMENT), Box::new(move || open_semaphore(dir)))
    }

    pub fn new(path: PathBuf, open_lock: OpenLock) -> Self {
        Self {
            path,
            open_lock,
            open: None,
            copy: None,
            buffer: Vec::new(),
        }
    }

    fn close(&mut self) {
        self.open = None;
        self.copy = None;
    }

    /// Only a regular file of the user of the daemon, of a size that the plugin makes.
    fn open(&self) -> Option<Open> {
        let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(&self.path)
            .ok()?;
        let meta = file.metadata().ok()?;
        let entries = usize::try_from(meta.len()).ok()?.checked_sub(HEADER)?;
        let rows = entries / ROW;
        if !meta.is_file()
            || meta.uid() != sys::user()
            || entries % ROW != 0
            || !(1..=ROWS_MAX).contains(&rows)
        {
            return None;
        }
        Some(Open {
            file,
            identity: (meta.dev(), meta.ino(), meta.len()),
            rows,
            lock: None,
        })
    }

    /// Takes what is there now, `now` being the monotonic clock. None when no writer lives.
    pub fn refresh(&mut self, now: impl Fn() -> u64) -> Option<Published<'_>> {
        if let Some(open) = &self.open {
            let found = fs::metadata(&self.path).map(|m| (m.dev(), m.ino(), m.len()));
            if found.ok() != Some(open.identity) {
                self.close();
            }
        }
        if self.open.is_none() {
            self.open = Some(self.open()?);
        }
        let open = self.open.as_mut()?;
        if open.lock.is_none() {
            open.lock = Some((self.open_lock)()?);
        }
        let lock = open.lock.as_deref()?;
        let start = Instant::now();
        let locked = loop {
            match lock.try_lock() {
                Ok(true) => break true,
                Ok(false) if start.elapsed() < PATIENCE => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                _ => break false,
            }
        };
        let mut whole = true;
        if locked {
            let mut copy = self.copy.take().unwrap_or_default();
            whole = copy.read(open, &mut self.buffer);
            self.copy = Some(copy);
        }
        let now = now();
        if let Some(lock) = open.lock.as_deref().filter(|_| locked) {
            lock.unlock();
        }
        if !whole {
            self.close();
            return None;
        }
        let header = self.copy.as_ref()?.header;
        let age = match header.published {
            0 => u64::MAX,
            published => now.checked_sub(published).unwrap_or(u64::MAX),
        };
        let stale = match header.update_every {
            0 => STALE,
            every => (u64::from(every) * 2 + 5) * 1_000_000,
        };
        if age > stale {
            self.close();
            return None;
        }
        let rows = &self.copy.as_ref()?.rows;
        Some(Published { header, age, rows })
    }
}
