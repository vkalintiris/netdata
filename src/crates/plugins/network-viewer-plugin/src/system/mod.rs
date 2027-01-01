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
//! may give the processes names of services. For the table of connections: `MEASURED`, how the columns with measured numbers
//! are shown, `QUEUED`, how those of the queues are, and `MORE_GROUPS`, by what else its rows can be put together. For
//! topologies: `TCP_MEASURED`, whether they have the measured numbers at all.

#[cfg(any(target_os = "freebsd", target_os = "macos"))]
mod bsd;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "freebsd", target_os = "macos"))]
pub use bsd::*;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;
