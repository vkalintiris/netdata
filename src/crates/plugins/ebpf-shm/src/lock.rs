// SPDX-License-Identifier: GPL-3.0-or-later
//! The semaphore that keeps the writer and the readers apart.

use std::{
    ffi::CString,
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

use nd_sys::unix::NamedSemaphore;
use nix::{libc, unistd::getuid};

/// How long the writer may hold it. It does so only while it copies.
const PATIENCE: Duration = Duration::from_millis(200);
/// After this many waits in vain it is taken only if it is free, so that a writer that died with it costs nothing.
const FAILURES_MAX: u32 = 3;

/// A test can have one of its own.
pub trait Lock: Send {
    fn try_lock(&self) -> io::Result<bool>;
    /// Only after [`Self::try_lock`] said true.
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

/// Why something of the writer is not used; None when it is not there.
pub type Refusal = Option<&'static str>;

pub(crate) fn refusal(error: io::Error) -> Refusal {
    (error.kind() != io::ErrorKind::NotFound).then_some("it cannot be opened")
}

/// Opening it maps its file, so that must be one that nobody else can cut.
pub(crate) fn open(dir: &Path, name: &str) -> Result<Box<dyn Lock>, Refusal> {
    let file = fs::symlink_metadata(dir.join(format!("sem.{name}"))).map_err(refusal)?;
    let is_ours = file.uid() == 0 || file.uid() == getuid().as_raw();
    let is_whole = file.len() >= size_of::<libc::sem_t>() as u64;
    if !file.is_file() || !is_ours || !is_whole || file.mode() & 0o002 != 0 {
        return Err(Some(
            "its semaphore is not a file of this user or of root that only they write",
        ));
    }
    let name = CString::new(format!("/{name}")).map_err(|_| None)?;
    let semaphore = NamedSemaphore::open(&name).map_err(refusal)?;
    Ok(Box::new(semaphore))
}

/// Waits that were in vain since the lock was last taken.
#[derive(Default)]
pub(crate) struct Waiting {
    failures: u32,
}

impl Waiting {
    pub fn take(&mut self, lock: &dyn Lock) -> bool {
        let patience = if self.failures < FAILURES_MAX {
            PATIENCE
        } else {
            Duration::ZERO
        };
        let start = Instant::now();
        let is_taken = loop {
            match lock.try_lock() {
                Ok(true) => break true,
                Ok(false) if start.elapsed() < patience => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                _ => break false,
            }
        };
        if is_taken {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
            if self.failures == FAILURES_MAX {
                tracing::warn!(
                    "the semaphore of ebpf-go.plugin stays taken; it is no longer waited for"
                );
            }
        }
        is_taken
    }

    /// It is time to open the semaphore again: a writer that started again may have made a new one.
    pub fn is_in_vain(&self) -> bool {
        self.failures >= FAILURES_MAX
    }
}
