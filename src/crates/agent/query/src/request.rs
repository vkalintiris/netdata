// SPDX-License-Identifier: GPL-3.0-or-later
//! What the caller gives: the request and the selected metrics. Request parsing and selection happen before.

use std::{sync::Arc, sync::atomic::AtomicBool, time::Instant};

use nd_base::Seconds;
use nd_storage::{Metric, Priority};
use nd_timegroup::{InvalidCondition, Smoothing, TimeGrouping};
use uuid::Uuid;

use crate::flags::{Aggregation, GroupBy, Options};

/// The most label keys one pass takes.
pub const MAX_LABEL_KEYS: usize = 10;

/// One group-by pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    pub by: GroupBy,
    /// The label keys; giving any adds [`GroupBy::LABEL`].
    pub labels: Vec<String>,
    pub aggregation: Aggregation,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub after: Seconds,
    pub before: Seconds,
    /// 0 for the natural points of the data.
    pub points: usize,
    /// The wall clock.
    pub now: Seconds,
    pub grouping: TimeGrouping,
    /// The `time_group_options`: a percentage or a condition.
    pub grouping_options: String,
    pub smoothing: Smoothing,
    /// The `time_resampling` (v1 `gtime`), 0 for none.
    pub resampling: Seconds,
    /// A forced tier. One the metrics do not have is ignored.
    pub tier: Option<usize>,
    pub options: Options,
    /// `None` is a v1 answer: one column per metric. `Some` is v2 and v3, grouped in up to two passes.
    pub group_by: Option<[Pass; 2]>,
    /// The most columns; the rest are folded into one. 0 for no limit.
    pub cardinality_limit: usize,
    pub priority: Priority,
    /// For one part of a larger query: the shortest collection interval of the whole, which natural points are
    /// spaced by. `None` when the metrics given are all there is.
    pub shortest_update_every: Option<Seconds>,
}

impl Request {
    /// A request with the defaults of the v1 data API.
    pub fn new(after: Seconds, before: Seconds, points: usize, now: Seconds) -> Self {
        Self {
            after,
            before,
            points,
            now,
            grouping: TimeGrouping::Average,
            grouping_options: String::new(),
            smoothing: Smoothing::default(),
            resampling: 0,
            tier: None,
            options: Options::empty(),
            group_by: None,
            cardinality_limit: 0,
            priority: Priority::Normal,
            shortest_update_every: None,
        }
    }

    /// The APIs answer "Invalid time-group condition." when this fails.
    pub fn check(&self) -> Result<(), InvalidCondition> {
        self.grouping.check_options(&self.grouping_options)
    }

    /// Whether dimensions the request does not select have to be queried too, as [`Role::Hidden`]: they are the
    /// denominator of a percentage.
    pub fn needs_all_dimensions(&self) -> bool {
        self.options.contains(Options::PERCENTAGE)
            || self.group_by.as_ref().is_some_and(percentage_of_group)
    }
}

impl Pass {
    pub(crate) fn is_percentage(&self) -> bool {
        self.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE)
            || self.aggregation == Aggregation::Percentage
    }
}

pub(crate) fn percentage_of_group(passes: &[Pass; 2]) -> bool {
    passes.iter().any(Pass::is_percentage)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Node {
    pub machine_guid: String,
    pub hostname: String,
    pub node_id: Option<Uuid>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Context {
    pub id: String,
    pub title: String,
    pub units: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertStatus {
    Clear,
    Warning,
    Critical,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub name: String,
    pub status: AlertStatus,
}

/// One instance (chart). Its metrics share it. Two with the same node, context and id are the same instance.
#[derive(Debug, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub units: String,
    pub update_every: u32,
    /// In the order the answers list them.
    pub labels: Vec<(String, String)>,
    pub alerts: Vec<Alert>,
    pub node: Arc<Node>,
    pub context: Arc<Context>,
}

/// What the request's selection made of a dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Queried and shown.
    Selected,
    /// Selected by naming it: it stays also when `nonzero` would drop it.
    Named,
    /// Queried only as part of a total; see [`Request::needs_all_dimensions`].
    Hidden,
    /// Not queried; the statistics count it.
    Excluded,
}

/// A tier of one metric.
#[derive(Clone)]
pub struct Tier {
    pub metric: Arc<dyn Metric>,
    /// Seconds per point at this tier.
    pub update_every: u32,
}

/// One dimension of one instance. The order of the list is the order of the columns and of the statistics: C walks
/// nodes, then contexts, instances and dimensions.
#[derive(Clone)]
pub struct MetricInput {
    pub instance: Arc<Instance>,
    pub id: Arc<str>,
    pub name: Arc<str>,
    /// The position of the dimension in its instance.
    pub priority: u32,
    /// Collected as a counter, stored as a rate per second.
    pub stored_as_rate: bool,
    pub role: Role,
    /// Indexed by tier; `None` where the metric is not there.
    pub tiers: Vec<Option<Tier>>,
    /// The last value the collector stored, if the metric is being collected and that was not a gap.
    pub last_value: Option<f64>,
}

/// What a query may use.
#[derive(Clone, Copy)]
pub struct Control<'a> {
    pub deadline: Option<Instant>,
    /// Set by the caller when the requester went away.
    pub cancelled: Option<&'a AtomicBool>,
    /// The most cells (rows times columns) of one table.
    pub max_cells: usize,
    /// The most threads that run metrics, the calling one included.
    pub threads: usize,
}

impl Default for Control<'_> {
    fn default() -> Self {
        Self {
            deadline: None,
            cancelled: None,
            // about 1 GiB of tables
            max_cells: 20_000_000,
            threads: std::thread::available_parallelism().map_or(1, |n| n.get().min(16)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryError {
    Timeout,
    Cancelled,
    InvalidCondition,
    /// The times or counts overflow.
    InvalidWindow,
    /// The table would have more than [`Control::max_cells`] cells.
    TooLarge,
    /// A worker thread died.
    Internal,
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "Query timeout exceeded",
            Self::Cancelled => "Query interrupted",
            Self::InvalidCondition => "Invalid time-group condition.",
            Self::InvalidWindow => "Invalid time window",
            Self::TooLarge => "Query result is too large",
            Self::Internal => "Query failed",
        })
    }
}

impl std::error::Error for QueryError {}
