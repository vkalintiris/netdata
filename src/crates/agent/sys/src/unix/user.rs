// SPDX-License-Identifier: GPL-3.0-or-later
//! How root becomes another user.

use std::ffi::CStr;
use std::fmt;
use std::io;

/// Asks for the groups of a user, its own one `gid` included.
///
/// This can ask a directory service, which a process may not do after a `fork`: ask before, and hand the answer to
/// [`become_user`] in the child.
pub fn groups_of(name: &CStr, gid: u32) -> io::Result<Vec<u32>> {
    crate::system::groups_of(name, gid)
}

/// What could not be changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    /// The groups besides its own one.
    Groups,
    Group,
    User,
    /// The change was made, but the process could become root again.
    WayBack,
}

/// Why a process did not become a user. It may have become it in part: it must end, or stay root if it is root still.
#[derive(Debug)]
pub struct NotBecome {
    pub what: Identity,
    pub error: io::Error,
}

impl fmt::Display for NotBecome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.what {
            Identity::Groups => "cannot set its groups",
            Identity::Group => "cannot switch to its group",
            Identity::User => "cannot switch to it",
            Identity::WayBack => "the rights of root did not go away",
        };
        write!(f, "{what}: {}", self.error)
    }
}

impl std::error::Error for NotBecome {}

/// Takes the groups, the group and the user, in this order: root that fails is root still. Then it tries to become root
/// again, which must fail.
///
/// Root that stays root goes on without the groups when they cannot be set, as in a container without the right to do it, and
/// this error comes at the end.
///
/// A process that is not root can only become itself; its groups stay as they are. It makes system calls only, so a child may
/// use it after a `fork`.
pub fn become_user(uid: u32, gid: u32, groups: &[u32]) -> Result<(), NotBecome> {
    let not = |what| move |error| NotBecome { what, error };
    let was_root = nix::unistd::geteuid().is_root();
    let mut without_groups = Ok(());
    if was_root {
        without_groups = crate::system::set_groups(groups).map_err(not(Identity::Groups));
        if uid != 0 {
            without_groups?;
            without_groups = Ok(());
        }
    }
    crate::system::set_group(gid).map_err(not(Identity::Group))?;
    crate::system::set_user(uid).map_err(not(Identity::User))?;
    if was_root && uid != 0 && nix::unistd::setuid(nix::unistd::Uid::from_raw(0)).is_ok() {
        return Err(not(Identity::WayBack)(io::Error::other(
            "setuid(0) succeeded",
        )));
    }
    without_groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everybody_can_become_only_themselves() {
        nd_test::alone!(|| {
            // root would really change, so it becomes somebody else first
            if nix::unistd::getuid().is_root() {
                become_user(65534, 65534, &[]).unwrap();
            }
            let (uid, gid) = (nix::unistd::getuid(), nix::unistd::getgid());
            become_user(uid.as_raw(), gid.as_raw(), &[]).unwrap();
            let refused = become_user(0, gid.as_raw(), &[]).unwrap_err();
            assert_eq!(refused.what, Identity::User);
            assert_eq!(refused.error.kind(), io::ErrorKind::PermissionDenied);
        });
    }

    #[test]
    fn a_user_has_its_group() {
        // this user and this group are on every system
        assert!(groups_of(c"root", 0).unwrap().contains(&0));
        // whoever it is, the group that is given is one of its groups
        assert!(groups_of(c"no such user", 7).is_ok_and(|groups| groups.contains(&7)));
    }
}
