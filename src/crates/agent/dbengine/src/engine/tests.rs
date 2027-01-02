// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine from the inside: with disks that fail, with a clock of the test, and where only its state shows what was done.
//! What needs none of this is in `tests/it`.

mod bad_disks;
mod charts;
mod clocks;
mod order;
mod panics;
mod retention;
mod shutdown;
mod slow_disks;

use std::path::Path;

use nd_base::{SnFlags, StoragePoint};
use nd_storage::{Collector, Sample};
use nd_test::{in_time, wait_until};

use super::*;

/// The pages of 109 metrics fill an extent.
const METRICS: u128 = 109;

fn config(dir: &Path, tiers: usize) -> EngineConfig {
    EngineConfig {
        direct_io: false,
        reader_threads: 2,
        page_cache_bytes: 1 << 20,
        available_memory: || None,
        raw_pages: true,
        ..EngineConfig::new(dir, vec![TierConfig::default(); tiers])
    }
}

/// An engine with one tier, and its directory.
fn open(dir: &Path) -> (Engine, Arc<dyn Tier>, PathBuf) {
    let engine = Engine::open(config(dir, 1)).unwrap();
    // reached sooner
    engine.shared.least_room.store(0, Relaxed);
    let tier = engine.tier(0).unwrap();
    (engine, tier, dir.join("dbengine"))
}

fn id(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n + 1)
}

fn sample(time: Seconds, value: f64) -> Sample {
    Sample::single(time, value, SnFlags::NOT_ANOMALOUS)
}

fn rate(time: Seconds, value: f64) -> Sample {
    let flags = SnFlags::NOT_ANOMALOUS.with(SnFlags::COUNTER_SOURCE);
    Sample::single(time, value, flags)
}

fn collect(tier: &Arc<dyn Tier>, metric: u128) -> Box<dyn Collector> {
    tier.metric_or_create(&id(metric), 1, 0)
        .collect(1, &tier.group(0))
}

fn points(tier: &Arc<dyn Tier>, metric: u128) -> Vec<StoragePoint> {
    let metric = tier.metric(&id(metric));
    metric.map_or_else(Vec::new, |metric| {
        nd_model_test::points(&*metric, 0, Seconds::MAX)
    })
}

fn values(tier: &Arc<dyn Tier>, metric: u128) -> Vec<(Seconds, f64)> {
    let points = points(tier, metric);
    points.iter().map(|p| (p.end_time, p.sum)).collect()
}

/// Fills a page of each of the 109 metrics with this value.
fn a_batch(tier: &Arc<dyn Tier>, start: Seconds, value: f64) {
    for metric in 0..METRICS {
        let mut collector = collect(tier, metric);
        for time in start..start + 10 {
            collector.store(sample(time, value));
        }
    }
}

/// Values that hardly compress. A few below 128 are not stored exactly.
fn noise(time: Seconds, metric: usize) -> f64 {
    (128 + (time * 7919 + metric as Seconds * 104_729) % 99_991) as f64
}

/// Starts a page of each of these metrics, from metric 1000 on, with several threads, and returns the collectors.
fn many_open_pages(
    tier: &Arc<dyn Tier>,
    metrics: u128,
    start: Seconds,
) -> Vec<Vec<Box<dyn Collector>>> {
    const THREADS: u128 = 8;
    thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|part| {
                scope.spawn(move || {
                    let mine = (1000 + part..1000 + metrics).step_by(THREADS as usize);
                    let mut collectors: Vec<_> = mine.map(|n| collect(tier, n)).collect();
                    for (n, collector) in collectors.iter_mut().enumerate() {
                        for time in start..start + 100 {
                            collector.store(sample(time, noise(time, n)));
                        }
                    }
                    collectors
                })
            })
            .collect();
        let join = |thread: thread::ScopedJoinHandle<'_, _>| thread.join().unwrap();
        threads.into_iter().map(join).collect()
    })
}

fn of_tier(engine: &Engine) -> IoStatistics {
    engine.statistics().tiers[0]
}

/// [`nd_test::Random`] with signed ranges, which have both ends.
struct Random(nd_test::Random);

impl Random {
    fn new(seed: u64) -> Self {
        Self(nd_test::Random::new(seed))
    }

    fn number(&mut self) -> u64 {
        self.0.number()
    }

    fn within(&mut self, low: i64, high: i64) -> i64 {
        low + self.0.of(0..(high - low + 1) as u64) as i64
    }

    fn one_of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.0.of(0..list.len() as u64) as usize]
    }
}
