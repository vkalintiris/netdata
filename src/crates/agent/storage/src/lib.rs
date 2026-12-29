// SPDX-License-Identifier: GPL-3.0-or-later
//! What a storage engine offers. One [`Tier`] keeps the samples of all hosts at one resolution. The engines are
//! `nd-dbengine` and the memory engine; collection, queries, contexts and retention use only these traits.
//!
//! Releasing is dropping: a metric stays registered while someone holds it, and dropping a [`Collector`] without
//! [`Collector::finish`] stores what it has.

use std::sync::Arc;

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
    pub first_time: Option<Seconds>,
}

pub trait Tier: Send + Sync {
    fn mode(&self) -> DbMode;
    fn metric(&self, id: &Uuid) -> Option<Arc<dyn Metric>>;
    fn metric_or_create(&self, id: &Uuid, update_every: u32) -> Arc<dyn Metric>;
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
pub trait MetricGroup: Send + Sync + std::any::Any {}

pub trait Metric: Send + Sync {
    fn id(&self) -> Uuid;
    fn retention(&self) -> Option<Retention>;
    fn update_every(&self) -> u32;
    /// Starts collection. A metric has one collector at a time.
    fn collect(&self, update_every: u32, group: &Arc<dyn MetricGroup>) -> Box<dyn Collector>;
    /// Starts reading both ends included. It may load ahead, and does not wait.
    fn query(&self, after: Seconds, before: Seconds, priority: Priority) -> Box<dyn Cursor>;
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
    /// With [`SnFlags::COUNTER_SOURCE`] the sample is the rate of a counter, and the engine keeps the counter too.
    pub flags: SnFlags,
}

pub trait Collector: Send {
    fn store(&mut self, sample: Sample);
    /// Closes the page in memory; the next sample starts a new one.
    fn flush(&mut self);
    fn set_update_every(&mut self, update_every: u32);
    /// Seconds until the page in memory is full, if the engine has pages.
    fn page_time_to_close(&self) -> Option<Seconds>;
    /// Ends collection. True when the metric still has samples, so its identity must be kept.
    fn finish(self: Box<Self>) -> bool;
}

/// Points in time order. Gaps inside the retention come as points with a count of zero.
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
    /// The end of the query, moved to where the engine can stop without reading another page.
    fn optimal_before(&self) -> Seconds;
}
