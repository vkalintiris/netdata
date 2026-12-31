// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between the systems about files and who may change them. Each module has the same five items:
//!
//! - `VARNISH_DIRECTORY`: where Varnish keeps its instances.
//! - `DISKS_AND_CONTROLLERS`: names below `/dev/` that only disks and their controllers have, as patterns of
//!   [`crate::device`].
//! - `OWN_SMARTCTL_TYPES`: types of `smartctl --device` that only this system has.
//! - `is_fuse`: whether a program of a user answers for the filesystem. It can show any owner and mode, so neither is
//!   believed there.
//! - `may_have_hidden_rights`: whether a file or directory can be open to changes by others although its mode and
//!   `access()` deny writing.

#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "freebsd")]
pub use freebsd::*;
#[cfg(target_os = "linux")]
pub use linux::*;
