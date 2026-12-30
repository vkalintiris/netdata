// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming of metrics between children and parents, with replication.
//!
//! [`send`] is the side of the child: it sends the hosts of this daemon to a parent, those it collects and those it received
//! itself. [`receive`] is the side of the parent: it takes the hosts of children. [`link`] has what both directions of one host share, and [`Environment`] is what this crate needs from the daemon.

mod environment;
pub mod link;
pub mod receive;
pub mod send;
mod unwind;

pub use environment::{Agent, Environment, Features, HostCalls, News};
pub use link::Link;
