// SPDX-License-Identifier: GPL-3.0-or-later
//! Users and groups have numbers from the system.

use std::{io, path::Path};

use nix::{
    errno::Errno,
    unistd::{Gid, Group, Uid, User},
};

use crate::{Names, host::HostFile};

impl Names {
    pub fn of_groups(host_prefix: &Path) -> Self {
        Self::new(HostFile::new(host_prefix, "etc/group"), group)
    }
}

pub fn user(id: u32) -> io::Result<Option<String>> {
    let user = known(User::from_uid(Uid::from_raw(id)))?;
    Ok(user.map(|user| user.name))
}

fn group(id: u32) -> io::Result<Option<String>> {
    let group = known(Group::from_gid(Gid::from_raw(id)))?;
    Ok(group.map(|group| group.name))
}

/// Some systems say by one of these errors that there is no such number.
fn known<T>(found: nix::Result<Option<T>>) -> io::Result<Option<T>> {
    match found {
        Err(Errno::ENOENT | Errno::ESRCH | Errno::EBADF | Errno::EPERM) => Ok(None),
        found => Ok(found?),
    }
}

/// What is shown of one without a name.
pub fn nameless(id: u32) -> String {
    id.to_string()
}
