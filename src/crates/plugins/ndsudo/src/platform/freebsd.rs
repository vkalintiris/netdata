// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::fd::OwnedFd;
use std::path::Path;

use exec_helpers::sys::has_nfs4_acl;
use nix::fcntl::OFlag;
use nix::sys::statfs::fstatfs;

/// Not known for this system. A path there follows the rule for all paths, and a name works as ever.
pub const VARNISH_DIRECTORY: Option<&str> = None;

/// All of them are character devices here, so no disk is known by its type.
pub const DISKS_AND_CONTROLLERS: &[&str] = &[
    "ad#", "ada#", "da#", "pass#", "nvme#", "nvme#ns#", "nda#", "nvd#",
    // 3ware, Areca, Smart Array, MegaRAID, HighPoint.
    "twa#", "twe#", "tws#", "arcmsr#", "ciss#", "mfi#", "mfid#", "mrsas#", "hptrr", "hptnr",
    "hptmv", "hptmv6",
];

/// SATA disks: `smartctl --scan` says so, and the collector sends it back.
pub const OWN_SMARTCTL_TYPES: &[&str] = &["atacam"];

pub const DEVICE_REGISTRY: Option<&str> = None;

pub const ONLY_TRUSTED_PROGRAMS: bool = false;

pub const LOOK_AT: OFlag = OFlag::O_PATH;

pub fn is_untrusted_filesystem(file: &OwnedFd) -> nix::Result<bool> {
    fstatfs(file).map(|filesystem| filesystem.filesystem_type_name().contains("fuse"))
}

/// An NFSv4 access control list (ZFS, UFS on demand) can let a user change the list itself, and so gain the right to
/// write that `access()` denies now. A list that only repeats the mode gives no such right.
///
/// Asked by name: the caller of this function has checked before that nobody else can change the directories above.
pub fn may_have_hidden_rights(path: &Path) -> bool {
    has_nfs4_acl(path).unwrap_or(true)
}
