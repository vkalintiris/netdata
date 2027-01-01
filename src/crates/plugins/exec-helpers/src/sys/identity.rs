// SPDX-License-Identifier: GPL-3.0-or-later
//! Users and groups of the process, where the system has calls for real, effective and saved ones at once.

use nix::unistd::{Gid, Uid, getresgid, getresuid, setgroups, setresgid, setresuid};

pub use nix::unistd::{getgroups, initgroups};

/// Makes `user` the real, effective and saved user.
pub fn set_user(user: Uid) -> nix::Result<()> {
    setresuid(user, user, user)
}

/// Makes `group` the real, effective and saved group.
pub fn set_group(group: Gid) -> nix::Result<()> {
    setresgid(group, group, group)
}

/// Drops all groups but the real, effective and saved one, which the caller of this function sets to `_group` next.
pub fn drop_other_groups(_group: Gid) -> nix::Result<()> {
    setgroups(&[])
}

/// Whether the process has no other real, effective or saved user and group than these.
pub fn has_only(user: Uid, group: Gid) -> nix::Result<bool> {
    let (users, groups) = (getresuid()?, getresgid()?);
    Ok([users.real, users.effective, users.saved] == [user; 3]
        && [groups.real, groups.effective, groups.saved] == [group; 3])
}
