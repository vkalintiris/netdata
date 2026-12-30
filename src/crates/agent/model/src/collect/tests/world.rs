// SPDX-License-Identifier: GPL-3.0-or-later
//! A chart of a host with an engine that remembers what it was told.

use std::sync::Arc;

use nd_base::{Algorithm, DbMode, Seconds, SnFlags, StoragePoint};
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Sample, Tier, TierStatistics,
};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    testing::{LOCAL, host_spec, settings},
    *,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Stored(Sample),
    Flushed,
    UpdateEvery(u32),
}

/// Dimension, tier and what happened.
pub type Log = Arc<Mutex<Vec<(usize, usize, Event)>>>;

pub struct Group;
impl MetricGroup for Group {}

/// Points as an engine without limits would return them.
pub struct TestMetric {
    id: Uuid,
    place: (usize, usize),
    pub points: Arc<Mutex<Vec<StoragePoint>>>,
    log: Option<Log>,
}

impl Metric for TestMetric {
    fn id(&self) -> Uuid {
        self.id
    }
    fn retention(&self) -> Option<Retention> {
        let points = self.points.lock();
        Some(Retention {
            first: points.first()?.start_time,
            last: points.last()?.end_time,
        })
    }
    fn update_every(&self) -> u32 {
        1
    }
    fn collect(&self, update_every: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        Box::new(TestCollector {
            update_every,
            last: self.retention().map_or(0, |has| has.last),
            place: self.place,
            points: self.points.clone(),
            log: self.log.clone(),
        })
    }
    fn query(&self, after: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        let points = self.points.lock();
        let wanted = points
            .iter()
            .filter(|p| p.end_time >= after && p.end_time <= before);
        Box::new(TestCursor(wanted.copied().collect::<Vec<_>>().into_iter()))
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

struct TestCursor(std::vec::IntoIter<StoragePoint>);
impl Cursor for TestCursor {
    fn next(&mut self) -> Option<StoragePoint> {
        self.0.next()
    }
    fn extend_to_optimal_before(&mut self) -> Seconds {
        0
    }
}

struct TestCollector {
    update_every: u32,
    last: Seconds,
    place: (usize, usize),
    points: Arc<Mutex<Vec<StoragePoint>>>,
    /// Without it, nothing is kept.
    log: Option<Log>,
}

impl TestCollector {
    fn tell(&self, event: Event) {
        if let Some(log) = &self.log {
            log.lock().push((self.place.0, self.place.1, event));
        }
    }
}

impl Collector for TestCollector {
    fn store(&mut self, sample: Sample) {
        if self.log.is_none() {
            std::hint::black_box(sample);
            return;
        }
        let end_time = (sample.end_time / 1_000_000) as i64;
        // as the engines do
        if end_time <= self.last {
            return;
        }
        self.last = end_time;
        self.tell(Event::Stored(sample));
        let anomalous = !sample.flags.contains(SnFlags::NOT_ANOMALOUS) && !sample.sum.is_nan();
        self.points.lock().push(StoragePoint {
            min: sample.min,
            max: sample.max,
            sum: sample.sum,
            counter: f64::NAN,
            start_time: end_time - i64::from(self.update_every),
            end_time,
            count: sample.count.max(1),
            anomaly_count: if self.place.1 == 0 {
                anomalous.into()
            } else {
                sample.anomaly_count
            },
            flags: sample.flags,
        });
    }
    fn restart_at(&mut self, time: Seconds) {
        self.last = self.last.min(time - 1);
    }
    fn flush(&mut self) {
        self.tell(Event::Flushed);
    }
    fn set_update_every(&mut self, update_every: u32) {
        self.update_every = update_every;
        self.tell(Event::UpdateEvery(update_every));
    }
    fn finish(self: Box<Self>) -> bool {
        !self.points.lock().is_empty()
    }
}

struct TestTier {
    tier: usize,
    is_memory: bool,
    /// Of each dimension, in the order of creation.
    points: Mutex<Vec<Arc<Mutex<Vec<StoragePoint>>>>>,
    log: Option<Log>,
}
impl Tier for TestTier {
    fn mode(&self) -> DbMode {
        if self.is_memory {
            DbMode::Alloc
        } else {
            DbMode::DbEngine
        }
    }
    fn metric(&self, _: &Uuid) -> Option<Arc<dyn Metric>> {
        None
    }
    fn metric_or_create(&self, id: &Uuid, _: u32, _: u32) -> Arc<dyn Metric> {
        let mut known = self.points.lock();
        let points: Arc<Mutex<Vec<StoragePoint>>> = Arc::default();
        known.push(points.clone());
        Arc::new(TestMetric {
            id: *id,
            place: (known.len() - 1, self.tier),
            points,
            log: self.log.clone(),
        })
    }
    fn retention(&self, _: &Uuid) -> Option<Retention> {
        None
    }
    fn delete_retention(&self, _: &Uuid) {}
    fn group(&self, _: u64) -> Arc<dyn MetricGroup> {
        Arc::new(Group)
    }
    fn statistics(&self) -> TierStatistics {
        TierStatistics::default()
    }
}

pub struct Shape {
    pub gap_when_lost: u32,
    pub backfill: Backfill,
    /// None: as its id says.
    pub modulo: Option<u16>,
    pub entries: u32,
    pub mode: DbMode,
    pub update_every: u32,
    pub store_first: bool,
    pub groupings: Vec<u32>,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            gap_when_lost: 3,
            backfill: Backfill::New,
            modulo: Some(0),
            entries: 3600,
            mode: DbMode::DbEngine,
            update_every: 1,
            store_first: false,
            groupings: vec![1],
        }
    }
}

pub struct World {
    pub hosts: Arc<Hosts>,
    pub chart: Arc<Chart>,
    pub dimensions: Vec<Arc<Dimension>>,
    tiers: Vec<Arc<TestTier>>,
    pub log: Log,
}

pub fn spec(algorithm: Algorithm) -> DimensionSpec<'static> {
    DimensionSpec {
        algorithm,
        ..DimensionSpec::default()
    }
}

impl World {
    pub fn new(shape: Shape, hooks: Arc<dyn Hooks>) -> Self {
        Self::with_engine(shape, hooks, true)
    }
    /// With `keep` false the engine does nothing.
    pub fn with_engine(shape: Shape, hooks: Arc<dyn Hooks>, keep: bool) -> Self {
        let log = Log::default();
        let tiers: Vec<_> = (0..shape.groupings.len())
            .map(|tier| {
                Arc::new(TestTier {
                    tier,
                    is_memory: tier == 0 && shape.mode != DbMode::DbEngine,
                    points: Mutex::default(),
                    log: keep.then(|| log.clone()),
                })
            })
            .collect();
        let hosts = Hosts::new(
            Settings {
                gap_when_lost: shape.gap_when_lost,
                backfill: shape.backfill,
                ..settings()
            },
            hooks,
        );
        let tiers_of_host = tiers.iter().zip(&shape.groupings);
        let host = hosts
            .define_localhost(
                &HostSpec {
                    mode: shape.mode,
                    history: shape.entries,
                    tiers: tiers_of_host
                        .map(|(engine, &grouping)| HostTier {
                            engine: engine.clone(),
                            grouping,
                        })
                        .collect(),
                    ..host_spec(LOCAL, "host", &[])
                },
                1,
            )
            .unwrap();
        let chart = host
            .define_chart(
                &ChartSpec {
                    type_id: "test",
                    id: "chart",
                    update_every: shape.update_every,
                    store_first: shape.store_first,
                    ..ChartSpec::default()
                },
                1,
            )
            .unwrap();
        if let Some(modulo) = shape.modulo {
            chart.lock_collection().modulo = modulo;
        }
        Self {
            hosts,
            chart,
            dimensions: Vec::new(),
            tiers,
            log,
        }
    }

    pub fn add(&mut self, spec: DimensionSpec<'_>) -> Arc<Dimension> {
        let id = self.dimensions.len().to_string();
        let spec = DimensionSpec { id: &id, ..spec };
        let dimension = self.chart.define_dimension(&spec, 1).unwrap();
        self.dimensions.push(dimension.clone());
        dimension
    }
    pub fn points(&self, dimension: usize, tier: usize) -> Arc<Mutex<Vec<StoragePoint>>> {
        self.tiers[tier].points.lock()[dimension].clone()
    }

    /// The samples stored in a tier since the last call, without the rest.
    pub fn stored(&self, dimension: usize, tier: usize) -> Vec<(Seconds, f64)> {
        let log = std::mem::take(&mut *self.log.lock());
        log.iter()
            .filter_map(|(d, t, event)| match event {
                Event::Stored(sample) if (*d, *t) == (dimension, tier) => {
                    Some(((sample.end_time / 1_000_000) as i64, sample.sum))
                }
                _ => None,
            })
            .collect()
    }
}
