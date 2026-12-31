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
    sys::Semaphore,
};

/// The segment and the semaphore of version 6. Another version has other names.
const SEGMENT: &str = "netdata_shm_integration_ebpfgo_v6";
const SEMAPHORE: &str = "netdata_sem_integration_ebpfgo_v6";
/// How long the writer may hold the semaphore before the last copy is used again.
const PATIENCE: Duration = Duration::from_millis(200);
/// After this many waits in vain it is taken only if it is free, so that a writer that died with it costs nothing.
const FAILURES: u32 = 3;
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

/// Why something of the plugin is not used; None when it is not there.
pub(super) type Refusal = Option<&'static str>;

/// Opens the semaphore of a segment.
pub(super) type OpenLock = Box<dyn Fn() -> Result<Box<dyn Lock>, Refusal> + Send>;

/// The semaphore as the plugin makes it. One that somebody else may write to could be cut under our feet.
fn open_semaphore(dir: &Path) -> Result<Box<dyn Lock>, Refusal> {
    let file = fs::symlink_metadata(dir.join(format!("sem.{SEMAPHORE}"))).map_err(refusal)?;
    let owner = file.uid() == 0 || file.uid() == nix::unistd::getuid().as_raw();
    let whole = file.len() >= std::mem::size_of::<libc::sem_t>() as u64;
    if !file.is_file() || !owner || !whole || file.mode() & 0o002 != 0 {
        return Err(Some(
            "its semaphore is not a file of this user or of root that only they write",
        ));
    }
    let name = CString::new(format!("/{SEMAPHORE}")).map_err(|_| None)?;
    let semaphore = Semaphore::open(&name).map_err(refusal)?;
    Ok(Box::new(semaphore))
}

fn refusal(error: io::Error) -> Refusal {
    (error.kind() != io::ErrorKind::NotFound).then_some("it cannot be opened")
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
    /// Waits for the semaphore that were in vain, since it was last taken.
    failures: u32,
    /// What was last said about why it is not used.
    refused: Refusal,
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
            failures: 0,
            refused: None,
        }
    }

    fn close(&mut self) {
        self.open = None;
        self.copy = None;
    }

    /// Only a regular file of the user of the daemon, of a size that the plugin makes.
    fn open(&self) -> Result<Open, Refusal> {
        let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(&self.path)
            .map_err(refusal)?;
        let meta = file.metadata().map_err(refusal)?;
        if !meta.is_file() {
            return Err(Some("it is not a regular file"));
        }
        if meta.uid() != nix::unistd::getuid().as_raw() {
            return Err(Some("it is of another user"));
        }
        // empty between its creation and its sizing
        if meta.len() == 0 {
            return Err(None);
        }
        let entries = usize::try_from(meta.len())
            .ok()
            .and_then(|length| length.checked_sub(HEADER))
            .filter(|entries| entries % ROW == 0 && (1..=ROWS_MAX).contains(&(entries / ROW)))
            .ok_or(Some("its size is not one that the plugin makes"))?;
        Ok(Open {
            file,
            identity: (meta.dev(), meta.ino(), meta.len()),
            rows: entries / ROW,
            lock: None,
        })
    }

    /// Says why it is not used, once for as long as the reason stays.
    fn refuse(&mut self, why: Refusal) {
        if let Some(why) = why.filter(|why| self.refused != Some(why)) {
            tracing::warn!(
                "the shared memory '{}' of the eBPF plugin is not used: {why}",
                self.path.display()
            );
        }
        self.refused = why;
    }

    #[cfg(test)]
    pub fn refused(&self) -> Refusal {
        self.refused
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
            match self.open() {
                Ok(open) => self.open = Some(open),
                Err(why) => {
                    self.refuse(why);
                    return None;
                }
            }
        }
        if self.open.as_ref()?.lock.is_none() {
            match (self.open_lock)() {
                Ok(lock) => self.open.as_mut()?.lock = Some(lock),
                Err(why) => {
                    self.refuse(why);
                    return None;
                }
            }
        }
        self.refused = None;
        let open = self.open.as_mut()?;
        let lock = open.lock.as_deref()?;
        let patience = if self.failures < FAILURES {
            PATIENCE
        } else {
            Duration::ZERO
        };
        let start = Instant::now();
        let locked = loop {
            match lock.try_lock() {
                Ok(true) => break true,
                Ok(false) if start.elapsed() < patience => {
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
        if locked {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
            if self.failures == FAILURES {
                tracing::warn!(
                    "the semaphore of the eBPF plugin stays taken; it is no longer waited for"
                );
            }
            // a plugin that started again may have made a new one
            if self.failures >= FAILURES {
                open.lock = None;
            }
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
