// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries: from the samples of many metrics to one table over time, grouped as asked.
//!
//! Request parsing and the selection of metrics happen before, and writing answers after. [`execute`] takes a
//! [`Request`] and the selected [`MetricInput`]s and returns a [`Table`]; [`Evaluator`] gives the single value
//! that alerts ask for.
//!
//! The caller lists the [`MetricInput`]s in the order that the columns of an ungrouped table and the statistics are
//! to have, and gives each a [`Role`]: [`Role::Named`] or [`Role::Selected`] for what the request selects; for the
//! rest [`Role::Hidden`] if [`Request::needs_all_dimensions`], else [`Role::Excluded`]. An excluded one is listed
//! without a look at its samples, so give only those that have some in the window.
//!
//! The rows of single metrics that the threads of one query hold stay within 2^22 samples, however many metrics
//! there are; [`Control::max_cells`] bounds the table. An [`Evaluator`] keeps its buffers from one lookup to the
//! next: keep one for each thread that asks.
//!
//! The behaviour is that of the C daemon (`src/web/api/queries`): the window is aligned the same way, tiers are
//! chosen the same way, and points are interpolated, prorated and grouped the same way.

#![forbid(unsafe_code)]

mod engine;
mod execute;
mod flags;
mod group;
mod labels;
mod limit;
mod lookup;
mod plan;
mod request;
mod stats;
mod summary;
mod table;
#[cfg(test)]
mod testing;
pub mod threads;
mod window;

pub use engine::{execute, execute_observed};
pub use flags::{Aggregation, DimFlags, GroupBy, Options, ValueFlags};
pub use lookup::{Answer, Dimension, Evaluator, Lookup};
pub use nd_storage::Priority;
pub use nd_timegroup::{Method, Smoothing, TimeGrouping};
pub use plan::{Plan, PlanEntry};
pub use request::{
    Alert, AlertStatus, Context, Control, Instance, MAX_LABEL_KEYS, MetricInput, Node, Pass,
    QueryError, Request, Role, Tier,
};
pub use stats::Stats;
pub use summary::{
    AlertCounts, ContextSummary, Counts, DimensionSummary, InstanceSummary, LabelSummary,
    LabelValueSummary, NodeSummary, Summary,
};
pub use table::{
    Cardinality, Column, DbStats, MetricReport, Reduced, Table, TierStats, Trimming, reduce,
};
pub use window::{MAX_POINTS, Timeframe, Window};
