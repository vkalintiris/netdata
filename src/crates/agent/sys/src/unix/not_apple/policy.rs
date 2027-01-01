// SPDX-License-Identifier: GPL-3.0-or-later
//! The scheduling policy of the process, one of the `SCHED_*` of `libc`, and its priority.

use std::ffi::c_int;
use std::io;

use crate::unix::sched::check;

fn parameters(priority: c_int) -> libc::sched_param {
    // SAFETY: plain numbers, for which zero is valid. musl has more of them than glibc.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = priority;
    param
}

/// Whether a process can have a scheduling policy.
pub const HAS_POLICIES: bool = true;

/// The policy of the process and its priority.
pub fn scheduler() -> io::Result<(c_int, c_int)> {
    let mut param = parameters(0);
    // SAFETY: `param` is valid for the call to write.
    let policy = unsafe {
        check(libc::sched_getparam(0, &mut param))?;
        check(libc::sched_getscheduler(0))?
    };
    Ok((policy, param.sched_priority))
}

pub fn set_scheduler(policy: c_int, priority: c_int) -> io::Result<()> {
    let param = parameters(priority);
    // SAFETY: `param` is valid for the call to read.
    check(unsafe { libc::sched_setscheduler(0, policy, &param) }).map(drop)
}
