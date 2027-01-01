// SPDX-License-Identifier: GPL-3.0-or-later
//! StatsD: receiving, parsing and aggregating metrics that applications send.
//!
//! [`Statsd`] holds the metrics. [`Statsd::process`] takes what arrived, and [`Statsd::flush`], called once every
//! [`Options::update_every`] seconds, returns the charts and their values as plain data. [`Server`] feeds a shared
//! `Statsd` from the network.
//!
//! # Use
//!
//! 1. Read the applications with [`Apps::load`] and make the [`Statsd`]. [`Options::update_every`] must not be less
//!    than that of the daemon. The crate does not know it, so the caller makes sure.
//! 2. Open the sockets with [`Server::bind`], and run [`Server::run`] on a Tokio runtime.
//! 3. In each interval call [`Statsd::flush`], release the lock, and give the result to [`HostCharts::apply`]. So the
//!    server does not wait for the collection. A caller that collects the result itself stores the values first, and
//!    then marks what [`Flush::obsolete`] names. A value that is `None` leaves a gap.
//!
//! The number of metric names, of members of a set, and of samples of a timer or histogram in one interval has no
//! limit. Do not expose the server to senders that you do not trust.
//!
//! To read the code, begin with `aggregator.rs` ([`Statsd::process`] and [`Statsd::flush`]).

#![forbid(unsafe_code)]

mod aggregator;
mod apps;
mod chart;
mod internal;
mod metric;
mod model;
mod options;
pub mod parse;
mod server;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use aggregator::Statsd;
pub use apps::Apps;
pub use chart::{ChartDef, ChartUpdate, DimensionDef, Flush};
pub use model::HostCharts;
pub use options::{Gaps, Options};
pub use server::{Server, ServerError};
