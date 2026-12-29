// SPDX-License-Identifier: GPL-3.0-or-later
//! What the writers need of a query result. The same types as in `nd-query`, less what only the engine uses.

use std::sync::Arc;
use std::time::Duration;

use bitflags::bitflags;
use nd_base::{STORAGE_TIERS, Seconds};
use uuid::Uuid;

bitflags! {
    /// The `options` of a data request, with the bit numbers of C (`RRDR_OPTIONS`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Options: u64 {
        const NONZERO = 1 << 0;
        /// Oldest row first.
        const REVERSED = 1 << 1;
        const ABSOLUTE = 1 << 2;
        const DIMS_MIN2MAX = 1 << 3;
        const DIMS_AVERAGE = 1 << 4;
        const DIMS_MIN = 1 << 5;
        const DIMS_MAX = 1 << 6;
        const SECONDS = 1 << 7;
        const MILLISECONDS = 1 << 8;
        const NULL2ZERO = 1 << 9;
        const OBJECT_ROWS = 1 << 10;
        const GOOGLE_JSON = 1 << 11;
        const JSON_WRAP = 1 << 12;
        const LABEL_QUOTES = 1 << 13;
        const PERCENTAGE = 1 << 14;
        const UNALIGNED = 1 << 15;
        const DISPLAY_ABSOLUTE = 1 << 16;
        const MATCH_IDS = 1 << 17;
        const MATCH_NAMES = 1 << 18;
        const NATURAL_POINTS = 1 << 19;
        const VIRTUAL_POINTS = 1 << 20;
        const ANOMALY_BIT = 1 << 21;
        /// Not aggregated to the end, for Cloud to merge.
        const RAW = 1 << 22;
        const ANOMALY_RATES = 1 << 23;
        const SELECTED_TIER = 1 << 24;
        const ALL_DIMENSIONS = 1 << 25;
        const DETAILS = 1 << 26;
        const DEBUG = 1 << 27;
        const MINIFY = 1 << 28;
        const GROUP_BY_LABELS = 1 << 29;
        const MINIMAL_STATS = 1 << 30;
        const LONG_JSON_KEYS = 1 << 31;
        const MCP_INFO = 1 << 32;
        const RFC3339 = 1 << 33;
        const CARDINALITY_LIMIT_ALL = 1 << 34;
    }
}

bitflags! {
    /// What a cell says about itself.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct ValueFlags: u8 {
        const EMPTY = 1;
        const RESET = 2;
        const PARTIAL = 4;
    }
}

bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct DimFlags: u8 {
        const HIDDEN = 1;
        const NONZERO = 2;
        const SELECTED = 4;
        const QUERIED = 8;
        const FAILED = 16;
        const GROUPED = 32;
        const NOT_RATE = 64;
    }
}

bitflags! {
    /// The keys of one group-by pass.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct GroupBy: u16 {
        const SELECTED = 1;
        const DIMENSION = 2;
        const INSTANCE = 4;
        const LABEL = 8;
        const NODE = 16;
        const CONTEXT = 32;
        const UNITS = 64;
        const PERCENTAGE_OF_INSTANCE = 128;
    }
}

impl GroupBy {
    pub const NAMES: [(&'static str, GroupBy); 8] = [
        ("dimension", Self::DIMENSION),
        ("instance", Self::INSTANCE),
        ("percentage-of-instance", Self::PERCENTAGE_OF_INSTANCE),
        ("label", Self::LABEL),
        ("node", Self::NODE),
        ("context", Self::CONTEXT),
        ("units", Self::UNITS),
        ("selected", Self::SELECTED),
    ];

    /// Unknown names are ignored. `percentage-of-instance` and then `selected` each stand alone.
    pub fn parse(text: &str) -> Self {
        let by = crate::names::words(text)
            .filter_map(|w| Self::NAMES.iter().find(|(name, _)| *name == w))
            .fold(Self::empty(), |by, (_, flag)| by | *flag);
        if by.contains(Self::PERCENTAGE_OF_INSTANCE) {
            Self::PERCENTAGE_OF_INSTANCE
        } else if by.contains(Self::SELECTED) {
            Self::SELECTED
        } else {
            by
        }
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .iter()
            .filter(move |(_, flag)| self.contains(*flag))
            .map(|(name, _)| *name)
    }
}

/// How the metrics of a group become one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Aggregation {
    #[default]
    Average,
    Min,
    Max,
    Sum,
    Percentage,
    Extremes,
}

impl Aggregation {
    /// Unknown names mean average.
    pub fn parse(name: &str) -> Self {
        match name {
            "min" => Self::Min,
            "max" => Self::Max,
            "sum" => Self::Sum,
            "percentage" => Self::Percentage,
            "extremes" => Self::Extremes,
            _ => Self::Average,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Average => "average",
            Self::Min => "min",
            Self::Max => "max",
            Self::Sum => "sum",
            Self::Percentage => "percentage",
            Self::Extremes => "extremes",
        }
    }
}

/// One group-by pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    pub by: GroupBy,
    pub labels: Vec<String>,
    pub aggregation: Aggregation,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub machine_guid: String,
    pub hostname: String,
    pub node_id: Option<Uuid>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub units: String,
    pub update_every: u32,
    pub labels: Vec<(String, String)>,
    pub alerts: Vec<Alert>,
    pub node: Arc<Node>,
    pub context: Arc<Context>,
}

/// The rows: `points` of them, `update_every` seconds each.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Window {
    pub after: Seconds,
    pub before: Seconds,
    pub points: usize,
    pub granularity: Seconds,
    pub update_every: Seconds,
    pub relative: bool,
}

/// Running totals of stored points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub count: u64,
    pub anomaly_count: u64,
}

impl Stats {
    pub fn merge(&mut self, other: &Self) {
        if self.count == 0 {
            *self = *other;
        } else if other.count != 0 && other.sum.is_finite() {
            self.min = self.min.min(other.min);
            self.max = self.max.max(other.max);
            self.sum += other.sum;
            self.count += other.count;
            self.anomaly_count += other.anomaly_count;
        }
    }

    pub fn average(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum / self.count as f64
        }
    }

    /// The share of anomalous samples, 0 to 100.
    pub fn anomaly_rate(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.anomaly_count as f64 * 100.0 / self.count as f64
        }
    }

    /// The share of this in the sum of `total`, 0 to 100.
    pub fn contribution(&self, total: &Self) -> f64 {
        if total.sum > 0.0 {
            self.sum * 100.0 / total.sum
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    pub id: String,
    pub name: String,
    pub units: String,
    /// The units of the metrics behind it, which the `db` section shows.
    pub source_units: String,
    pub priority: u32,
    /// How many metrics were aggregated into it.
    pub contributors: u32,
    pub flags: DimFlags,
    pub labels: Vec<(String, Vec<String>)>,
    /// The stored points that were read for it.
    pub stored: Stats,
    /// Over its rows. `anomaly_count` is the sum of anomaly rates times 10.
    pub view: Stats,
    /// v1 only: the metric this column is, unless it is the folded rest.
    pub source: Option<usize>,
}

impl Column {
    pub fn view_anomaly_rate(&self) -> f64 {
        self.view.anomaly_rate() / 1000.0
    }
}

/// What happened to one metric of the input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetricReport {
    /// Its index in the input list.
    pub input: usize,
    pub flags: DimFlags,
    pub stats: Stats,
    /// Where it went in the table.
    pub column: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierStats {
    pub queries: u64,
    pub points: u64,
    pub update_every: Seconds,
    pub first: Seconds,
    pub last: Seconds,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DbStats {
    pub first: Seconds,
    pub last: Seconds,
    pub update_every: Seconds,
    pub tiers: [TierStats; STORAGE_TIERS],
    pub tier_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cardinality {
    pub folded: usize,
    /// The largest total among the folded columns.
    pub cut: f64,
}

/// Which of the newest rows may be cut off because not every metric has its value yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trimming {
    pub max_update_every: Seconds,
    pub expected_after: Seconds,
    pub trimmed_after: Seconds,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub selected: u64,
    pub excluded: u64,
    pub queried: u64,
    pub failed: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlertCounts {
    pub clear: u64,
    pub warning: u64,
    pub critical: u64,
    pub other: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeSummary {
    pub node: Arc<Node>,
    pub instances: Counts,
    pub metrics: Counts,
    pub alerts: AlertCounts,
    pub stats: Stats,
    pub duration: Duration,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextSummary {
    pub context: Arc<Context>,
    pub instances: Counts,
    pub metrics: Counts,
    pub alerts: AlertCounts,
    pub stats: Stats,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstanceSummary {
    pub instance: Arc<Instance>,
    /// Its place in [`Summary::nodes`].
    pub node: usize,
    pub metrics: Counts,
    pub alerts: AlertCounts,
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DimensionSummary {
    pub name: Arc<str>,
    pub priority: u32,
    pub metrics: Counts,
    pub stats: Stats,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelValueSummary {
    pub value: String,
    pub metrics: Counts,
    pub stats: Stats,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelSummary {
    pub key: String,
    pub metrics: Counts,
    pub stats: Stats,
    pub values: Vec<LabelValueSummary>,
}

/// Lists are in the order of the input, dimensions by priority and name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub nodes: Vec<NodeSummary>,
    pub contexts: Vec<ContextSummary>,
    pub instances: Vec<InstanceSummary>,
    pub dimensions: Vec<DimensionSummary>,
    pub labels: Vec<LabelSummary>,
}

/// One value of the table.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub value: f64,
    pub anomaly_rate: f64,
    pub flags: ValueFlags,
    /// Contributions to it.
    pub count: u32,
    /// The total of the hidden dimensions, for a raw percentage.
    pub hidden: Option<f64>,
}

/// The result of a query.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub window: Window,
    /// The options in effect.
    pub options: Options,
    /// `None` is a v1 answer: one column per metric.
    pub group_by: Option<Arc<[Pass; 2]>>,
    /// Rows to show.
    pub rows: usize,
    pub columns: Vec<Column>,
    /// Row-major.
    cells: Vec<Cell>,
    /// The smallest and largest value; NaN when there is none.
    pub min: f64,
    pub max: f64,
    pub label_keys: Vec<String>,
    pub trimming: Trimming,
    pub cardinality: Option<Cardinality>,
    pub db: DbStats,
    /// All stored points of all metrics.
    pub totals: Stats,
    pub summary: Summary,
    pub metrics: Vec<MetricReport>,
}

impl Table {
    /// A table of `cells`, row by row; missing ones are empty. The rest is for the caller to fill in.
    pub fn new(window: Window, options: Options, columns: Vec<Column>, cells: Vec<Cell>) -> Self {
        let values = || {
            cells
                .iter()
                .filter(|c| !c.flags.contains(ValueFlags::EMPTY))
                .map(|c| c.value)
        };
        Self {
            rows: window.points,
            min: values().fold(f64::NAN, f64::min),
            max: values().fold(f64::NAN, f64::max),
            window,
            options,
            columns,
            cells,
            ..Self::default()
        }
    }

    fn cell(&self, row: usize, column: usize) -> Option<&Cell> {
        if column >= self.columns.len() {
            return None;
        }
        self.cells.get(row * self.columns.len() + column)
    }

    /// The end of the time of a row.
    pub fn time(&self, row: usize) -> Seconds {
        let w = &self.window;
        w.after + (w.update_every - w.granularity) + row as Seconds * w.update_every
    }

    pub fn value(&self, row: usize, column: usize) -> f64 {
        self.cell(row, column).map_or(f64::NAN, |c| c.value)
    }

    pub fn flags(&self, row: usize, column: usize) -> ValueFlags {
        self.cell(row, column)
            .map_or(ValueFlags::EMPTY, |c| c.flags)
    }

    pub fn anomaly_rate(&self, row: usize, column: usize) -> f64 {
        self.cell(row, column).map_or(0.0, |c| c.anomaly_rate)
    }

    pub fn count(&self, row: usize, column: usize) -> u32 {
        self.cell(row, column).map_or(0, |c| c.count)
    }

    pub fn hidden(&self, row: usize, column: usize) -> Option<f64> {
        self.cell(row, column).and_then(|c| c.hidden)
    }

    pub fn has_hidden(&self) -> bool {
        self.cells.iter().any(|c| c.hidden.is_some())
    }

    /// Whether the column is shown.
    pub fn is_exposed(&self, column: usize) -> bool {
        self.columns.get(column).is_some_and(|c| {
            let queried = c.flags.contains(DimFlags::QUERIED);
            queried
                && (self.options.contains(Options::RAW)
                    || (!c.flags.contains(DimFlags::HIDDEN)
                        && (!self.options.contains(Options::NONZERO)
                            || c.flags.contains(DimFlags::NONZERO))))
        })
    }

    /// The indexes of the shown columns.
    pub fn exposed(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.columns.len()).filter(|&c| self.is_exposed(c))
    }

    /// One value of a row from its shown columns, as the `DIMS_*` options say.
    pub fn reduce(&self, row: usize, options: Options) -> Reduced {
        let cells = || {
            self.exposed()
                .filter_map(move |c| self.cell(row, c))
                .filter(|c| !c.flags.contains(ValueFlags::EMPTY))
        };
        let count = cells().count();
        let null = if options.contains(Options::NULL2ZERO) {
            0.0
        } else {
            f64::NAN
        };
        if count == 0 {
            return Reduced {
                value: null,
                anomaly_rate: 0.0,
                empty: true,
            };
        }
        let sum = || cells().map(|c| c.value).sum::<f64>();
        let min = || cells().map(|c| c.value).fold(f64::NAN, f64::min);
        let max = || cells().map(|c| c.value).fold(f64::NAN, f64::max);
        let value = if options.contains(Options::DIMS_MIN2MAX) {
            max() - min()
        } else if options.contains(Options::DIMS_AVERAGE) {
            sum() / count as f64
        } else if options.contains(Options::DIMS_MIN) {
            min()
        } else if options.contains(Options::DIMS_MAX) {
            max()
        } else {
            sum()
        };
        Reduced {
            value: if value.is_finite() { value } else { null },
            anomaly_rate: cells().map(|c| c.anomaly_rate).sum::<f64>() / count as f64,
            empty: false,
        }
    }
}

/// One value made of several dimensions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reduced {
    pub value: f64,
    pub anomaly_rate: f64,
    pub empty: bool,
}
