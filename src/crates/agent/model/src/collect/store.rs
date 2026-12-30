// SPDX-License-Identifier: GPL-3.0-or-later
//! From one point of a dimension to samples in all its tiers.

use std::sync::Arc;

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_storage::{Metric, Priority, Sample};

use super::microseconds;
use crate::{
    Backfill, Chart, DimensionCollection, TierCollection, chart::collectors::tier_update_every,
    points::Points,
};

/// What storing needs to know besides the point, and what it did.
pub(super) struct Storing {
    pub update_every: u32,
    pub backfill: Backfill,
    pub stored: Points,
}

impl Storing {
    pub fn new(chart: &Chart) -> Self {
        Self {
            update_every: chart.update_every(),
            backfill: chart.shared.backfill,
            stored: Points::default(),
        }
    }
    fn count(&mut self, tier: usize) {
        if let Some(count) = self.stored.get_mut(tier) {
            *count += 1;
        }
    }
}

impl DimensionCollection {
    /// Stores a point that ends at `end`. NaN is a gap.
    pub(super) fn store(
        &mut self,
        storing: &mut Storing,
        end: Seconds,
        value: f64,
        flags: SnFlags,
    ) {
        let flags = flags.with(if self.is_counter {
            SnFlags::COUNTER_SOURCE
        } else {
            SnFlags::ORDINARY_SOURCE
        });
        let mut tiers = self.tiers.iter_mut();
        if let Some(collector) = tiers.next().and_then(|tier| tier.collector.as_mut()) {
            collector.store(Sample {
                end_time: microseconds(end),
                sum: value,
                min: value,
                max: value,
                count: 1,
                anomaly_count: 0,
                flags,
            });
            storing.count(0);
        }

        let point = StoragePoint {
            min: value,
            max: value,
            sum: value,
            counter: f64::NAN,
            start_time: end - Seconds::from(storing.update_every),
            end_time: end,
            count: 1,
            anomaly_count: u32::from(!flags.contains(SnFlags::NOT_ANOMALOUS)),
            flags,
        };
        for (index, tier) in (1..).zip(tiers) {
            if !self.backfilled {
                tier.fill_from(&self.dimension.metrics, index, storing, end);
            }
            tier.add(index, storing, point);
        }
        self.backfilled = true;
    }

    /// Gives the higher tiers what the lower ones have and they lack. False when there was nothing to do.
    pub(super) fn backfill(&mut self, storing: &mut Storing, now: Seconds) -> bool {
        if self.backfilled {
            return false;
        }
        let mut any = false;
        for (index, tier) in self.tiers.iter_mut().enumerate().skip(1) {
            any |= tier.fill_from(&self.dimension.metrics, index, storing, now);
        }
        self.backfilled = any;
        any
    }

    /// The collection goes back to `time`, in all tiers. Stores what the higher ones have of windows that end after that of
    /// `time`, each point with the end of its window. A window that `time` is in goes on, because there can be only one
    /// point with its end. Its tier needs no restart: the last point that it stored ends where this window starts, or before.
    pub(super) fn restart_storage(&mut self, storing: &mut Storing, time: Seconds) {
        let mut tiers = self.tiers.iter_mut();
        if let Some(collector) = tiers.next().and_then(|tier| tier.collector.as_mut()) {
            collector.restart_at(time);
        }
        for (index, tier) in (1..).zip(tiers) {
            let every = tier_update_every(storing.update_every, tier.grouping);
            if every.is_some_and(|every| end_of_window(time, every) == tier.next_end_time) {
                continue;
            }
            if tier.store_completed() {
                storing.count(index);
            }
            if tier.next_end_time != 0 && tier.building.end_time != 0 {
                tier.complete();
                if tier.store_completed() {
                    storing.count(index);
                }
            }
            tier.building = StoragePoint::UNSET;
            tier.next_end_time = 0;
            if let Some(collector) = &mut tier.collector {
                collector.restart_at(time);
            }
        }
    }

    pub(super) fn flush(&mut self) {
        for collector in self
            .tiers
            .iter_mut()
            .filter_map(|tier| tier.collector.as_mut())
        {
            collector.flush();
        }
    }
}

impl TierCollection {
    /// The window of the point being built is over.
    fn complete(&mut self) {
        let built = std::mem::replace(&mut self.building, StoragePoint::UNSET);
        match &mut self.completed {
            Some(point) => **point = built,
            None => self.completed = Some(Box::new(built)),
        }
        self.completed_until = self.next_end_time;
    }

    fn add(&mut self, index: usize, storing: &mut Storing, mut point: StoragePoint) {
        let Some(every) = tier_update_every(storing.update_every, self.grouping) else {
            return;
        };
        if is_only_counter(point.flags) {
            make_positive(&mut point);
        }

        // Some time after it was complete, at the turn of this chart. Slow collection can skip the exact second.
        let turn = Seconds::from(self.flush_modulo.max(1));
        if self.completed_until != 0
            && point.start_time - point.start_time.rem_euclid(turn) > self.completed_until
            && self.store_completed()
        {
            storing.count(index);
        }

        if self.next_end_time == 0 {
            self.next_end_time = end_of_window(point.end_time, every);
        }
        if point.start_time >= self.next_end_time {
            if self.store_completed() {
                storing.count(index);
            }
            self.complete();
            self.next_end_time = end_of_window(point.end_time, every);
        }
        merge(&mut self.building, &point);
    }

    /// Fills this tier, the one at `index` in `metrics`, from those below it, up to but without the point that ends at `now`.
    fn fill_from(
        &mut self,
        metrics: &[Arc<dyn Metric>],
        index: usize,
        storing: &mut Storing,
        now: Seconds,
    ) -> bool {
        let Some(every) = tier_update_every(storing.update_every, self.grouping) else {
            return false;
        };
        let Some((lower, [own, ..])) = metrics.split_at_checked(index) else {
            return false;
        };
        let mut latest = own.retention().map_or(0, |has| has.last);
        let wanted = match storing.backfill {
            Backfill::None => false,
            Backfill::New => latest > 0,
            Backfill::Full => true,
        };
        if !wanted || now <= latest || now - latest < Seconds::from(every) {
            return false;
        }
        for metric in lower.iter().rev() {
            let Some(has) = metric.retention().filter(|has| has.last > latest) else {
                continue;
            };
            let after = latest.max(has.first);
            let mut points = metric.query(after, has.last, Priority::SynchronousFirst);
            while let Some(point) = points.next() {
                if point.end_time > latest && point.end_time < now {
                    latest = point.end_time;
                    self.add(index, storing, point);
                }
            }
        }
        true
    }
}

fn end_of_window(time: Seconds, every: u32) -> Seconds {
    let every = Seconds::from(every);
    time - time.rem_euclid(every) + every
}

/// Points of a mix of sources are kept as ordinary ones.
fn is_only_counter(flags: SnFlags) -> bool {
    flags.contains(SnFlags::COUNTER_SOURCE) && !flags.contains(SnFlags::ORDINARY_SOURCE)
}

/// Counter pages keep magnitudes, and the sign as a flag.
fn make_positive(point: &mut StoragePoint) {
    if point.count == 0 || !point.sum.is_finite() {
        return;
    }
    if point.sum.is_sign_negative() {
        point.flags = point.flags.with(SnFlags::NEGATIVE_PRESENTATION);
    }
    let (a, b) = (point.min.abs(), point.max.abs());
    point.sum = point.sum.abs();
    point.min = a.min(b);
    point.max = a.max(b);
}

fn merge(into: &mut StoragePoint, point: &StoragePoint) {
    if into.end_time == 0 {
        into.start_time = point.start_time;
        into.end_time = point.end_time;
    } else {
        into.start_time = into.start_time.min(point.start_time);
        into.end_time = into.end_time.max(point.end_time);
    }
    into.flags = into
        .flags
        .with(point.flags)
        .without(SnFlags::COUNTER_VALUE_VALID);
    if !point.flags.intersects(SnFlags::SOURCE) {
        into.flags = into.flags.with(SnFlags::ORDINARY_SOURCE);
    }
    if !point.sum.is_finite() {
        into.flags = into.flags.with(SnFlags::HAS_GAP);
    } else if into.count == 0 {
        into.sum = point.sum;
        into.min = point.min;
        into.max = point.max;
        into.count = point.count;
        into.anomaly_count = point.anomaly_count;
    } else {
        into.sum += point.sum;
        into.min = into.min.min(point.min);
        into.max = into.max.max(point.max);
        into.count = into.count.checked_add(point.count).unwrap_or_else(|| {
            into.flags = into.flags.with(SnFlags::COUNT_UNKNOWN);
            u32::MAX
        });
        into.anomaly_count = into
            .anomaly_count
            .checked_add(point.anomaly_count)
            .unwrap_or_else(|| {
                into.flags = into.flags.with(SnFlags::ANOMALY_COUNT_UNKNOWN);
                u32::MAX
            });
    }
}
