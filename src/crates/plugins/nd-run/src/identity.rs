// SPDX-License-Identifier: GPL-3.0-or-later
//! The one place that changes the identity of the process.

use std::ffi::CString;

use exec_helpers::sys;
use nix::errno::Errno;
use nix::unistd::{Gid, Uid, User, getegid, geteuid};

/// The account of Netdata, set by the build.
pub const NETDATA_USER: &str = match option_env!("NETDATA_BUILD_USER") {
    Some(name) => name,
    None => "netdata",
};
/// Who runs the command on a system without that account.
pub const FALLBACK_USER: &str = "nobody";

pub fn unprivileged_account() -> Result<User, String> {
    [NETDATA_USER, FALLBACK_USER]
        .into_iter()
        .find_map(|name| User::from_name(name).ok().flatten())
        .ok_or_else(|| format!("found neither the user '{NETDATA_USER}' nor '{FALLBACK_USER}'"))
}

/// Makes `account` the real, effective and saved user, so that there is no way back, and gives up all capabilities.
///
/// A caller that is not root usually may not change its user. It keeps the one it has, also as real and saved one. A
/// caller that may change its user but not its groups is refused.
pub fn drop_privileges(account: &User) -> Result<(), String> {
    let (current_user, current_group) = (geteuid(), getegid());

    let (user, group) = if current_user == account.uid {
        // The service manager may have given Netdata more groups than the account has. They stay.
        (current_user, current_group)
    } else {
        match switch_groups(account) {
            Ok(()) => (account.uid, account.gid),
            Err(Errno::EPERM) if !current_user.is_root() => {
                // The only way to know is to do it. If it works, nothing is run any more.
                if sys::set_user(account.uid).is_ok() {
                    return Err("the caller may change its user, but not its groups".into());
                }
                (current_user, current_group)
            }
            Err(error) => return Err(format!("cannot change the groups: {}", error.desc())),
        }
    };
    // The user last: without the old one the process may not change its groups.
    sys::set_group(group).map_err(|error| format!("cannot set the group: {}", error.desc()))?;
    let user = match sys::set_user(user) {
        // It could change its groups, but not its user.
        Err(Errno::EPERM) if !current_user.is_root() => {
            sys::set_user(current_user).map(|()| current_user)
        }
        result => result.map(|()| user),
    }
    .map_err(|error| format!("cannot set the user: {}", error.desc()))?;

    verify(user, group)?;
    #[cfg(target_os = "linux")]
    sys::drop_capabilities()
        .map_err(|error| format!("cannot give up the capabilities: {error}"))?;
    Ok(())
}

/// Replaces the additional groups of the process by those of the account.
fn switch_groups(account: &User) -> nix::Result<()> {
    let name = CString::new(account.name.as_str()).map_err(|_| Errno::EINVAL)?;
    match sys::initgroups(&name, account.gid) {
        // An account can be in more groups than the system allows. It is better to have none than those of root.
        Err(_) if geteuid().is_root() => sys::drop_other_groups(account.gid),
        result => result,
    }
}

fn verify(user: Uid, group: Gid) -> Result<(), String> {
    match sys::has_only(user, group) {
        Ok(true) => Ok(()),
        Ok(false) => Err("another identity is left after giving up privileges".into()),
        Err(error) => Err(error.to_string()),
    }
}
