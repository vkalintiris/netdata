// SPDX-License-Identifier: GPL-3.0-or-later
//! The one place that changes the identity of the process.
//!
//! The kernel starts the installed program with the caller as real user and root as effective and saved user. The
//! effective user decides what the process may do; the saved one allows a return to it.

use exec_helpers::sys;
use nix::errno::Errno;
use nix::unistd::{Gid, Uid, getegid, getgid, getuid, setegid, seteuid};

/// The privileges of root, laid down until all that comes from the caller was checked.
#[must_use]
pub struct Suspended(());

impl Suspended {
    /// Makes the caller the effective user. Does nothing in a copy that is not setuid.
    pub fn lay_down() -> nix::Result<Self> {
        // First the group, which only root may change. It is the caller's already, unless somebody made the file
        // setgid too.
        let group = getgid();
        if getegid() != group {
            setegid(group)?;
        }
        seteuid(getuid())?;
        Ok(Self(()))
    }

    /// Makes root the real, effective and saved user and group, and drops the other groups of the caller.
    pub fn become_root(self) -> nix::Result<()> {
        let caller_is_root = getuid().is_root();
        let (user, group) = (Uid::from_raw(0), Gid::from_raw(0));

        seteuid(user)?;
        match sys::drop_other_groups(group) {
            // Some user namespaces forbid it to everybody. A caller that is root there gains nothing by its groups.
            Err(Errno::EPERM) if caller_is_root => {}
            result => {
                result?;
                // FreeBSD may count the effective group, which is set next, among them, and macOS does.
                let effective = getegid();
                if sys::getgroups()?.iter().any(|left| *left != effective) {
                    return Err(Errno::EPERM);
                }
            }
        }
        // The user last: without it the process may not change its groups.
        sys::set_group(group)?;
        sys::set_user(user)?;
        if sys::has_only(user, group)? {
            Ok(())
        } else {
            Err(Errno::EPERM)
        }
    }
}
