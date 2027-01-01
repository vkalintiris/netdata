// SPDX-License-Identifier: GPL-3.0-or-later
//! Scheduling policies: a thread can have one, the process cannot. Only the nice level is left.

use std::ffi::c_int;
use std::io;

/// Whether a process can have a scheduling policy.
pub const HAS_POLICIES: bool = false;

/// The policy of the process and its priority: there is none to be told.
pub fn scheduler() -> io::Result<(c_int, c_int)> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn set_scheduler(_policy: c_int, _priority: c_int) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
