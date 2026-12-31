// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;

use nix::sys::statfs::{FUSE_SUPER_MAGIC, Statfs};

/// Where the packages of the distributions have Varnish keep its instances.
pub const VARNISH_DIRECTORY: Option<&str> = Some("/var/lib/varnish");

pub const DISKS_AND_CONTROLLERS: &[&str] = &[
    "sd@",
    "hd@",
    "sg#",
    "nvme#",
    "nvme#n#",
    // MegaRAID: a number for smartctl, no file.
    "bus/#",
    // 3ware.
    "twa#",
    "twe#",
    "twl#",
    "cciss/c#d#",
    "bsg/sssraid#",
    "bsg/#:#:#:#",
];

pub const OWN_SMARTCTL_TYPES: &[&str] = &[];

pub fn is_fuse(filesystem: &Statfs) -> bool {
    filesystem.filesystem_type() == FUSE_SUPER_MAGIC
}

/// Never: POSIX access control lists are part of the answer of `access()`, and only the owner can change them.
pub fn may_have_hidden_rights(_directory: &Path) -> bool {
    false
}
