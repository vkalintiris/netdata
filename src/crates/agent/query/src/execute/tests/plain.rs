// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows of a plan of one part, straight from the words of the module: each row looks at every point.

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_storage::{Metric, Priority};
use nd_timegroup::{Aggregator, Point, PointMode, TierFetch, TimeGrouping};

use super::random::Case;
use crate::{Options, Plan};

pub(super) struct Plain<'c> {
    case: &'c Case,
    points: Vec<StoragePoint>,
    tier: usize,
    mode: PointMode,
    /// The largest value, which the errors of rounding are measured by.
    pub largest: f64,
}

#[derive(Debug)]
pub(super) struct Row {
    pub value: Option<f64>,
    pub anomaly_rate: f64,
    pub reset: bool,
    /// The samples of the points that no row had before.
    pub counted: u64,
}

impl<'c> Plain<'c> {
    /// None for a plan of more parts and for a storage that does not advance.
    pub fn new(case: &'c Case, plan: &Plan) -> Option<Self> {
        let [part] = plan.entries() else { return None };
        let (metric, interval) = case.metrics[part.tier].as_ref()?;
        let interval = Seconds::from(*interval);
        // five points more than the plan, as a line needs the one before
        let first = part.after - if part.tier == 0 { 0 } else { 5 * interval };
        let mut cursor = metric.query(first, part.before + 5 * interval, Priority::Normal);
        let points: Vec<StoragePoint> = std::iter::from_fn(|| cursor.next()).collect();
        if !points.is_sorted_by(|a, b| a.end_time < b.end_time) {
            return None;
        }
        let anomaly_bit = case.options.contains(Options::ANOMALY_BIT);
        let mode = case.grouping.point_mode();
        let mut plain = Self {
            case,
            points,
            tier: part.tier,
            mode: if anomaly_bit { PointMode::Hold } else { mode },
            largest: 1.0,
        };
        let values = plain.points.iter().map(|point| plain.worth(point).abs());
        plain.largest = values.fold(100.0, f64::max);
        Some(plain)
    }

    /// Smoothing stops some rows after the last point.
    pub fn rows(&self) -> usize {
        let window = &self.case.window;
        let last = self.points.last().map_or(0, |point| point.end_time);
        let smooth = matches!(self.case.grouping, TimeGrouping::Ses | TimeGrouping::Des);
        (0..window.points)
            .take_while(|&row| !smooth || window.row_time(row) - window.update_every < last)
            .count()
    }

    /// What the query takes of a point.
    fn worth(&self, point: &StoragePoint) -> f64 {
        let absolute = self.case.options.contains(Options::ABSOLUTE);
        let sign = |value: f64| if absolute { value.abs() } else { value };
        let count = f64::from(point.count);
        if !point.sum.is_finite() {
            return f64::NAN;
        }
        if self.case.options.contains(Options::ANOMALY_BIT) {
            return f64::from(point.anomaly_count) * 100.0 / count;
        }
        let (min, max) = (sign(point.min), sign(point.max));
        match self.case.grouping.tier_fetch() {
            TierFetch::Average => sign(point.sum) / count,
            TierFetch::Min => min.min(max),
            TierFetch::Max => max.max(min),
            TierFetch::Sum if self.case.stored_as_rate => {
                sign(point.sum) / count * (point.end_time - point.start_time) as f64
            }
            TierFetch::Sum => sign(point.sum),
        }
    }

    pub fn row(&self, row: usize, aggregator: &mut Aggregator) -> Row {
        let window = &self.case.window;
        let condition = self.case.grouping.is_condition();
        let end = window.row_time(row);
        let start = end - window.update_every;
        // seconds before the window are not in a question
        let mut covered = if condition && window.points == 1 {
            start.max(window.after)
        } else {
            start
        };
        let mut missing = end - covered;
        let (mut samples, mut anomalous, mut reset, mut counted) = (0, 0, false, 0);
        let mut previous: Option<&StoragePoint> = None;
        for point in &self.points {
            let before = previous.replace(point);
            // the first point that reaches the end of the row closes it
            if before.is_some_and(|before| before.end_time >= end) {
                break;
            }
            if point.end_time <= start || point.start_time >= end {
                continue;
            }
            let worth = self.worth(point);
            let width = (point.end_time - point.start_time) as f64;
            let closes = point.end_time >= end;
            let given = row > 0 && point.start_time.max(before.map_or(0, |p| p.end_time)) < start;
            let line = before.filter(|p| {
                width > 1.0 && p.end_time == point.start_time && self.worth(p).is_finite()
            });
            let value = match self.mode {
                PointMode::Total => Some(
                    worth * (point.end_time.min(end) - point.start_time.max(start)) as f64 / width,
                ),
                PointMode::Linear if closes && line.is_some() => line.map(|before| {
                    let from = self.worth(before);
                    from + (worth - from) * (1.0 - (point.end_time - end) as f64 / width)
                }),
                _ if closes || condition || !given => Some(worth),
                // the row before had the line to this point; nothing is after the newest sample
                _ => self.is_newest(point).then_some(worth),
            };
            let value = value.filter(|value| value.is_finite());
            if let Some(value) = value {
                counted += if given { 0 } else { u64::from(point.count) };
                let duration = (point.end_time.min(end) - point.start_time.max(covered)).max(0);
                covered = covered.max(point.end_time.min(end));
                missing -= duration;
                aggregator.add_point(&self.delivery(point, value, duration, !given));
            }
            let ends = point.end_time <= end;
            // a sample is evidence where it ends, also when only the row before had a value of it
            let evidence = match self.tier {
                0 => ends && worth.is_finite(),
                _ => value.is_some(),
            };
            if evidence {
                samples += point.count;
                anomalous += point.anomaly_count;
                reset |= ends && point.flags.contains(SnFlags::RESET);
            }
        }
        if aggregator.wants_gaps() && missing > 0 {
            aggregator.add_point(&Point::gap(missing, 1, true));
        }
        Row {
            value: aggregator.flush(),
            anomaly_rate: f64::from(anomalous) * 100.0 / f64::from(samples.max(1)),
            reset,
            counted,
        }
    }

    fn is_newest(&self, point: &StoragePoint) -> bool {
        let kept = self.case.metrics[0]
            .as_ref()
            .and_then(|(metric, _)| metric.retention());
        self.tier == 0 && kept.is_some_and(|kept| point.end_time >= kept.last)
    }

    fn delivery(&self, point: &StoragePoint, value: f64, duration: Seconds, first: bool) -> Point {
        let absolute = self.case.options.contains(Options::ABSOLUTE);
        let (mut sum, mut min, mut max) = (point.sum, point.min, point.max);
        if absolute {
            (sum, min, max) = (
                sum.abs(),
                min.abs().min(max.abs()),
                min.abs().max(max.abs()),
            );
        }
        let anomaly_bit = self.case.options.contains(Options::ANOMALY_BIT);
        let count = if anomaly_bit { 1 } else { point.count as usize };
        Point {
            value,
            sum,
            min,
            max,
            count,
            duration,
            samples: 1,
            is_gap: false,
            first,
        }
    }
}
