// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue of all metrics that have data: contexts, instances and metrics of each host, live or archived.
//!
//! An instance is a chart and a metric is one of its dimensions; a context groups the instances of the same kind, such as
//! `disk.io`. Unlike the charts of the model, all of them stay for as long as the engines have samples. Queries, alerts,
//! Cloud and the APIs find everything here.
//!
//! - The model tells what comes, changes and goes: see [`model`] for its hooks. The samples of a chart cost one load.
//! - [`Catalogue::tick`] adds up what changed once per second, and gives [`Backend`] what to store and to send.
//! - [`Catalogue::work`] does what takes long: looking at stored hosts after the start, and at retention after an engine
//!   dropped old samples, before a snapshot for Cloud, and now and then for hosts that are only in memory.
//! - Readers get immutable snapshots, so they hold up nobody. [`Host::open`] keeps the instances of a host in memory.
//! - Instances of hosts without charts are loaded from the database when somebody needs them, and dropped again.
//!
//! The caller gives the time of day, and all reading and writing of stored data goes through [`Backend`].
//!
//! Lock order: the gate of a host, the pass of a context, the placing of charts, the state of a context, the place of an
//! instance, then the lists. The hooks for removals and samples run under the collection lock of a chart, so they take only
//! the place of their own instance, its list of metrics and the list of marked contexts.
//!
//! # Use
//!
//! 1. Make the [`Catalogue`] and add each host with [`Catalogue::add_host`], which returns at once. Call
//!    [`model::attach_host`] before the host gets its first chart: the hooks find the catalogue through the host.
//! 2. Forward the hooks of the model to the functions of [`model`], and [`Host::disconnected`] after the last sample of
//!    a child. Call [`Catalogue::rotated`] after an engine dropped old samples.
//! 3. Call [`Catalogue::tick`] once per second from one thread, and once more when collection has ended.
//! 4. Call [`Catalogue::work`] on background threads until it returns false, also while Cloud is connected: a snapshot
//!    for Cloud waits for it. For Cloud also call [`Host::checkpoint`] and [`Host::stop_streaming`].
//! 5. When the model removes a host, call [`Catalogue::remove_host`]. When the host is replaced, add it again.
//!
//! A [`Backend`] must not call the catalogue back. Its methods that store, delete and send only queue the work.
//! [`Backend::delete_metric`] can come shortly before a dimension takes the identity again, so keep the row of a metric
//! that is open for collection. [`Backend::host_surveyed`] is called for stored hosts only.
//!
//! [`Catalogue::select`], [`Host::open`] and the labels of an instance can read the database in the calling thread.
//! Call them only where waiting is allowed.
//!
//! To read the code, begin with `catalogue.rs`, then `model.rs` and `context.rs`.

#![forbid(unsafe_code)]

mod backend;
mod catalogue;
mod context;
mod host;
mod identities;
mod instance;
mod list;
mod load;
mod merge;
mod metric;
pub mod model;
mod publish;
mod select;
mod span;

pub use backend::{
    Backend, ChartDescription, ChartRow, ContextRecord, DimensionDescription, DimensionRow,
    LiveChart, LiveDimension, Stored, Unreadable,
};
pub use catalogue::{CardinalityLimit, Catalogue, Settings};
pub use context::{Context, ContextSummary, Counts};
pub use host::{Host, HostCounts, Identity, OpenHost, Versions};
pub use instance::{Instance, InstanceInfo};
pub use merge::merge_texts;
pub use metric::Metric;
pub use publish::Cloud;
pub use select::{
    Chosen, InstanceTest, LabelFilter, Selected, SelectedContext, SelectedInstance, SelectedMetric,
    SelectedNode, Selection,
};
pub use span::{Span, Window};
