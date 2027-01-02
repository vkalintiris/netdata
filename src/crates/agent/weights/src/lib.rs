// SPDX-License-Identifier: GPL-3.0-or-later
//! Metric correlations: which metrics changed most between two time windows.
//!
//! This is the engine of `/api/v{1,2,3}/weights`, `/api/v1/metric_correlations` and the MCP tools that
//! find correlated, anomalous and unstable metrics. Request parsing and the selection of metrics happen
//! before, and writing answers after:
//!
//! 1. [`Windows::new`] checks the times of a [`Request`].
//! 2. The caller selects the metrics, as [`nd_query::MetricInput`]s in the order node, context,
//!    instance, dimension. A context takes part only when [`Windows::covered_by`] its retention.
//! 3. [`run`] scores them into [`Weights`], which says what each answer shape needs of it.
//!
//! The defaults of the endpoints belong to the request layer: C's `metric_correlations` starts from
//! `ks2` in the v1 charts shape, v1 `weights` from `anomaly-rate` in the contexts shape, v2 and v3 from
//! `value` per node. The `context` parameter of v1 is a selection filter like `scope_contexts`.

#![forbid(unsafe_code)]

mod engine;
mod group;
mod ks2;
#[cfg(test)]
mod ks_against_c;
mod ksdist;
mod request;
mod result;

pub use engine::run;
pub use group::{Aggregate, Group, Groups};
pub use request::{Baseline, Error, Method, Request, Span, Windows};
pub use result::{Statistics, Weight, Weights};
