// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;

use exec_helpers::sys::has_nfs4_acl;
use nix::sys::statfs::Statfs;

pub fn is_fuse(filesystem: &Statfs) -> bool {
    filesystem.filesystem_type_name().contains("fuse")
}

/// An NFSv4 access control list (ZFS, UFS on demand) can let a user change the list itself, and so gain the right to
/// write that `access()` denies now. A list that only repeats the mode gives no such right.
///
/// Asked by name: the caller of this function has checked before that nobody else can change the directories above.
pub fn may_have_hidden_rights(directory: &Path) -> bool {
    has_nfs4_acl(directory).unwrap_or(true)
}
