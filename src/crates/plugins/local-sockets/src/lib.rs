// SPDX-License-Identifier: GPL-3.0-or-later
//! The TCP and UDP sockets of this host with their processes, also those of containers.
//!
//! A caller fills a [`Query`] and gets a [`Snapshot`]:
//!
//! ```no_run
//! let snapshot = local_sockets::Query::listeners().run()?;
//! for socket in &snapshot.sockets {
//!     println!("{} {}", socket.entry.local, socket.command_line());
//! }
//! # Ok::<(), local_sockets::Error>(())
//! ```
//!
//! The way of the data:
//!
//! 1. `system` reads the tables of sockets from the kernel: an [`Entry`] for each socket. With [`Query::namespaces`], also
//!    those of the other network namespaces, which is where containers have theirs.
//! 2. `direction` finds out who called whom, a [`Direction`] for each entry. What the caller does not want is dropped.
//! 3. `system` looks for the processes that hold what is left. This is the dearest step, for it looks at every open file of
//!    every process; it ends early when all owners are found.
//!
//! What depends on the operating system is in one module for each system, with the same two functions, `entries` and `owners`.
//! FreeBSD and macOS tell sockets only by process, so there step 3 comes first and is cheap afterwards: `by_process`.
//!
//! Windows tells the process of each socket in its tables, and has no network namespaces.
//!
//! A socket without an owner is normal: the kernel has sockets of its own, and without privileges only the processes of the
//! same user can be read.

mod address;
#[cfg(any(target_os = "freebsd", target_os = "macos"))]
mod by_process;
mod command_line;
mod direction;
#[cfg(any(windows, test))]
#[path = "windows/mib.rs"]
mod mib;
mod query;
mod report;
mod socket;
#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod system;
#[cfg(target_os = "freebsd")]
#[path = "freebsd/mod.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod system;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod system;

pub use address::AddressSpace;
pub use direction::Direction;
pub use query::{Directions, Error, ProcessDetails, Query, Snapshot};
pub use report::Report;
pub use socket::{Entry, Identity, Process, Protocol, Queues, Socket, State, TcpInfo};
