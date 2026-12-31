// SPDX-License-Identifier: GPL-3.0-or-later
//! Time grouping methods of the query engine and their condition grammar.
//!
//! A query reduces the points of one metric that fall into one output row to one number. [`TimeGrouping`] names
//! the method, [`Aggregator`] holds its state, and [`Condition`] is the small grammar of the four methods that
//! answer a question about the data (it is shared with the `lookup` line of alerts).
//!
//! An [`Aggregator`] is built once per query, [`reset`](Aggregator::reset) before each metric and
//! [`flush`](Aggregator::flush)ed once per output row. Some state survives a flush, so rows must be flushed in
//! time order.
//!
//! The C sources are under `src/web/api/queries`; the arithmetic follows them operation by operation, because
//! results must be equal to the last bit.

#![forbid(unsafe_code)]

mod aggregator;
mod condition;
mod grouping;
mod number;
mod series;

pub use aggregator::{Aggregator, RowShape, Smoothing};
pub use condition::{Comparison, Condition, InvalidCondition, Operand, Point};
pub use grouping::{Method, OptionKind, PointMode, TierFetch, TimeGrouping, Traits, Unit};
