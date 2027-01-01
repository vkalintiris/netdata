// SPDX-License-Identifier: GPL-3.0-or-later
//! The priorities of the scheduling policies, and the nice level of the process. Policies are the `SCHED_*` of `libc`.

use std::ffi::c_int;
use std::io;

pub(crate) fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// The lowest and highest priority of a policy.
pub fn priorities(policy: c_int) -> (c_int, c_int) {
    // SAFETY: always safe to call.
    unsafe {
        (
            libc::sched_get_priority_min(policy),
            libc::sched_get_priority_max(policy),
        )
    }
}

pub fn nice_level() -> c_int {
    // SAFETY: always safe to call.
    unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
}

pub fn set_nice_level(level: c_int) -> io::Result<()> {
    // SAFETY: always safe to call.
    check(unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, level) }).map(drop)
}
