// SPDX-License-Identifier: GPL-3.0-or-later
//! The ids of the process. There are no calls for the real, effective and saved one together, but for root `setgid()` and
//! `setuid()` set all three.

use std::ffi::{CStr, c_int};
use std::io;

/// The most groups that a process can have, `NGROUPS_MAX`.
const GROUPS_MAX: usize = 16;
/// The most groups of a user that are asked for.
const ASKED_MAX: usize = 1 << 16;

fn check(result: c_int) -> io::Result<()> {
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// It asks the directory service.
pub(crate) fn groups_of(name: &CStr, gid: u32) -> io::Result<Vec<u32>> {
    let mut groups: Vec<c_int> = vec![0; 64];
    loop {
        let mut count = c_int::try_from(groups.len()).map_err(io::Error::other)?;
        // SAFETY: the name ends in zero, and there is room for `count` groups
        let result = unsafe {
            libc::getgrouplist(
                name.as_ptr(),
                gid.cast_signed(),
                groups.as_mut_ptr(),
                &raw mut count,
            )
        };
        if result != -1 {
            groups.truncate(usize::try_from(count).unwrap_or(0));
            return Ok(groups.into_iter().map(c_int::cast_unsigned).collect());
        }
        // it does not say how many there are
        if groups.len() >= ASKED_MAX {
            return Err(io::Error::other("the user is in too many groups"));
        }
        groups.resize(groups.len() * 4, 0);
    }
}

/// Only the first ones, its own one among them, if there are more than a process can have.
pub(crate) fn set_groups(groups: &[u32]) -> io::Result<()> {
    let groups = groups.get(..GROUPS_MAX).unwrap_or(groups);
    // SAFETY: there are as many groups as is said
    check(unsafe { libc::setgroups(groups.len() as c_int, groups.as_ptr()) })
}

pub(crate) fn set_group(gid: u32) -> io::Result<()> {
    // SAFETY: always safe to call
    check(unsafe { libc::setgid(gid) })
}

pub(crate) fn set_user(uid: u32) -> io::Result<()> {
    // SAFETY: always safe to call
    check(unsafe { libc::setuid(uid) })
}
