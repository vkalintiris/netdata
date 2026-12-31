// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads a segment: a header, and rows of one size.
//!
//! The segment is a file that is read and not mapped: a writer that cuts it cannot make the reader fault. A writer of our user is trusted
//! with the numbers, and with nothing else.

use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use nix::{
    libc,
    time::{ClockId, clock_gettime},
    unistd::getuid,
};

use crate::{
    Header, Lock, Process, Refusal,
    bytes::Bytes,
    lock::{self, Waiting, refusal},
};

const ROWS_AT_ONCE: usize = 64;

/// One sort of rows, and the segment that has them. Another version of the rows has other names.
pub trait Row: Sized {
    const SEGMENT: &'static str;
    const SEMAPHORE: &'static str;
    /// In bytes.
    const SIZE: usize;
    /// The most rows that the writer makes a segment for.
    const MAX: usize;
    /// Takes a row out of [`Self::SIZE`] bytes.
    fn read(row: &[u8]) -> Self;
}

type OpenLock = Box<dyn Fn() -> Result<Box<dyn Lock>, Refusal> + Send>;
type Clock = Box<dyn Fn() -> u64 + Send>;

pub struct Segment<R> {
    path: PathBuf,
    open_lock: OpenLock,
    /// Microseconds of the clock that the writer uses.
    clock: Clock,
    open: Option<Open>,
    copy: Option<Copy<R>>,
    buffer: Vec<u8>,
    waiting: Waiting,
    /// What was last said about why it is not used.
    refused: Refusal,
}

struct Open {
    file: File,
    identity: Identity,
    rows: usize,
    lock: Option<Box<dyn Lock>>,
}

/// Device, inode and length: another segment has other ones.
type Identity = (u64, u64, u64);

fn identity(meta: &fs::Metadata) -> Identity {
    (meta.dev(), meta.ino(), meta.len())
}

struct Copy<R> {
    header: Header,
    rows: Vec<R>,
}

/// What the writer published last. It is a copy, so the writer does not wait for whoever looks at it.
pub struct Published<'a, R> {
    pub header: Header,
    /// Microseconds since then.
    pub age: u64,
    /// Those of processes are sorted by id.
    pub rows: &'a [R],
}

impl Published<'_, Process> {
    pub fn process(&self, pid: u32) -> Option<&Process> {
        let at = self.rows.binary_search_by_key(&pid, |row| row.pid).ok()?;
        self.rows.get(at)
    }
}

impl<R: Row> Segment<R> {
    /// The one that the writer makes in the shared memory of the system.
    pub fn system() -> Self {
        let dir = Path::new("/dev/shm");
        Self::new(
            dir.join(R::SEGMENT),
            Box::new(move || lock::open(dir, R::SEMAPHORE)),
            Box::new(monotonic),
        )
    }

    /// For tests: any file, with a lock and a clock of the test.
    pub fn new(path: PathBuf, open_lock: OpenLock, clock: Clock) -> Self {
        Self {
            path,
            open_lock,
            clock,
            open: None,
            copy: None,
            buffer: Vec::new(),
            waiting: Waiting::default(),
            refused: None,
        }
    }

    /// Why the segment is not used; None also when there is none.
    pub fn refused(&self) -> Refusal {
        self.refused
    }

    /// Takes what is there now. None when no writer lives.
    pub fn refresh(&mut self) -> Option<Published<'_, R>> {
        let opened = self.open_again();
        self.refuse(opened.err().flatten());
        let open = self.open.as_mut()?;
        let lock = open.lock.as_deref()?;

        let now;
        if self.waiting.take(lock) {
            let copy = self.copy.take();
            self.copy = Copy::read(copy, open, &mut self.buffer);
            now = (self.clock)();
            lock.unlock();
        } else {
            now = (self.clock)();
            if self.waiting.is_in_vain() {
                open.lock = None;
            }
        }
        // without a new copy the last one is still good for a while
        let age = self.copy.as_ref().and_then(|copy| copy.header.age(now));
        if age.is_none() {
            self.close();
        }
        let copy = self.copy.as_ref()?;
        Some(Published {
            header: copy.header,
            age: age?,
            rows: &copy.rows,
        })
    }

    fn close(&mut self) {
        self.open = None;
        self.copy = None;
    }

    /// Makes sure that the file and the semaphore that are open are those of the writer of now.
    fn open_again(&mut self) -> Result<(), Refusal> {
        let found = fs::symlink_metadata(&self.path).ok();
        let found = found.as_ref().map(identity);
        if self.open.as_ref().map(|open| open.identity) != found {
            self.close();
        }
        let open = match &mut self.open {
            Some(open) => open,
            none => none.insert(open::<R>(&self.path)?),
        };
        if open.lock.is_none() {
            open.lock = Some((self.open_lock)()?);
        }
        Ok(())
    }

    /// Says why it is not used, once for as long as the reason stays.
    fn refuse(&mut self, why: Refusal) {
        if let Some(why) = why.filter(|why| self.refused != Some(why)) {
            tracing::warn!(
                "the shared memory '{}' of ebpf-go.plugin is not used: {why}",
                self.path.display()
            );
        }
        self.refused = why;
    }
}

/// Only a regular file of our user, who is that of the writer too, of a size that the writer makes.
fn open<R: Row>(path: &Path) -> Result<Open, Refusal> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(refusal)?;
    let meta = file.metadata().map_err(refusal)?;
    if !meta.is_file() {
        return Err(Some("it is not a regular file"));
    }
    if meta.uid() != getuid().as_raw() {
        return Err(Some("it is of another user"));
    }
    // empty between its creation and its sizing
    if meta.len() == 0 {
        return Err(None);
    }
    let rows = usize::try_from(meta.len())
        .ok()
        .and_then(|length| length.checked_sub(Header::SIZE))
        .filter(|bytes| bytes % R::SIZE == 0 && (1..=R::MAX).contains(&(bytes / R::SIZE)))
        .ok_or(Some("its size is not one that the writer makes"))?
        / R::SIZE;
    Ok(Open {
        identity: identity(&meta),
        file,
        rows,
        lock: None,
    })
}

impl<R: Row> Copy<R> {
    /// None when the file is shorter than it was. The memory of the copy `before` is used again.
    fn read(before: Option<Self>, open: &Open, buffer: &mut Vec<u8>) -> Option<Self> {
        let mut header = [0; Header::SIZE];
        open.file.read_exact_at(&mut header, 0).ok()?;
        let header = Header::read(Bytes(&header));
        let live = (header.live as usize).min(open.rows);

        let mut rows = before.map(|copy| copy.rows).unwrap_or_default();
        rows.clear();
        rows.reserve(live);
        buffer.resize(ROWS_AT_ONCE * R::SIZE, 0);
        while rows.len() < live {
            let count = (live - rows.len()).min(ROWS_AT_ONCE);
            let part = buffer.get_mut(..count * R::SIZE)?;
            let at = Header::SIZE + rows.len() * R::SIZE;
            open.file.read_exact_at(part, at as u64).ok()?;
            rows.extend(part.chunks_exact(R::SIZE).map(R::read));
        }
        Some(Self { header, rows })
    }
}

fn monotonic() -> u64 {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(0, |now| Duration::from(now).as_micros() as u64)
}

#[cfg(test)]
mod tests;
