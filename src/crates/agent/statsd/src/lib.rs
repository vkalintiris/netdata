// SPDX-License-Identifier: GPL-3.0-or-later
//! StatsD: receiving, parsing and aggregating metrics that applications send.
//!
//! [`Statsd`] holds the metrics. [`Statsd::process`] takes what arrived, and [`Statsd::flush`], called once every
//! [`Options::update_every`] seconds, returns the charts and their values as plain data. [`Server`] feeds a shared
//! `Statsd` from the network.

mod aggregator;
mod apps;
mod chart;
mod internal;
mod metric;
mod model;
mod options;
pub mod parse;
mod server;

pub use aggregator::Statsd;
pub use apps::Apps;
pub use chart::{ChartDef, ChartUpdate, DimensionDef, Flush};
pub use model::HostCharts;
pub use options::{Gaps, Options};
pub use server::{Server, ServerError};
