// SPDX-License-Identifier: GPL-3.0-or-later
//! What Linux, FreeBSD and macOS do alike, and Windows in another way. What differs between all systems is in [`crate::system`].

use std::{
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

use nix::{
    errno::Errno,
    time::{ClockId, clock_gettime},
};
use user_names::{KeptNames, Names};

pub use crate::caller::Directory;

/// Microseconds of a clock that nobody sets.
pub fn now() -> u64 {
    clock_gettime(ClockId::CLOCK_MONOTONIC).map_or(0, |time| {
        time.tv_sec() as u64 * 1_000_000 + time.tv_nsec() as u64 / 1000
    })
}

/// Whether the error of a question about a process says that it is gone.
pub fn is_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(Errno::ESRCH as i32)
}

/// The path in an argument of a process.
pub fn path_of(argument: &[u8]) -> PathBuf {
    OsStr::from_bytes(argument).into()
}

/// The names of the groups of users. None where users are in no groups that processes have.
pub fn group_names(host_prefix: &Path) -> Option<KeptNames> {
    Some(Names::of_groups(host_prefix).into())
}
