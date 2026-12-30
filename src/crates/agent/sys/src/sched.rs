// SPDX-License-Identifier: GPL-3.0-or-later
//! The scheduling policy, its priority and the nice level of the process. Policies are the `SCHED_*` of `libc`.

use std::ffi::c_int;
use std::io;

fn check(result: c_int) -> io::Result<c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn parameters(priority: c_int) -> libc::sched_param {
    // SAFETY: plain numbers, for which zero is valid. musl has more of them than glibc.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = priority;
    param
}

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

pub fn set_scheduler(policy: c_int, priority: c_int) -> io::Result<()> {
    let param = parameters(priority);
    // SAFETY: `param` is valid for the call to read.
    check(unsafe { libc::sched_setscheduler(0, policy, &param) }).map(drop)
}

pub fn nice_level() -> c_int {
    // SAFETY: always safe to call.
    unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
}

pub fn set_nice_level(level: c_int) -> io::Result<()> {
    // SAFETY: always safe to call.
    check(unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, level) }).map(drop)
}
