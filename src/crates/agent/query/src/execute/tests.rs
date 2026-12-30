// SPDX-License-Identifier: GPL-3.0-or-later
//! What a row gets of which point, by examples. [`explain`] tells it for any metric; `random` for very many.

mod plain;
mod random;

use std::{fmt::Write, sync::Arc};

use nd_base::{STORAGE_TIERS, Seconds, StoragePoint};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use nd_timegroup::TimeGrouping;
use uuid::Uuid;

use super::points::Point;
use super::*;
use crate::engine;
use crate::plan::TierData;

const BASE: Seconds = 1_699_920_000;

/// What one row got of one point.
#[derive(Clone, Copy, Debug)]
pub(super) struct Got {
    row_end: Seconds,
    tier: usize,
    start: Seconds,
    end: Seconds,
    value: f64,
}

impl Got {
    pub fn new(row_end: Seconds, point: &Point, value: f64) -> Self {
        Self {
            row_end,
            tier: point.tier,
            start: point.start(),
            end: point.end(),
            value,
        }
    }
}

/// Points as they are, whatever is wrong with them.
struct Stored(Arc<[StoragePoint]>, Retention);

impl Stored {
    fn new(points: Vec<StoragePoint>, kept: Retention) -> Self {
        Self(points.into(), kept)
    }
}

struct StoredCursor(Arc<[StoragePoint]>, usize, Seconds);

impl Cursor for StoredCursor {
    fn next(&mut self) -> Option<StoragePoint> {
        let point = self.0.get(self.1).copied()?;
        self.1 += 1;
        Some(point)
    }

    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.2
    }
}

impl Metric for Stored {
    fn id(&self) -> Uuid {
        Uuid::nil()
    }

    fn retention(&self) -> Option<Retention> {
        Some(self.1)
    }

    fn update_every(&self) -> u32 {
        1
    }

    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        unreachable!("queries do not collect")
    }

    fn query(&self, after: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        let from = self.0.partition_point(|p| p.end_time < after);
        let to = self.0.partition_point(|p| p.end_time <= before).max(from);
        Box::new(StoredCursor(self.0[from..to].into(), 0, before))
    }

    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

/// A point with its start, end and value.
type Simple = (Seconds, Seconds, f64);

/// The points of a tier, which has one each `interval`. A value is that of all its samples, NaN a gap.
fn tier(interval: Seconds, points: &[Simple]) -> (Stored, u32) {
    let points: Vec<StoragePoint> = points
        .iter()
        .map(|&(start, end, value)| StoragePoint {
            start_time: BASE + start,
            end_time: BASE + end,
            sum: value * interval as f64,
            min: value,
            max: value,
            count: interval as u32,
            ..StoragePoint::GAP
        })
        .collect();
    let kept = Retention {
        first: points[0].end_time,
        last: points[points.len() - 1].end_time,
    };
    (Stored::new(points, kept), interval as u32)
}

/// Points without a hole from `start` to `end`.
fn steady(interval: Seconds, start: Seconds, end: Seconds, value: f64) -> (Stored, u32) {
    let ends = (1..=(end - start) / interval).map(|i| start + i * interval);
    let points: Vec<Simple> = ends.map(|end| (end - interval, end, value)).collect();
    tier(interval, &points)
}

/// Rows of `width` seconds, the first of them after `start`.
fn window(start: Seconds, points: usize, width: Seconds) -> Window {
    Window {
        after: start + 1,
        before: start + points as Seconds * width,
        points,
        group: width as usize,
        granularity: 1,
        update_every: width,
        resampling_group: 1,
        resampling_divisor: 1.0,
        relative: false,
        now: start + 1_000_000,
    }
}

/// A line for each row of `width` seconds, and below it what it got of which point. Values are rates.
fn explain(
    grouping: TimeGrouping,
    condition: &str,
    (count, width): (usize, Seconds),
    tiers: &[(Stored, u32)],
) -> String {
    let window = window(BASE, count, width);
    let mut data: Tiers = [None; STORAGE_TIERS];
    for (slot, (metric, interval)) in data.iter_mut().zip(tiers) {
        *slot = Some(TierData::new(metric, *interval));
    }
    let options = Options::empty();
    let settings = Settings::new(window, grouping, options, None, Priority::Normal, 0);
    let mut aggregator = engine::aggregator(grouping, condition, &Default::default(), &window);
    let (mut samples, mut buffers) = (Samples::default(), Buffers::default());
    let prepared = prepare(&settings, &data, true, None, &mut buffers);
    let stop = || Ok(());
    run(
        &settings,
        prepared,
        &mut aggregator,
        &mut samples,
        &mut buffers,
        &stop,
    )
    .unwrap();

    let mut text = String::new();
    for (row, (value, flags)) in samples.values.iter().zip(&samples.flags).enumerate() {
        let end = window.row_time(row);
        write!(text, "row {}-{}: ", end - width - BASE, end - BASE).unwrap();
        if flags.contains(ValueFlags::EMPTY) {
            text += "empty\n";
        } else {
            writeln!(text, "{value}").unwrap();
        }
        for got in samples.got.iter().filter(|got| got.row_end == end) {
            let (start, end) = (got.start - BASE, got.end - BASE);
            writeln!(text, "  tier {} {start}-{end}: {}", got.tier, got.value).unwrap();
        }
    }
    text
}

#[track_caller]
fn check(explained: String, expected: &str) {
    let lines = |text: &str| {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(&explained), lines(expected), "\n{explained}");
}

#[test]
fn a_sum_shares_a_point_over_two_rows_by_its_seconds() {
    let points = tier(8, &[(0, 8, 1.0), (8, 16, 2.0), (16, 24, 1.0)]);
    check(
        explain(TimeGrouping::Sum, "", (2, 12), &[points]),
        "row 0-12: 16
           tier 0 0-8: 8
           tier 0 8-16: 8
         row 12-24: 16
           tier 0 8-16: 8
           tier 0 16-24: 8",
    );
}

#[test]
fn an_average_takes_the_value_at_the_end_of_the_row_from_the_line_between_points() {
    let points = tier(8, &[(0, 8, 1.0), (8, 16, 2.0), (16, 24, 1.0)]);
    check(
        explain(TimeGrouping::Average, "", (2, 12), &[points]),
        "row 0-12: 1.25
           tier 0 0-8: 1
           tier 0 8-16: 1.5
         row 12-24: 1
           tier 0 16-24: 1",
    );
}

#[test]
fn a_condition_counts_the_seconds_of_a_point_in_each_row() {
    let points = tier(8, &[(0, 8, 1.0), (8, 16, 2.0), (16, 24, 1.0)]);
    check(
        explain(TimeGrouping::PercentageOfTime, ">1", (2, 12), &[points]),
        "row 0-12: 33.333333333333336
           tier 0 0-8: 1
           tier 0 8-16: 1.5
         row 12-24: 33.333333333333336
           tier 0 8-16: 2
           tier 0 16-24: 1",
    );
}

#[test]
fn a_row_in_a_gap_is_empty() {
    let points = || {
        let stored_gap = (10, 15, f64::NAN);
        tier(5, &[(0, 5, 1.0), (5, 10, 1.0), stored_gap, (25, 30, 1.0)])
    };
    check(
        explain(TimeGrouping::Average, "", (3, 10), &[points()]),
        "row 0-10: 1
           tier 0 0-5: 1
           tier 0 5-10: 1
         row 10-20: empty
         row 20-30: 1
           tier 0 25-30: 1",
    );
    // but a question about time has an answer
    check(
        explain(TimeGrouping::PercentageOfTime, "gap", (3, 10), &[points()]),
        "row 0-10: 0
           tier 0 0-5: 1
           tier 0 5-10: 1
         row 10-20: 100
         row 20-30: 50
           tier 0 25-30: 1",
    );
}

#[test]
fn the_first_sample_after_a_gap_is_in_the_row_that_it_ends_in() {
    let points = tier(1, &[(9, 10, 1.0), (32, 33, 7.0), (33, 34, 1.0)]);
    check(
        explain(TimeGrouping::Max, "", (4, 10), &[points]),
        "row 0-10: 1
           tier 0 9-10: 1
         row 10-20: empty
         row 20-30: empty
         row 30-40: 7
           tier 0 32-33: 7
           tier 0 33-34: 1",
    );
}

#[test]
fn a_switch_of_tiers_inside_a_row_counts_each_second_once() {
    let (fine, coarse) = (steady(5, 25, 40, 1.0), steady(10, 0, 30, 1.0));
    check(
        explain(TimeGrouping::Sum, "", (2, 20), &[fine, coarse]),
        "row 0-20: 20
           tier 1 0-10: 10
           tier 1 10-20: 10
         row 20-40: 20
           tier 1 20-25: 5
           tier 0 25-30: 5
           tier 0 30-35: 5
           tier 0 35-40: 5",
    );
}

#[test]
fn the_finer_tier_wins_where_two_overlap() {
    let (fine, coarse) = (steady(5, 25, 40, 9.0), steady(20, 0, 40, 1.0));
    check(
        explain(TimeGrouping::Sum, "", (1, 40), &[fine, coarse]),
        "row 0-40: 160
           tier 1 0-20: 20
           tier 1 20-25: 5
           tier 0 25-30: 45
           tier 0 30-35: 45
           tier 0 35-40: 45",
    );
}

#[test]
fn a_coarse_point_is_not_used_when_a_finer_one_starts_with_it() {
    let (fine, coarse) = (steady(10, 20, 40, 1.0), steady(20, 0, 40, 1.0));
    check(
        explain(TimeGrouping::Sum, "", (1, 40), &[fine, coarse]),
        "row 0-40: 40
           tier 1 0-20: 20
           tier 0 20-30: 10
           tier 0 30-40: 10",
    );
}

#[test]
fn the_sum_of_a_rate_is_its_volume_at_each_tier() {
    // the point of tier 1 has the sum of 60 samples of 1 second
    let (fine, coarse) = (steady(30, 60, 120, 2.0), steady(60, 0, 120, 2.0));
    check(
        explain(TimeGrouping::Sum, "", (2, 60), &[fine, coarse]),
        "row 0-60: 120
           tier 1 0-60: 120
         row 60-120: 120
           tier 0 60-90: 60
           tier 0 90-120: 60",
    );
}

#[test]
fn a_storage_that_does_not_advance_is_left() {
    // a repeated point is not used again
    let some = [
        (0, 5, 1.0),
        (0, 5, 1.0),
        (0, 5, 1.0),
        (5, 10, 1.0),
        (10, 15, 1.0),
    ];
    check(
        explain(TimeGrouping::Sum, "", (2, 10), &[tier(5, &some)]),
        "row 0-10: 10
           tier 0 0-5: 5
           tier 0 5-10: 5
         row 10-20: 5
           tier 0 10-15: 5",
    );
    // and one that never ends does not keep the query
    let mut endless = vec![(0, 5, 1.0); 500];
    endless.push((95, 100, 1.0));
    let text = explain(TimeGrouping::Average, "", (3, 10), &[tier(5, &endless)]);
    assert_eq!(text.lines().filter(|l| l.starts_with("row")).count(), 3);
}
