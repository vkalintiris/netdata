// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Seconds, SnFlags, StorageNumber, StoragePoint};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use uuid::Uuid;

/// A metric that has these points, in the order of time. It is only read.
pub fn stored(update_every: u32, points: Vec<StoragePoint>) -> Arc<dyn Metric> {
    Arc::new(Stored {
        update_every,
        points: points.into(),
    })
}

struct Stored {
    update_every: u32,
    points: Arc<[StoragePoint]>,
}

struct StoredCursor {
    points: Arc<[StoragePoint]>,
    next: usize,
    before: Seconds,
}

impl Cursor for StoredCursor {
    fn next(&mut self) -> Option<StoragePoint> {
        let point = self.points.get(self.next).copied()?;
        if point.start_time >= self.before {
            return None;
        }
        self.next += 1;
        Some(point)
    }

    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.before
    }
}

impl Metric for Stored {
    fn id(&self) -> Uuid {
        Uuid::nil()
    }

    fn retention(&self) -> Option<Retention> {
        Some(Retention {
            first: self.points.first()?.end_time,
            last: self.points.last()?.end_time,
        })
    }

    fn update_every(&self) -> u32 {
        self.update_every
    }

    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        unreachable!("this metric is only read")
    }

    fn query(&self, after: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        Box::new(StoredCursor {
            points: self.points.clone(),
            next: self.points.partition_point(|p| p.end_time < after),
            before,
        })
    }

    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

/// A point of one sample. `None` is a gap.
pub fn point(start: Seconds, end: Seconds, value: Option<f64>) -> StoragePoint {
    let value = value.unwrap_or(f64::NAN);
    StoragePoint {
        start_time: start,
        end_time: end,
        sum: value,
        min: value,
        max: value,
        ..StoragePoint::GAP
    }
}

/// What was collected at one time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Measured {
    pub at: Seconds,
    /// `None` is a gap.
    pub value: Option<f64>,
    pub is_anomalous: bool,
    /// A counter began again here.
    pub is_reset: bool,
}

/// The three tiers that the engine on disk makes of these samples: each of them, then those of 10 and of 60 intervals
/// together. A coarse point gets to its tier some time after it is full, so the last ones end at `published`.
pub fn tiers(
    update_every: u32,
    samples: &[Measured],
    published: [Seconds; 2],
) -> [Arc<dyn Metric>; 3] {
    let finest = samples.iter().map(|sample| as_kept(update_every, sample));
    let coarse = |factor, published| {
        let width = update_every * factor;
        stored(width, together(width, samples, published))
    };
    [
        stored(update_every, finest.collect()),
        coarse(10, published[0]),
        coarse(60, published[1]),
    ]
}

fn as_kept(update_every: u32, sample: &Measured) -> StoragePoint {
    // not exactly what went in, which some answers of C show
    let value = sample
        .value
        .map(|value| StorageNumber::pack(value, SnFlags::NONE).unpack());
    StoragePoint {
        anomaly_count: u32::from(sample.is_anomalous),
        flags: match sample.is_reset {
            true => SnFlags::RESET,
            false => SnFlags::NONE,
        },
        ..point(sample.at - Seconds::from(update_every), sample.at, value)
    }
}

/// Points of `width` seconds. They do not know of resets.
fn together(width: u32, samples: &[Measured], published: Seconds) -> Vec<StoragePoint> {
    let width = Seconds::from(width);
    let mut points: Vec<StoragePoint> = Vec::new();
    for sample in samples {
        let end = (sample.at + width - 1) / width * width;
        if end > published {
            break;
        }
        if points.last().is_none_or(|last| last.end_time != end) {
            points.push(point(end - width, end, None));
        }
        let (Some(point), Some(value)) = (points.last_mut(), sample.value) else {
            continue;
        };
        if point.sum.is_nan() {
            (point.sum, point.min, point.max) = (value, value, value);
        } else {
            point.sum += value;
            point.min = point.min.min(value);
            point.max = point.max.max(value);
            point.count += 1;
        }
        point.anomaly_count += u32::from(sample.is_anomalous);
    }
    points
}

/// All that a query of the metric gives, which can begin before `after`, and end later than `before`.
pub fn points(metric: &dyn Metric, after: Seconds, before: Seconds) -> Vec<StoragePoint> {
    let mut cursor = metric.query(after, before, Priority::Synchronous);
    std::iter::from_fn(|| cursor.next()).collect()
}

/// The points that end from `first` to `last`: when, and the sum, where `None` is a gap. Engines keep about seven digits, so
/// the sums are rounded to six decimals.
pub fn values(metric: &dyn Metric, first: Seconds, last: Seconds) -> Vec<(Seconds, Option<f64>)> {
    points(metric, first, last)
        .iter()
        .filter(|point| (first..=last).contains(&point.end_time))
        .map(|point| {
            let sum = Some(point.sum).filter(|sum| !sum.is_nan());
            (point.end_time, sum.map(|sum| (sum * 1e6).round() / 1e6))
        })
        .collect()
}
