// SPDX-License-Identifier: GPL-3.0-or-later
//! The result. Writers need this and the request, nothing else.

use std::{sync::Arc, time::Duration};

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::Retention;

use crate::flags::{DimFlags, Options, ValueFlags};
use crate::plan::{self, Plan, TierData};
use crate::request::{Pass, Role};
use crate::stats::Stats;
use crate::summary::Summary;
use crate::window::Window;

/// One column of the table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    pub id: String,
    pub name: String,
    /// The units of the values.
    pub units: String,
    /// The units of the metrics behind it, which `db` sections show.
    pub source_units: String,
    pub priority: u32,
    /// Metrics, or groups of the pass before, that were mapped to it (`aggregated`). 0 in a v1 answer.
    pub contributors: u32,
    pub flags: DimFlags,
    /// The label values behind it, with [`Options::GROUP_BY_LABELS`].
    pub labels: Vec<(String, Vec<String>)>,
    /// The stored points that were read for it (v2: `db.dimensions.sts`).
    pub stored: Stats,
    /// Over its rows (v2: `view.dimensions.sts`). Its `anomaly_count` is the sum of anomaly rates times 10.
    pub view: Stats,
    /// v1 only: the metric of the input list this column is; `None` for the fold of a cardinality limit.
    pub source: Option<usize>,
}

impl Column {
    /// The anomaly rate of [`Self::view`].
    pub fn view_anomaly_rate(&self) -> f64 {
        self.view.anomaly_rate() / 1000.0
    }
}

/// What happened to one metric of the input.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricReport {
    /// Its index in the input list.
    pub input: usize,
    pub role: Role,
    pub flags: DimFlags,
    /// Its stored points, each counted once. Positive values in v2.
    pub stats: Stats,
    /// Where it went in the table; `None` if nowhere.
    pub column: Option<usize>,
    pub plan: Plan,
    pub duration: Duration,
}

/// What one tier was asked (the `db` section).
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
    /// The shortest collection interval of the queried instances.
    pub update_every: Seconds,
    pub tiers: [TierStats; STORAGE_TIERS],
    /// How many tiers the metrics have.
    pub tier_count: usize,
}

/// The shorter of two intervals, of which 0 is one that is not known.
pub(crate) fn shorter(a: Seconds, b: Seconds) -> Seconds {
    if a == 0 || (b != 0 && b < a) { b } else { a }
}

impl TierStats {
    /// Widens the retention by that of one metric.
    pub(crate) fn cover(&mut self, data: &TierData) {
        self.update_every = shorter(self.update_every, data.update_every);
        let known = (self.last != 0).then_some(Retention {
            first: self.first,
            last: self.last,
        });
        if let Some(Retention { first, last }) = plan::join(known, data.kept) {
            (self.first, self.last) = (first, last);
        }
    }
}

/// How the newest, still incomplete rows of a grouped answer were treated (`partial_data_trimming`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trimming {
    /// Twice the longest collection interval.
    pub max_update_every: Seconds,
    /// Rows from here on may be incomplete.
    pub expected_after: Seconds,
    /// The first row cut off; the end of the window when none was.
    pub trimmed_after: Seconds,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cardinality {
    pub folded: usize,
    /// The largest total among the folded columns.
    pub cut: f64,
}

#[derive(Clone, Debug)]
pub struct Table {
    pub window: Window,
    /// The options in effect: v2 forces `absolute` for some groupings. `nonzero` is dropped when it would hide
    /// everything, and in v1 unless dimensions were named.
    pub options: Options,
    /// The units the request puts in place of those of the metrics, which an answer without columns still names.
    pub replaced_units: Option<&'static str>,
    /// The passes as they ran, with the keys that later passes need added to earlier ones. `None` is v1.
    pub group_by: Option<Arc<[Pass; 2]>>,
    /// Rows to show. Less than `window.points` when the incomplete newest rows were cut off.
    pub rows: usize,
    pub columns: Vec<Column>,
    /// Row-major, `window.points * columns.len()`; the same for the next two.
    pub(crate) values: Vec<f64>,
    pub(crate) anomaly: Vec<f64>,
    pub(crate) flags: Vec<ValueFlags>,
    /// Contributions per cell; empty in v1.
    pub(crate) counts: Vec<u32>,
    /// The totals of the hidden dimensions of a raw percentage answer; empty when there are none.
    pub(crate) hidden: Vec<f64>,
    /// The smallest and largest value; NaN when there is none.
    pub min: f64,
    pub max: f64,
    /// Label keys over all columns, in order of appearance.
    pub label_keys: Vec<String>,
    pub trimming: Trimming,
    pub cardinality: Option<Cardinality>,
    pub db: DbStats,
    /// All stored points of all metrics, positive values (v2).
    pub totals: Stats,
    pub summary: Summary,
    pub metrics: Vec<MetricReport>,
    pub points_read: u64,
    pub points_generated: u64,
}

impl Table {
    fn cell(&self, row: usize, column: usize) -> Option<usize> {
        (row < self.window.points && column < self.columns.len())
            .then(|| row * self.columns.len() + column)
    }

    /// The end of the time of a row.
    pub fn time(&self, row: usize) -> Seconds {
        self.window.row_time(row)
    }

    /// NaN outside the table.
    pub fn value(&self, row: usize, column: usize) -> f64 {
        self.cell(row, column)
            .and_then(|i| self.values.get(i).copied())
            .unwrap_or(f64::NAN)
    }

    pub fn flags(&self, row: usize, column: usize) -> ValueFlags {
        self.cell(row, column)
            .and_then(|i| self.flags.get(i).copied())
            .unwrap_or(ValueFlags::EMPTY)
    }

    pub fn anomaly_rate(&self, row: usize, column: usize) -> f64 {
        self.cell(row, column)
            .and_then(|i| self.anomaly.get(i).copied())
            .unwrap_or(0.0)
    }

    /// Contributions to a cell (the `count` of a raw answer).
    pub fn count(&self, row: usize, column: usize) -> u32 {
        self.cell(row, column)
            .and_then(|i| self.counts.get(i).copied())
            .unwrap_or(0)
    }

    /// The hidden total of a cell of a raw percentage answer.
    pub fn hidden(&self, row: usize, column: usize) -> Option<f64> {
        self.cell(row, column)
            .and_then(|i| self.hidden.get(i).copied())
    }

    pub fn has_hidden(&self) -> bool {
        !self.hidden.is_empty()
    }

    /// Whether writers show the column. C: `rrdr_dimension_should_be_exposed()`.
    pub fn is_exposed(&self, column: usize) -> bool {
        self.columns
            .get(column)
            .is_some_and(|c| exposed(c.flags, self.options))
    }

    /// The indexes of the columns writers show.
    pub fn exposed(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.columns.len()).filter(|&c| self.is_exposed(c))
    }

    /// One value of a row from its shown columns, as the `DIMS_*` and `NULL2ZERO` options say.
    pub fn reduce(&self, row: usize, options: Options) -> Reduced {
        reduce(
            options,
            self.exposed()
                .filter(|&c| !self.flags(row, c).contains(ValueFlags::EMPTY))
                .map(|c| (self.value(row, c), self.anomaly_rate(row, c))),
        )
    }
}

pub(crate) fn exposed(flags: DimFlags, options: Options) -> bool {
    if options.contains(Options::RAW) && flags.contains(DimFlags::QUERIED) {
        return true;
    }
    !flags.contains(DimFlags::HIDDEN)
        && flags.contains(DimFlags::QUERIED)
        && (!options.contains(Options::NONZERO) || flags.contains(DimFlags::NONZERO))
}

/// One value made of several dimensions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reduced {
    /// NaN (0 with `NULL2ZERO`) when empty.
    pub value: f64,
    pub anomaly_rate: f64,
    pub empty: bool,
}

/// C: `rrdr2value()`. `cells` are the values and anomaly rates that are not empty.
pub fn reduce(options: Options, cells: impl Iterator<Item = (f64, f64)>) -> Reduced {
    let (mut sum, mut min, mut max, mut anomaly, mut count) =
        (0.0, f64::NAN, f64::NAN, 0.0, 0usize);
    for (value, rate) in cells {
        if count == 0 {
            (min, max) = (value, value);
        }
        sum += value;
        if value < min {
            min = value;
        }
        if value > max {
            max = value;
        }
        anomaly += rate;
        count += 1;
    }
    let zero = options.contains(Options::NULL2ZERO);
    if count == 0 {
        return Reduced {
            value: if zero { 0.0 } else { f64::NAN },
            anomaly_rate: 0.0,
            empty: true,
        };
    }
    let mut value = if options.contains(Options::DIMS_MIN2MAX) {
        max - min
    } else if options.contains(Options::DIMS_AVERAGE) {
        sum / count as f64
    } else if options.contains(Options::DIMS_MIN) {
        min
    } else if options.contains(Options::DIMS_MAX) {
        max
    } else {
        sum
    };
    if zero && !value.is_finite() {
        value = 0.0;
    }
    Reduced {
        value,
        anomaly_rate: anomaly / count as f64,
        empty: false,
    }
}
