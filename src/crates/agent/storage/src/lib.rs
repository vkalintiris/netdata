// SPDX-License-Identifier: GPL-3.0-or-later
//! What a storage engine offers. One [`Tier`] keeps samples at one resolution, for one host or many. The engines are
//! `nd-dbengine` and the memory engine; collection, queries, contexts and retention use only these traits.
//!
//! Readers that need the pages of a metric over several tiers, as PromQL does, are methods of the engines themselves:
//! one plan must cover all tiers under one lock. They reach the engine by casting [`Tier`] to [`Any`].
//!
//! Releasing is dropping: a metric stays registered while someone holds it, and dropping a [`Collector`] without
//! [`Collector::finish`] stores what it has.

#![forbid(unsafe_code)]

use std::{any::Any, sync::Arc};

use nd_base::{DbMode, Microseconds, Seconds, SnFlags, StoragePoint};
use uuid::Uuid;

/// The first and last second that have data. An engine never returns an empty or inverted range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub first: Seconds,
    pub last: Seconds,
}

/// How urgent a query is, most urgent first. The order is that of the C daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Internal,
    QueryPreparation,
    High,
    Normal,
    /// Runs in the calling thread for the first extent, then as `Normal`.
    SynchronousFirst,
    Low,
    BestEffort,
    /// Runs in the calling thread.
    Synchronous,
}

/// Totals of a tier, for retention reports and self-monitoring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierStatistics {
    pub metrics: u64,
    pub samples: u64,
    pub collected_metrics: u64,
    pub disk_used: u64,
    /// Zero when the size is not limited.
    pub disk_max: u64,
    /// What the file system of the tier can still take.
    pub disk_free: u64,
    /// The configured limit in time, if any.
    pub max_retention: Option<Seconds>,
    pub first_time: Option<Seconds>,
}

pub trait Tier: Any + Send + Sync {
    fn mode(&self) -> DbMode;
    fn metric(&self, id: &Uuid) -> Option<Arc<dyn Metric>>;
    /// For a dimension that is being created. `entries` is how many samples a memory engine keeps; others ignore it. A
    /// memory engine always starts empty, also when readers still hold an older metric with this id.
    fn metric_or_create(&self, id: &Uuid, update_every: u32, entries: u32) -> Arc<dyn Metric>;
    /// Without registering the metric.
    fn retention(&self, id: &Uuid) -> Option<Retention>;
    /// Forgets the retention of a metric. Its samples on disk are dropped by rotation.
    fn delete_retention(&self, id: &Uuid);
    /// The group for the metrics of one chart: they are filled in step and stored together. Equal seeds give the
    /// same phase after a restart.
    fn group(&self, seed: u64) -> Arc<dyn MetricGroup>;
    fn statistics(&self) -> TierStatistics;
}

/// Opaque to callers: it is given back to the engine that made it.
pub trait MetricGroup: Any + Send + Sync {}

pub trait Metric: Send + Sync {
    fn id(&self) -> Uuid;
    fn retention(&self) -> Option<Retention>;
    /// As [`retention`](Self::retention), with a reading of the clock that the caller made: whoever asks many metrics
    /// reads it once. Engines that do not look at the clock need not implement it.
    fn retention_at(&self, _clock: Seconds) -> Option<Retention> {
        self.retention()
    }
    fn update_every(&self) -> u32;
    /// Starts collection. A metric has one collector at a time.
    fn collect(&self, update_every: u32, group: &Arc<dyn MetricGroup>) -> Box<dyn Collector>;
    /// Starts reading both ends included. It may load ahead, and does not wait.
    fn query(&self, after: Seconds, before: Seconds, priority: Priority) -> Box<dyn Cursor>;
    /// Seconds until the page being collected is full, if the engine has pages. It does not wait for the collector.
    fn page_time_to_close(&self) -> Option<Seconds>;
}

/// A value to store. Tier 0 uses only `sum`, with a count of 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub end_time: Microseconds,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    pub count: u32,
    pub anomaly_count: u32,
    /// When the only source in them is [`SnFlags::COUNTER_SOURCE`] the sample is the rate of a counter, and the engine
    /// keeps the counter too.
    pub flags: SnFlags,
}

impl Sample {
    /// One collected value, for tier 0. NAN is a gap.
    #[inline]
    pub fn single(end: Seconds, value: f64, flags: SnFlags) -> Self {
        Self {
            end_time: Microseconds::try_from(end)
                .unwrap_or(0)
                .saturating_mul(1_000_000),
            sum: value,
            min: value,
            max: value,
            count: 1,
            anomaly_count: 0,
            flags,
        }
    }
}

/// An engine without pages forgets all samples of the metric on [`flush`](Self::flush), on
/// [`set_update_every`](Self::set_update_every), and when [`Metric::collect`] gets another interval than before.
pub trait Collector: Send {
    /// A sample that does not end after the last one is ignored.
    fn store(&mut self, sample: Sample);
    /// The clock was set back: the next samples end at `time` or later, and are stored although there may be later ones.
    /// An engine never decides this by itself for samples that it was given, because all tiers of a chart must start
    /// again together. What is stored keeps its times; an engine without pages forgets it when it is not before `time`.
    fn restart_at(&mut self, time: Seconds);
    /// Closes the page in memory; the next sample starts a new one.
    fn flush(&mut self);
    fn set_update_every(&mut self, update_every: u32);
    /// Ends collection. True when the metric still has samples, so its identity must be kept.
    fn finish(self: Box<Self>) -> bool;
}

/// Points in time order. A gap is [`StoragePoint::GAP`] with its times: no sum, but a count of 1. A count of zero means
/// that there is no point at all, and a cursor never returns it.
pub trait Cursor: Send {
    fn next(&mut self) -> Option<StoragePoint>;
    /// Writes points to the front of `out` and returns how many; zero means the end. Engines override it to avoid one
    /// virtual call per point.
    fn next_batch(&mut self, out: &mut [StoragePoint]) -> usize {
        let mut count = 0;
        for slot in out {
            match self.next() {
                Some(point) => *slot = point,
                None => break,
            }
            count += 1;
        }
        count
    }
    /// Moves the end of the query to where the engine can stop without reading another page, and returns it. May wait.
    fn extend_to_optimal_before(&mut self) -> Seconds;
}
