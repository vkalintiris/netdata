// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue of all metrics that have data: contexts, instances and metrics of each host, live or archived.
//!
//! An instance is a chart and a metric is one of its dimensions; a context groups the instances of the same kind, such as
//! `disk.io`. Unlike the charts of the model, all of them stay for as long as the engines have samples. Queries, alerts,
//! Cloud and the APIs find everything here.
//!
//! - The model tells what comes, changes and goes: see [`model`] for its hooks. A collected sample costs one load.
//! - [`Catalogue::tick`] adds up what changed once per second, and gives [`Backend`] what to store and to send.
//! - [`Catalogue::work`] does what takes long: looking at stored hosts after the start, and at retention after an engine
//!   dropped old samples, before a snapshot for Cloud, and now and then for hosts that are only in memory.
//! - Readers get immutable snapshots, so they hold up nobody. [`Host::open`] keeps the instances of a host in memory.
//! - Instances of hosts without charts are loaded from the database when somebody needs them, and dropped again.
//!
//! The crate has no clock and does no I/O of its own.
//!
//! Lock order: the gate of a host, the pass of a context, the placing of charts, the state of a context, the place of an
//! instance, then the lists. The hooks for removals and samples run under the collection lock of a chart, so they take only
//! the place of their own instance, its list of metrics and the list of marked contexts.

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
    InstanceTest, LabelFilter, Role, Selected, SelectedContext, SelectedInstance, SelectedMetric,
    SelectedNode, Selection,
};
pub use span::{Span, Window};
