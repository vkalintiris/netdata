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
fn the_newest_row_has_what_only_the_finer_tier_has_yet() {
    // the point 60-80 of tier 1 is not complete at 75
    let tiers = || [steady(5, 0, 75, 9.0), steady(10, 0, 60, 9.0)];
    let explained = "row 0-75: 100
           tier 1 0-10: 9
           tier 1 10-20: 9
           tier 1 20-30: 9
           tier 1 30-40: 9
           tier 1 40-50: 9
           tier 0 50-55: 9
           tier 0 55-60: 9
           tier 0 60-65: 9
           tier 0 65-70: 9
           tier 0 70-75: 9";
    let time = TimeGrouping::PercentageOfTime;
    check(explain(time, ">5", (1, 75), &tiers()), explained);
    let max = explained.replace("75: 100", "75: 9");
    check(explain(TimeGrouping::Max, "", (1, 75), &tiers()), &max);
}

#[test]
fn an_average_takes_a_row_from_the_tier_that_has_most_of_it() {
    // in an average of both, the nine points of tier 0 would weigh more than the five of tier 1
    let average = |(count, width), start| {
        let tiers = [steady(5, start, 75, 1.0), steady(10, 0, 60, 7.0)];
        explain(TimeGrouping::Average, "", (count, width), &tiers)
    };
    let all_fine = average((1, 75), 0);
    assert!(all_fine.starts_with("row 0-75: 1\n"), "{all_fine}");
    assert!(!all_fine.contains("tier 1"), "{all_fine}");
    // tier 0 has less of the first row, tier 1 nothing of the last
    check(
        average((3, 30), 45),
        "row 0-30: 7
           tier 1 0-10: 7
           tier 1 10-20: 7
           tier 1 20-30: 7
         row 30-60: 7
           tier 1 30-40: 7
           tier 1 40-50: 7
           tier 1 50-60: 7
         row 60-90: 1
           tier 0 60-65: 1
           tier 0 65-70: 1
           tier 0 70-75: 1",
    );
}

#[test]
fn a_point_over_the_start_of_a_segment_is_used_as_in_its_own_tier() {
    // of 14-21 an average had the end of the row before, and a question about time has the seconds after 15
    let explained = |grouping, condition| {
        let tiers = [steady(7, 14, 56, 1.0), steady(15, 0, 30, 7.0)];
        explain(grouping, condition, (4, 15), &tiers)
    };
    let average = explained(TimeGrouping::Average, "");
    let rows =
        "row 0-15: 7\n  tier 1 0-15: 7\nrow 15-30: 1\n  tier 0 21-28: 1\n  tier 0 28-35: 1\nrow";
    assert!(average.starts_with(rows), "{average}");
    let samples = explained(TimeGrouping::PercentageOfSamples, "<5");
    let row = "row 15-30: 100\n  tier 0 14-21: 1\n  tier 0 21-28: 1\n  tier 0 28-35: 1\nrow";
    assert!(
        samples.contains("row 0-15: 0\n") && samples.contains(row),
        "{samples}"
    );
}

#[test]
fn the_first_sample_of_the_finer_tier_is_not_lost_after_a_gap() {
    // the second row ends with it, and of tier 1 only a point goes into that row, which the first one used
    let (fine, coarse) = (steady(1, 29, 45, 1.0), steady(10, 0, 20, 7.0));
    check(
        explain(TimeGrouping::Average, "", (2, 15), &[fine, coarse]),
        "row 0-15: 7
           tier 1 0-10: 7
           tier 1 10-20: 7
         row 15-30: 1
           tier 0 29-30: 1",
    );
}

#[test]
fn a_row_that_costs_too_much_of_the_finer_tier_stays_with_the_coarser() {
    let average = |width| {
        let tiers = [steady(1, 0, width, 1.0), steady(60, 0, width - 61, 7.0)];
        explain(TimeGrouping::Average, "", (1, width), &tiers)
    };
    assert!(average(1500).contains(": 1\n  tier 0"));
    assert!(average(1561).contains(": 7\n  tier 1"));
}

#[test]
fn values_that_do_not_weigh_points_come_from_both_tiers() {
    let mut fine: Vec<Simple> = (0..15).map(|i| (i * 5, i * 5 + 5, 1.0)).collect();
    fine[14].2 = 9.0;
    for (grouping, value) in [
        (TimeGrouping::Latest, 9),
        (TimeGrouping::Extremes, 9),
        (TimeGrouping::Min, 1),
        // from the first value to the last
        (TimeGrouping::IncrementalSum, 8),
    ] {
        let tiers = [tier(5, &fine), steady(10, 0, 60, 1.0)];
        let text = explain(grouping, "", (1, 75), &tiers);
        let row = format!("row 0-75: {value}\n");
        assert!(text.starts_with(&row), "{grouping:?}\n{text}");
        assert!(text.contains("tier 1 0-10: 1\n"), "{grouping:?}\n{text}");
    }
}

#[test]
fn a_sum_keeps_a_coarse_point_between_a_gap_and_a_switch() {
    let fine = steady(5, 45, 60, 1.0);
    let coarse = tier(10, &[(0, 10, 1.0), (40, 50, 1.0)]);
    check(
        explain(TimeGrouping::Sum, "", (3, 20), &[fine, coarse]),
        "row 0-20: 10
           tier 1 0-10: 10
         row 20-40: empty
         row 40-60: 20
           tier 1 40-45: 5
           tier 0 45-50: 5
           tier 0 50-55: 5
           tier 0 55-60: 5",
    );
}

#[test]
fn the_finer_tier_goes_on_where_the_points_of_the_coarser_one_end_too_early() {
    // tier 0 starts at 60, but the first time that it has is the end of its first point
    let (fine, coarse) = (steady(30, 60, 120, 1.0), steady(60, 0, 60, 1.0));
    check(
        explain(TimeGrouping::Sum, "", (2, 60), &[fine, coarse]),
        "row 0-60: 60
           tier 1 0-60: 60
         row 60-120: 60
           tier 0 60-90: 30
           tier 0 90-120: 30",
    );
}

#[test]
fn a_finer_point_that_starts_in_a_used_coarse_one_has_only_the_rest() {
    // such tiers are left when the configuration of their intervals changes
    let (fine, coarse) = (steady(7, 0, 56, 1.0), steady(10, 0, 50, 1.0));
    check(
        explain(TimeGrouping::Sum, "", (1, 56), &[fine, coarse]),
        "row 0-56: 56
           tier 1 0-10: 10
           tier 1 10-20: 10
           tier 1 20-30: 10
           tier 1 30-40: 10
           tier 0 40-42: 2
           tier 0 42-49: 7
           tier 0 49-56: 7",
    );
}

#[test]
fn a_part_of_one_point_is_joined_with_the_parts_on_both_sides() {
    // the point of tier 1 is wider than its interval: it replaces 80-100, and is cut where tier 0 starts
    let tiers = [
        steady(10, 100, 140, 1.0),
        tier(10, &[(80, 120, 1.0)]),
        steady(20, 0, 100, 1.0),
    ];
    check(
        explain(TimeGrouping::Sum, "", (1, 140), &tiers),
        "row 0-140: 140
           tier 2 0-20: 20
           tier 2 20-40: 20
           tier 2 40-60: 20
           tier 2 60-80: 20
           tier 1 80-100: 20
           tier 0 100-110: 10
           tier 0 110-120: 10
           tier 0 120-130: 10
           tier 0 130-140: 10",
    );
}

#[test]
fn a_gap_before_a_switch_is_not_filled() {
    let fine = tier(5, &[(45, 50, 1.0), (50, 55, 1.0), (55, 60, 1.0)]);
    let coarse = tier(10, &[(0, 10, 1.0), (10, 20, 2.0)]);
    check(
        explain(TimeGrouping::Max, "", (6, 10), &[fine, coarse]),
        "row 0-10: 1
           tier 1 0-10: 1
         row 10-20: 2
           tier 1 10-20: 2
         row 20-30: empty
         row 30-40: empty
         row 40-50: 1
           tier 0 45-50: 1
         row 50-60: 1
           tier 0 50-55: 1
           tier 0 55-60: 1",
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
    // up to a hundred times, then the row ends without what follows
    let after = |repeated: usize| {
        let mut points = vec![(0, 5, 1.0); 1 + repeated];
        points.push((5, 10, 7.0));
        explain(TimeGrouping::Max, "", (1, 10), &[tier(5, &points)])
    };
    assert!(after(99).starts_with("row 0-10: 7\n"), "{}", after(99));
    assert!(after(100).starts_with("row 0-10: 1\n"), "{}", after(100));
    // and one that never ends does not keep the query
    let mut endless = vec![(0, 5, 1.0); 500];
    endless.push((95, 100, 1.0));
    let text = explain(TimeGrouping::Average, "", (3, 10), &[tier(5, &endless)]);
    assert_eq!(text.lines().filter(|l| l.starts_with("row")).count(), 3);
}

#[test]
fn smoothing_goes_on_for_eleven_rows_after_the_last_point() {
    let text = explain(TimeGrouping::Ses, "", (40, 10), &[steady(10, 0, 20, 1.0)]);
    let has_value = |line: &&str| line.starts_with("row") && !line.ends_with("empty");
    assert_eq!(text.lines().filter(has_value).count(), 2 + 11, "{text}");
}
