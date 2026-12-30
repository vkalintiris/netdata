// SPDX-License-Identifier: GPL-3.0-or-later
//! Which charts are exported, and what their dimensions are worth over an interval.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use nd_base::Seconds;
use nd_storage::{Metric, Priority};
use nd_text::pattern::SimplePattern;

use crate::config::DataSource;
use crate::source::{ChartInfo, Dimension, DimensionInfo};

/// The interval of one batch or scrape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) after: Seconds,
    pub(crate) before: Seconds,
}

/// Whether a chart that the patterns accepted has something to export.
pub(crate) fn is_exportable(info: &ChartInfo<'_>, dimensions: usize, source: DataSource) -> bool {
    !info.obsolete && dimensions > 0 && (!info.memory_none || source == DataSource::AsCollected)
}

pub(crate) fn chart_matches(pattern: &SimplePattern, info: &ChartInfo<'_>) -> bool {
    pattern.matches(info.id) || pattern.matches(info.name)
}

/// True when the dimensions do not all have the same algorithm and scale, so that Prometheus cannot keep them under
/// one metric name.
pub(crate) fn is_heterogeneous<D: Dimension>(dimensions: &[D]) -> bool {
    let kind = |d: &DimensionInfo<'_>| {
        (
            d.algorithm,
            d.multiplier.unsigned_abs(),
            d.divisor.unsigned_abs(),
        )
    };
    let mut kinds = dimensions.iter().map(|d| kind(&d.info()));
    let first = kinds.next();
    kinds.any(|k| Some(k) != first)
}

static QUERIES: AtomicU64 = AtomicU64::new(0);
static POINTS_READ: AtomicU64 = AtomicU64::new(0);

/// The queries that exporting made and the points that they read, since the start, for the daemon's own charts.
pub fn queried() -> (u64, u64) {
    (QUERIES.load(Relaxed), POINTS_READ.load(Relaxed))
}

/// The average or sum of the stored points of a window, and the time to report it under.
pub(crate) fn stored(
    metric: &dyn Metric,
    update_every: u32,
    window: Window,
    source: DataSource,
) -> Option<(f64, Seconds)> {
    let retention = metric.retention()?;
    let step = Seconds::from(update_every.max(1));

    // step back to where collection is complete for all metrics, and align to the chart
    let mut after = window.after - 2 * step;
    let mut before = window.before - 2 * step;
    after -= after % step;
    before -= before % step;
    // the latest point is reported the next time
    before -= step;
    after = after.min(before).max(retention.first);
    before = before.min(retention.last);
    if before < retention.first || after > retention.last {
        return None;
    }

    let mut cursor = metric.query(after, before, Priority::Synchronous);
    let (mut sum, mut count, mut read) = (0.0, 0u64, 0u64);
    while let Some(point) = cursor.next() {
        read += 1;
        if point.sum.is_finite() {
            sum += point.sum;
            count += u64::from(point.count);
        }
    }
    QUERIES.fetch_add(1, Relaxed);
    POINTS_READ.fetch_add(read, Relaxed);
    if count == 0 {
        return None;
    }
    let value = if source == DataSource::Sum {
        sum
    } else {
        sum / count as f64
    };
    Some((value, before))
}
