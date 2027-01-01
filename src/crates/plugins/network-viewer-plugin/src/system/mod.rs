// SPDX-License-Identifier: GPL-3.0-or-later
//! What only one system has. Each module has the same items:
//!
//! - `Own`: its part of [`crate::functions::Sources`]. `start` begins it, `cgroups` tells the cgroups of processes and
//!   `socket_rates` what eBPF counted; where the system has none of these, they are empty.
//! - `functions`: the Functions that it has besides those of all.
//! - `TESTED`: the names of those that `--test` takes, and `test`, which answers them.
//! - `MODULES`: its charts.
//!
//! And: `services_file`, `host_name`, `shown_uid` for the number of a user in a topology, and `Own::name_groups`, which
//! may give the processes names of services.

#[cfg(target_os = "freebsd")]
mod freebsd;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "freebsd")]
pub use freebsd::*;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;
