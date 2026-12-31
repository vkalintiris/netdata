// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;

use nix::sys::statfs::{FUSE_SUPER_MAGIC, Statfs};

pub fn is_fuse(filesystem: &Statfs) -> bool {
    filesystem.filesystem_type() == FUSE_SUPER_MAGIC
}

/// Never: POSIX access control lists are part of the answer of `access()`, and only the owner can change them.
pub fn may_have_hidden_rights(_directory: &Path) -> bool {
    false
}
