// SPDX-License-Identifier: GPL-3.0-or-later
//! The collectors: those that every system has, and a folder for each system.
//!
//! A folder of a system also has what its modules share, its Functions, and the options and variables they need. All
//! folders have these under the same names, listed below; nothing else of a folder may be used without naming the system.

mod common;
#[cfg(target_os = "freebsd")]
pub mod freebsd;
#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "freebsd")]
use freebsd as system;
#[cfg(target_os = "linux")]
use linux as system;

pub use system::{ALL, SWITCHES, Shared, register_functions, variables_of_children};
