// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between the systems about files and who may change them. Each module has the same items:
//!
//! - `VARNISH_DIRECTORY`: where Varnish keeps its instances.
//! - `DISKS_AND_CONTROLLERS`: names below `/dev/` that only disks and their controllers have, as patterns of
//!   [`crate::device`].
//! - `DEVICE_REGISTRY`: how paths start that lead to a device in a registry of the kernel, not in the filesystem.
//! - `OWN_SMARTCTL_TYPES`: types of `smartctl --device` that only this system has.
//! - `ONLY_TRUSTED_PROGRAMS`: whether a program in the fixed directories must pass [`crate::trusted`]. Without it, it is
//!   enough that these directories belong to root, as they do on a system that nobody broke.
//! - `LOOK_AT`: how a directory is opened to ask about it, with as few rights as possible.
//! - `is_untrusted_filesystem`: whether the owners and modes that an open file shows may be made up, as by a program of a
//!   user that answers for the filesystem.
//! - `may_have_hidden_rights`: whether a file or directory can be open to changes by others although its mode and
//!   `access()` deny writing.

#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "freebsd")]
pub use freebsd::*;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(target_os = "macos")]
pub use macos::*;
