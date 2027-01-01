// SPDX-License-Identifier: GPL-3.0-or-later
//! What the framework does in the way of Unix. [`crate::Helper`] (`child.rs`) exists only here.

use std::{
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Mutex,
    time::Duration,
};

use nd_base::lock;
use nix::unistd::{SysconfVar, sysconf};

use crate::Stop;

/// A clock that never steps, and stands still while the machine sleeps, as the delays of threads do.
pub(crate) fn uptime() -> Duration {
    nd_sys::unix::uptime_awake()
}

/// Lets a thread that waits in `poll` see the stop: the first end can be read when the second one is closed. None when
/// the process had no file descriptors left.
pub(crate) struct Signal(Option<(UnixStream, Mutex<Option<UnixStream>>)>);

impl Default for Signal {
    fn default() -> Self {
        let pair = UnixStream::pair().ok();
        Self(pair.map(|(here, there)| (here, Mutex::new(Some(there)))))
    }
}

impl Signal {
    pub(crate) fn raise(&self) {
        if let Some((_, there)) = &self.0 {
            lock(there).take();
        }
    }
}

impl Stop {
    /// It becomes readable when the stop is set, for `poll`. None when the process had no file descriptors left.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.signal.0.as_ref().map(|(here, _)| here.as_fd())
    }
}

/// Bytes of a page of memory.
pub fn page_size() -> u64 {
    sysconf(SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .and_then(|size| u64::try_from(size).ok())
        .unwrap_or(4096)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_page() {
        assert!(super::page_size().is_power_of_two());
    }
}
