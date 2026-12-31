// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors that every system has, and what the modules of several systems use.

pub(in crate::modules) mod idlejitter;
// Linux asks more of it than FreeBSD
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(in crate::modules) mod probe;
pub(in crate::modules) mod timex;
pub(in crate::modules) mod zfs;
