// SPDX-License-Identifier: GPL-3.0-or-later
//! Descriptors.

use std::io;
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd};

use nix::fcntl::{FcntlArg, fcntl};

/// Closes the descriptors from `first` to `last`.
///
/// Fails on Linux older than 5.9.
///
/// # Safety
///
/// Nothing in this process may own one of them.
pub unsafe fn close_range(first: u32, last: u32) -> io::Result<()> {
    // SAFETY: the call takes three integers; the caller vouches for what it closes.
    match unsafe { crate::system::close_range(first, last, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Closes all descriptors from `first` on, also on kernels without `close_range`.
///
/// # Safety
///
/// Nothing in this process may own one of them.
pub unsafe fn close_from(first: u32) {
    // SAFETY: the caller vouches for all of them.
    if unsafe { close_range(first, u32::MAX) }.is_ok() {
        return;
    }
    let open: Vec<i32> = std::fs::read_dir(crate::system::DESCRIPTORS)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    let first = i32::try_from(first).unwrap_or(i32::MAX);
    for fd in open.into_iter().filter(|fd| *fd >= first) {
        // SAFETY: the caller vouches for them; the one that listed the directory is closed already, which is an error only.
        unsafe { libc::close(fd) };
    }
}

/// Marks one descriptor to be closed by `exec`. A number that is not open is an error.
pub fn set_close_on_exec(fd: i32) -> io::Result<()> {
    // SAFETY: it changes a flag of the descriptor and nothing else.
    match unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Marks the open descriptors from `first` to `last` to be closed by `exec`. Async-signal-safe.
///
/// Fails on Linux older than 5.11.
pub fn close_range_on_exec(first: u32, last: u32) -> io::Result<()> {
    // the same on Linux and FreeBSD
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
    // SAFETY: the call takes three integers and only changes a flag of descriptors; it closes nothing.
    match unsafe { crate::system::close_range(first, last, CLOSE_RANGE_CLOEXEC) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// A copy of `fd` with the lowest free number from `lowest` on, closed by `exec`.
pub fn duplicate_above(fd: BorrowedFd<'_>, lowest: i32) -> io::Result<OwnedFd> {
    let copy = fcntl(fd, FcntlArg::F_DUPFD_CLOEXEC(lowest))?;
    // SAFETY: fcntl() has just made this descriptor, nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}
