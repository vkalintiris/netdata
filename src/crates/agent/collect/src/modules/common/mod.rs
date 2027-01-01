// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors that several systems have, and what the modules of several systems use.

pub(in crate::modules) mod idlejitter;
#[cfg(any(target_os = "freebsd", target_os = "macos"))]
pub(in crate::modules) mod mounts;
// Linux asks more of it than the others
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(in crate::modules) mod probe;
#[cfg(any(target_os = "freebsd", target_os = "macos"))]
pub(in crate::modules) mod protocols;
#[cfg(any(target_os = "freebsd", target_os = "macos"))]
mod sampled;
#[cfg(unix)]
pub(in crate::modules) mod timex;
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub(in crate::modules) mod zfs;

#[cfg(any(target_os = "freebsd", target_os = "macos"))]
pub(in crate::modules) use sampled::sampled;
