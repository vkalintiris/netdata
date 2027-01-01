// SPDX-License-Identifier: GPL-3.0-or-later
//! Exporting: metrics to other databases, pushed or scraped.
//!
//! - [`Config`] is what [`Config::load`] reads of `exporting.conf`.
//! - The data model is read through [`Source`], [`Host`], [`Chart`] and [`Dimension`]; [`ModelSource`] is the one over it.
//! - [`run`] pushes to every configured instance until its future is dropped.
//! - [`AllMetrics`] answers `/api/v1/allmetrics`.
//! - [`Report`] carries the statistics of the self-monitoring charts described by [`CHARTS`].
//!
//! The MongoDB connector needs the cargo feature `mongodb`; without it such an instance is logged and left out.

#![cfg_attr(not(windows), forbid(unsafe_code))]
// the calls of Windows, in the module `windows` alone
#![deny(unsafe_code)]

mod config;
mod cpu;
mod encode;
mod engine;
mod model;
#[cfg(feature = "mongodb")]
mod mongo;
mod pull;
mod remote_write;
mod sanitize;
mod send;
mod source;
mod stats;
mod value;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
use windows as system;

#[cfg(test)]
pub(crate) use config::DataSource;
#[cfg(test)]
pub(crate) use encode::format_batch;
#[cfg(test)]
pub(crate) use value::Window;
pub use value::queried;

#[cfg(test)]
pub(crate) use config::Section;
pub use config::{Config, Instance, PullConfig};
pub use cpu::CpuTime;
pub use engine::{Environment, run};
pub use model::{Alerts, ChartView, DimensionView, HostView, ModelSource};
pub use pull::{AllMetrics, ContentType, PullRequest, Response};
pub use send::tls_without_verification;
pub use source::{
    Alert, Chart, ChartInfo, Collected, Dimension, DimensionInfo, Host, HostInfo, Label, Latest,
    Source,
};
pub use stats::{CHARTS, ChartSpec, Report, Stats, chart_id};

#[cfg(test)]
mod tests;
