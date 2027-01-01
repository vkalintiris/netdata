// SPDX-License-Identifier: GPL-3.0-or-later
//! The part of the crate for Unix; `windows.rs` has the same names.

use nix::sys::resource::{UsageWho, getrusage};
use nix::sys::time::TimeVal;

/// The processor time of the process, of its own code and of the kernel for it, in microseconds.
pub(crate) fn process_time() -> Option<(u64, u64)> {
    let usage = getrusage(UsageWho::RUSAGE_SELF).ok()?;
    let microseconds = |time: TimeVal| {
        let seconds = u64::try_from(time.tv_sec()).unwrap_or(0);
        seconds * 1_000_000 + u64::try_from(time.tv_usec()).unwrap_or(0)
    };
    Some((
        microseconds(usage.user_time()),
        microseconds(usage.system_time()),
    ))
}

/// How many files the process may open.
pub(crate) fn files_limit() -> Option<u64> {
    nd_sys::open_files_limits().ok().map(|(soft, _)| soft)
}
