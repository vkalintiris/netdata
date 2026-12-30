// SPDX-License-Identifier: GPL-3.0-or-later
//! The storage engine that keeps samples only in memory, for the database modes `ram`, `alloc` and `none`.
//!
//! Every metric has one ring of packed samples behind one lock. The collector holds it to store a sample, and a reader
//! only while it copies what it needs, so a query never sees a ring that changes under it.

#![forbid(unsafe_code)]

mod cursor;
mod ring;

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use nd_base::{DbMode, Seconds};
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Sample, Tier, TierStatistics,
};
use parking_lot::{Mutex, RwLock};
use uuid::Uuid;

use crate::{cursor::MemCursor, ring::Ring};
pub use ring::RingCopy;

/// The most samples a ring keeps: a year of seconds.
const ENTRIES_MAX: i64 = 86_400 * 365;
/// The fewest samples a ring keeps, and all that it keeps in the mode `none`.
const ENTRIES_MIN: i64 = 5;
/// Mode `ram` fills whole memory pages with samples of 4 bytes.
const ENTRIES_PER_PAGE: i64 = 4096 / 4;

/// The database modes of this engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMode {
    None,
    Ram,
    Alloc,
}

impl MemoryMode {
    /// How many samples a metric keeps when `requested` are wanted. Charts and hosts report this number.
    pub fn ring_entries(self, requested: i64) -> u32 {
        let entries = requested.clamp(ENTRIES_MIN, ENTRIES_MAX);
        let entries = match self {
            Self::None => ENTRIES_MIN,
            Self::Alloc => entries,
            Self::Ram => (entries + ENTRIES_PER_PAGE - 1) / ENTRIES_PER_PAGE * ENTRIES_PER_PAGE,
        };
        // far below the limit of the type
        entries as u32
    }
}

type Index = RwLock<HashMap<Uuid, Weak<Series>>>;

/// The engine: one tier for any number of hosts.
pub struct MemTier {
    mode: MemoryMode,
    /// The configured history and update every of the daemon, for [`Tier::statistics`].
    history: Seconds,
    index: Arc<Index>,
}

impl MemTier {
    /// `history_entries` and `update_every` are those of the daemon's configuration.
    pub fn new(mode: MemoryMode, history_entries: u32, update_every: u32) -> Self {
        Self {
            mode,
            history: Seconds::from(history_entries) * Seconds::from(update_every),
            index: Arc::default(),
        }
    }

    fn find(&self, id: &Uuid) -> Option<Arc<Series>> {
        self.index.read().get(id).and_then(Weak::upgrade)
    }

    /// Copies the samples of a metric from `after` to `before`, both included, with its interval and the counter before
    /// the first one. Without `with_samples` it only says what the ring has. None when the metric is unknown, the
    /// interval is inverted, or the ring is empty.
    pub fn copy_ring(
        &self,
        id: &Uuid,
        after: Seconds,
        before: Seconds,
        with_samples: bool,
    ) -> Option<RingCopy> {
        self.find(id)?.ring.lock().copy(after, before, with_samples)
    }
}

impl Tier for MemTier {
    fn mode(&self) -> DbMode {
        match self.mode {
            MemoryMode::None => DbMode::None,
            MemoryMode::Ram => DbMode::Ram,
            MemoryMode::Alloc => DbMode::Alloc,
        }
    }

    fn metric(&self, id: &Uuid) -> Option<Arc<dyn Metric>> {
        let series = self.find(id)?;
        Some(Arc::new(MemMetric(series)))
    }

    fn metric_or_create(&self, id: &Uuid, update_every: u32, entries: u32) -> Arc<dyn Metric> {
        let entries = self.mode.ring_entries(i64::from(entries));
        let series = Arc::new(Series {
            id: *id,
            ring: Mutex::new(Ring::new(entries, update_every)),
            index: Arc::clone(&self.index),
        });
        self.index.write().insert(*id, Arc::downgrade(&series));
        Arc::new(MemMetric(series))
    }

    fn retention(&self, id: &Uuid) -> Option<Retention> {
        self.find(id)?.ring.lock().retention()
    }

    /// Nothing outlives a metric here.
    fn delete_retention(&self, _id: &Uuid) {}

    fn group(&self, _seed: u64) -> Arc<dyn MetricGroup> {
        Arc::new(MemGroup)
    }

    /// Like C, this engine does not count its metrics and samples, and says that its retention starts one configured
    /// history ago.
    fn statistics(&self) -> TierStatistics {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs() as Seconds);
        TierStatistics {
            first_time: Some(now - self.history),
            ..TierStatistics::default()
        }
    }
}

/// Metrics of a chart are not stored together here.
struct MemGroup;

impl MetricGroup for MemGroup {}

/// A registered metric. Its handles and its collector own it.
struct Series {
    id: Uuid,
    ring: Mutex<Ring>,
    index: Arc<Index>,
}

impl Drop for Series {
    fn drop(&mut self) {
        let mut index = self.index.write();
        // a newer metric may have taken the id
        if index.get(&self.id).is_some_and(|m| m.strong_count() == 0) {
            index.remove(&self.id);
        }
    }
}

struct MemMetric(Arc<Series>);

impl Metric for MemMetric {
    fn id(&self) -> Uuid {
        self.0.id
    }

    fn retention(&self) -> Option<Retention> {
        self.0.ring.lock().retention()
    }

    fn update_every(&self) -> u32 {
        self.0.ring.lock().update_every()
    }

    fn collect(&self, update_every: u32, _group: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        {
            let mut ring = self.0.ring.lock();
            // a dimension that is collected again goes on after its own last sample, unless the interval changed
            if ring.update_every() != update_every.max(1) {
                ring.set_update_every(update_every);
            }
        }
        Box::new(MemCollector {
            series: Arc::clone(&self.0),
        })
    }

    fn query(&self, after: Seconds, before: Seconds, _priority: Priority) -> Box<dyn Cursor> {
        let (window, update_every) = {
            let ring = self.0.ring.lock();
            (ring.window(after, before), ring.update_every())
        };
        Box::new(MemCursor::new(window, after, before, update_every))
    }

    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

struct MemCollector {
    series: Arc<Series>,
}

impl Collector for MemCollector {
    fn store(&mut self, sample: Sample) {
        // the seconds of any u64 of microseconds fit
        let at = (sample.end_time / 1_000_000) as Seconds;
        self.series.ring.lock().store(at, sample.sum, sample.flags);
    }

    fn restart_at(&mut self, time: Seconds) {
        let mut ring = self.series.ring.lock();
        // its samples have no times of their own, so it cannot have later ones before earlier ones
        if ring.retention().is_some_and(|has| has.last >= time) {
            ring.flush();
        }
    }

    fn flush(&mut self) {
        self.series.ring.lock().flush();
    }

    fn set_update_every(&mut self, update_every: u32) {
        self.series.ring.lock().set_update_every(update_every);
    }

    fn finish(self: Box<Self>) -> bool {
        !self.series.ring.lock().is_empty()
    }
}
