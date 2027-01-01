// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming of metrics between children and parents, with replication.
//!
//! [`send`] is the side of the child: it sends the hosts of this daemon to a parent, those it collects and those it
//! received itself. [`receive`] is the side of the parent: it takes the hosts of children. [`link`] has what both
//! directions of one host share, and [`Environment`] is what this crate needs from the daemon.
//!
//! # To send
//!
//! 1. Make one [`send::Sender`]. A host that is collected here starts to connect with its first sample.
//! 2. Call the methods of the sender from the hooks of the model that have the same names. Also call
//!    [`send::Sender::functions_changed`], [`send::Sender::claim_changed`] and [`send::Sender::path_changed`] when
//!    these things change.
//! 3. Call [`send::Sender::stop`] before a host is archived or removed. Its task does not end by itself while all
//!    parents refuse it.
//! 4. At the end of the daemon call [`send::Sender::close`] before the collectors end. Call [`send::Sender::shutdown`]
//!    later, before the storage closes.
//!
//! # To receive
//!
//! 1. Make one [`receive::Receivers`] with the sender, a [`receive::Daemon`] and the [`Environment`].
//! 2. Give it the requests of children from [`nd_http::Handler::stream`], with [`receive::Receivers::accept`].
//! 3. Pass [`Environment::tell_child`] to [`receive::Receivers::tell_child`]. Also call it when Cloud gives a host its
//!    node id, and when the retention of a host changes.
//! 4. In [`receive::Daemon::disconnected`] retire the functions of the child.
//! 5. Call [`receive::Receivers::disconnect`] for [`nd_model::Hooks::disconnect_child`], and before the host of a
//!    connected child is archived.
//! 6. At the end of the daemon call [`receive::Receivers::shutdown`].
//!
//! The receivers start and stop the sending of the hosts that they receive. Do not do that for them.
//!
//! A collector never waits for the network. When the buffer of a host is full, its connection ends, and replication
//! brings what was lost.
//!
//! To read the code, begin with [`send`] and [`receive`]: each shows the life of a connection.

#![cfg_attr(not(windows), forbid(unsafe_code))]
// the calls of Windows, in the module `windows` alone
#![deny(unsafe_code)]

mod environment;
pub mod link;
pub mod receive;
pub mod send;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
use windows as system;

pub use environment::{Agent, Environment, Features, HostCalls, News};
pub use link::Link;
