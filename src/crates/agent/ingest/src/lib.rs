// SPDX-License-Identifier: GPL-3.0-or-later
//! Applies what plugins and children send to the data model.
//!
//! A [`Session`] is the state of one connection: the current host and chart, and what waits for the line that ends a
//! group. It takes one line at a time and never waits. No lock of a chart stays taken between two lines, so a peer that
//! stops in the middle of a group blocks nobody.
//!
//! What is not of the data model goes to an [`Outward`]. [`PluginHandler`] runs a plugin of `nd-process` over a
//! session.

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
