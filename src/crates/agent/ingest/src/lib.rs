// SPDX-License-Identifier: GPL-3.0-or-later
//! Applies what plugins and children send to the data model.
//!
//! A [`Session`] is the state of one connection: the current host and chart, and what waits for the line that ends a
//! group. It takes one line at a time. No lock of a chart stays taken between two lines, so a peer that stops in the middle
//! of a group blocks nobody.
//!
//! What is not of the data model goes to an [`Outward`].
//!
//! For plugins give `nd-process` a [`PluginHandler`]: it does all that follows. Who drives a session does this:
//!
//! 1. [`Session::child`] after the host is attached in `nd-model`, or [`Session::plugin`] after the local host is defined.
//!    Plugins that run at the same time get one record of [`Definers`] with [`Session::share_definers`].
//! 2. [`Session::feed`] for each line, with its newline, and send the peer what was appended to `reply`. A `HOST` line of a
//!    plugin can wait some seconds for a child to let the host go, so do not feed it on a worker of an async runtime.
//! 3. After an error, or at the end of the connection, [`Session::close`] and nothing else. A child's host is detached after
//!    that.

#![forbid(unsafe_code)]

mod cache;
mod collect;
mod define;
mod definers;
mod handler;
mod hosts;
mod outward;
mod refusals;
mod replicate;
mod revive;
mod session;

pub use definers::Definers;
pub use handler::{Connect, PluginHandler, StdinLink};
pub use outward::Outward;
pub use refusals::Refused;
pub use session::{Child, Clock, Outcome, Replication, Session, Stop};
