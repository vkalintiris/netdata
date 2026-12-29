// SPDX-License-Identifier: GPL-3.0-or-later
//! What the queries of the API cost, for whoever makes charts of it.

/// Who asked the query engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuerySource {
    Data,
    Weights,
    Badge,
}

/// Counts queries. The daemon gives it to [`Router::count_queries`](crate::Router::count_queries).
pub trait QueryCounter: Send + Sync + 'static {
    /// `metrics` metrics were queried, which read and made these many points.
    fn queried(&self, source: QuerySource, metrics: u64, points_read: u64, points_made: u64);
}
