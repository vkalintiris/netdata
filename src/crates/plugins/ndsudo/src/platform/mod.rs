// SPDX-License-Identifier: GPL-3.0-or-later
//! What differs between the systems about who may change a file. Each module has the same two functions:
//!
//! - `is_fuse`: whether a program of a user answers for the filesystem. It can show any owner and mode, so neither is
//!   believed there.
//! - `may_have_hidden_rights`: whether a directory can be open to changes by a user although `access()` denies writing.

#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "freebsd")]
pub use freebsd::*;
#[cfg(target_os = "linux")]
pub use linux::*;
