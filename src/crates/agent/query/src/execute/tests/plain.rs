// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows straight from the words of the module: each row looks at every point. Of a plan of more parts only the
//! time groupings that count seconds: each second once, by the finest tier that was read for it.

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_storage::{Metric, Priority};
use nd_timegroup::{Aggregator, Point, PointMode, TierFetch, TimeGrouping};

use super::random::Case;
use crate::plan::PlanEntry;
use crate::{Options, Plan};

pub(super) struct Plain<'c> {
    case: &'c Case,
    points: Vec<Known>,
    mode: PointMode,
    /// The largest value, which the errors of rounding are measured by.
    pub largest: f64,
}

/// A point, or what a finer tier leaves of it.
struct Known {
    stored: StoragePoint,
    tier: usize,
    /// What the query takes of it.
    worth: f64,
}

#[derive(Debug)]
pub(super) struct Row {
    pub value: Option<f64>,
    pub anomaly_rate: f64,
    pub reset: bool,
    /// The samples of the points that no row had before.
    pub counted: u64,
}

impl Known {
    /// Only the seconds after `from` up to `to`, and as much of a total. A sum or a question has nothing else.
    fn leave(&mut self, total: bool, from: Seconds, to: Seconds) {
        let stored = &mut self.stored;
        let whole = stored.end_time - stored.start_time;
        stored.start_time = stored.start_time.max(from);
        stored.end_time = stored.end_time.min(to);
        if total {
            self.worth *= (stored.end_time - stored.start_time) as f64 / whole as f64;
        }
    }
}

impl<'c> Plain<'c> {
    /// None for a storage that does not advance, and for more parts if points overlap or the grouping does not count seconds.
    pub fn new(case: &'c Case, plan: &Plan) -> Option<Self> {
        let anomaly_bit = case.options.contains(Options::ANOMALY_BIT);
        let mode = case.grouping.point_mode();
        let mut plain = Self {
            case,
            points: Vec::new(),
            mode: if anomaly_bit { PointMode::Hold } else { mode },
            largest: 100.0,
        };
        let counts_seconds = plain.mode == PointMode::Total
            || matches!(
                case.grouping,
                TimeGrouping::PercentageOfTime | TimeGrouping::NumberOfFlaps
            );
        let parts = plan.entries().len();
        // a part between two others that has no time of its own may answer the last point of the one before
        let is_moment = |part: &PlanEntry| part.after == part.before;
        let moments = plan.entries().iter().skip(1).any(is_moment);
        if parts == 0 || moments || (parts > 1 && !counts_seconds) {
            return None;
        }
        let mut reached = false;
        for (i, part) in plan.entries().iter().enumerate() {
            let (after, before) = plan.expanded(i, &case.tiers())?;
            let (metric, _) = case.metrics[part.tier].as_ref()?;
            let mut cursor = metric.query(after, before, Priority::Normal);
            let points: Vec<StoragePoint> = std::iter::from_fn(|| cursor.next()).collect();
            let joined = parts > 1;
            if !points.is_sorted_by(|a, b| {
                a.end_time < b.end_time && !(joined && b.start_time < a.end_time)
            }) {
                return None;
            }
            // the first point that reaches the end of the part is its last
            let ends = plan
                .entries()
                .get(i + 1)
                .map(|next| next.after.min(part.before));
            let last = ends.and_then(|ends| points.iter().position(|p| p.end_time >= ends));
            let points = &points[..last.map_or(points.len(), |last| last + 1)];
            plain.join(part.tier, points, reached);
            reached = last.is_some();
        }
        let values = plain.points.iter().map(|point| point.worth.abs());
        plain.largest = values.fold(plain.largest, f64::max);
        Some(plain)
    }

    /// The seconds of a finer tier are its own from its first point on, but only a coarse point that `reached` the end
    /// of its part makes room.
    fn join(&mut self, tier: usize, points: &[StoragePoint], reached: bool) {
        let total = self.mode == PointMode::Total;
        let last = self.points.pop_if(|_| reached);
        let had = self.points.last().map_or(0, |p| p.stored.end_time);
        let mut points: Vec<Known> = points
            .iter()
            .skip_while(|point| point.end_time <= had)
            .map(|stored| Known {
                stored: *stored,
                tier,
                worth: self.worth(stored),
            })
            .collect();
        if let Some(first) = points.first_mut() {
            first.leave(total, had, first.stored.end_time);
        }
        if let Some(mut last) = last {
            let until = points.first().map_or(Seconds::MAX, |p| p.stored.start_time);
            if last.stored.start_time < until {
                last.leave(total, last.stored.start_time, until);
                self.points.push(last);
            }
        }
        self.points.append(&mut points);
    }

    /// Smoothing stops some rows after the last point.
    pub fn rows(&self) -> usize {
        let window = &self.case.window;
        let last = self.points.last().map_or(0, |point| point.stored.end_time);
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
        let mut previous: Option<&Known> = None;
        for known in &self.points {
            let (point, worth) = (&known.stored, known.worth);
            let before = previous.replace(known);
            // the first point that reaches the end of the row closes it
            if before.is_some_and(|before| before.stored.end_time >= end) {
                break;
            }
            if point.end_time <= start || point.start_time >= end {
                continue;
            }
            let width = (point.end_time - point.start_time) as f64;
            let closes = point.end_time >= end;
            let given = row > 0
                && point
                    .start_time
                    .max(before.map_or(0, |p| p.stored.end_time))
                    < start;
            let line = before.filter(|p| {
                width > 1.0 && p.stored.end_time == point.start_time && p.worth.is_finite()
            });
            let value = match self.mode {
                PointMode::Total => Some(
                    worth * (point.end_time.min(end) - point.start_time.max(start)) as f64 / width,
                ),
                PointMode::Linear if closes && line.is_some() => line.map(|before| {
                    let from = before.worth;
                    from + (worth - from) * (1.0 - (point.end_time - end) as f64 / width)
                }),
                _ if closes || condition || !given => Some(worth),
                // the row before had the line to this point; nothing is after the newest sample
                _ => self.is_newest(known).then_some(worth),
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
            let evidence = match known.tier {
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

    fn is_newest(&self, point: &Known) -> bool {
        let kept = self.case.metrics[0]
            .as_ref()
            .and_then(|(metric, _)| metric.retention());
        point.tier == 0 && kept.is_some_and(|kept| point.stored.end_time >= kept.last)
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
