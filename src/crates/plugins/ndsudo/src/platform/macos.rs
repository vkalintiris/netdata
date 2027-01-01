// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::fd::OwnedFd;
use std::path::Path;

use exec_helpers::sys;
use nix::fcntl::OFlag;
use nix::libc;

/// There is no usual place. A path follows the rule for all paths, and a name works as ever.
pub const VARNISH_DIRECTORY: Option<&str> = None;

/// The second is the same disk without the cache of the kernel.
pub const DISKS_AND_CONTROLLERS: &[&str] = &["disk#", "rdisk#"];

/// `smartctl --scan` prints disks of NVMe by their place in the registry of IOKit.
pub const DEVICE_REGISTRY: Option<&str> = Some("IOService:/");

pub const OWN_SMARTCTL_TYPES: &[&str] = &[];

/// Homebrew's directories belong to the user that installed it, and any program of that user can change them.
pub const ONLY_TRUSTED_PROGRAMS: bool = true;

/// `O_SEARCH`: it takes the right to search the directory, where the `O_PATH` of others takes none.
pub const LOOK_AT: OFlag = OFlag::from_bits_retain(libc::O_SEARCH);

pub fn is_untrusted_filesystem(file: &OwnedFd) -> nix::Result<bool> {
    sys::is_filesystem_of_root(file).map(|is_of_root| !is_of_root)
}

/// An access control list can give rights to change a directory that `access()` does not know: to delete it, or to
/// change the list. As in C, any list counts.
///
/// Asked by name, for the same reason as on FreeBSD: nobody else can change the directories above.
pub fn may_have_hidden_rights(path: &Path) -> bool {
    sys::has_extended_acl(path).unwrap_or(true)
}
