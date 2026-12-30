// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::{SystemTime, UNIX_EPOCH};

use nd_base::Seconds;
use nd_storage::{Priority, Retention};

use crate::{Chart, Dimension};

impl Dimension {
    /// Over all tiers.
    pub fn retention(&self) -> Option<Retention> {
        self.retention_at(clock())
    }

    fn retention_at(&self, clock: Seconds) -> Option<Retention> {
        self.metrics
            .iter()
            .filter_map(|metric| metric.retention_at(clock))
            .reduce(cover)
    }

    /// Whether tier 0 has a sample that ends after `time`. The storage is asked, because a sample that it refused moves the
    /// clocks of the collection too.
    pub(crate) fn stores_after(&self, time: Seconds) -> bool {
        let stored = self.metrics.first().and_then(|metric| metric.retention());
        stored.is_some_and(|has| has.last > time)
    }
}

impl Chart {
    /// The end of the last stored sample from `after` to `until`, in tier 0. It is looked for from the end, in longer and
    /// longer steps, so that no more is read than about twice what lies after it.
    pub fn last_sample(&self, after: Seconds, until: Seconds) -> Option<Seconds> {
        let dimensions = self.dimensions();
        let mut step = Seconds::from(self.update_every()).saturating_mul(64);
        let mut to = until;
        while to >= after {
            let from = to.saturating_sub(step).max(after);
            let last = dimensions
                .iter()
                .filter_map(|dimension| {
                    let mut points = dimension.metrics.first()?.query(from, to, Priority::Normal);
                    std::iter::from_fn(|| points.next())
                        .filter(|point| !point.sum.is_nan() && point.end_time <= until)
                        .map(|point| point.end_time)
                        .last()
                })
                .max();
            if last.is_some() {
                return last;
            }
            to = from - 1;
            step = step.saturating_mul(2);
        }
        None
    }

    /// What can be queried: over all dimensions, of one tier or of all. For a chart that is collected it ends with the
    /// last update, which the engines may not show yet. `now` only limits the answer, and callers give any time there.
    pub fn retention(&self, tier: Option<usize>, now: Seconds) -> Option<Retention> {
        // The engines need the real time. One reading for all metrics: lists of thousands of charts are asked for.
        let clock = clock();
        let stored = self
            .dimensions()
            .iter()
            .filter_map(|dimension| match tier {
                Some(tier) => dimension.metrics.get(tier)?.retention_at(clock),
                None => dimension.retention_at(clock),
            })
            .reduce(cover);
        let last = match self.last_updated() {
            0 => stored?.last,
            updated => updated,
        }
        .min(now);
        let first = stored
            .map(|stored| stored.first)
            .filter(|first| *first < last)
            .unwrap_or_else(|| last.saturating_sub(self.update_every().into()));
        Some(Retention { first, last })
    }
}

/// The system's time, in seconds: what a metric is asked with.
fn clock() -> Seconds {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as Seconds)
}

fn cover(a: Retention, b: Retention) -> Retention {
    Retention {
        first: a.first.min(b.first),
        last: a.last.max(b.last),
    }
}
