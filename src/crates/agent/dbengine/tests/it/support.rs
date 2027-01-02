// SPDX-License-Identifier: GPL-3.0-or-later
//! An engine, and samples for it.

use std::ops::{Range, RangeInclusive};
use std::path::PathBuf;
use std::sync::Arc;

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_dbengine::page::Page;
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_storage::{Collector, Priority, Sample, Tier};

/// An engine for tests: no direct I/O and no wish to see the memory of the machine.
pub fn config(dir: impl Into<PathBuf>, tiers: &[TierConfig]) -> EngineConfig {
    EngineConfig {
        direct_io: false,
        reader_threads: 2,
        available_memory: || None,
        ..EngineConfig::new(dir, tiers.to_vec())
    }
}

pub fn open(config: EngineConfig) -> (Engine, Arc<dyn Tier>) {
    let engine = Engine::open(config).unwrap();
    let tier = engine.tier(0).unwrap();
    (engine, tier)
}

pub fn quota(max_disk_bytes: u64) -> TierConfig {
    TierConfig {
        max_disk_bytes,
        max_retention: None,
    }
}

pub fn id(n: u128) -> uuid::Uuid {
    // spread like real ones
    uuid::Uuid::from_u128(n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
}

pub fn gauge(time: Seconds, value: f64) -> Sample {
    Sample::single(time, value, SnFlags::NOT_ANOMALOUS)
}

pub fn rate(time: Seconds, value: f64) -> Sample {
    let flags = SnFlags::NOT_ANOMALOUS.with(SnFlags::COUNTER_SOURCE);
    Sample::single(time, value, flags)
}

pub fn collect(tier: &Arc<dyn Tier>, metric: u128, update_every: u32) -> Box<dyn Collector> {
    let group = tier.group(metric as u64 / 10);
    tier.metric_or_create(&id(metric), update_every, 0)
        .collect(update_every, &group)
}

/// All points of a range.
pub fn points(
    tier: &Arc<dyn Tier>,
    metric: u128,
    after: Seconds,
    before: Seconds,
) -> Vec<StoragePoint> {
    let Some(metric) = tier.metric(&id(metric)) else {
        return Vec::new();
    };
    let mut cursor = metric.query(after, before, Priority::Normal);
    let mut points = Vec::new();
    let mut batch = [StoragePoint::GAP; 100];
    loop {
        let count = cursor.next_batch(&mut batch);
        if count == 0 {
            return points;
        }
        points.extend_from_slice(&batch[..count]);
    }
}

/// The times and values; NAN is `None`. The number format of tier 0 is not exact, so they are rounded.
pub fn values(
    tier: &Arc<dyn Tier>,
    metric: u128,
    after: Seconds,
    before: Seconds,
) -> Vec<(Seconds, Option<f64>)> {
    points(tier, metric, after, before)
        .iter()
        .map(|p| {
            let value = Some(p.sum).filter(|sum| !sum.is_nan());
            (p.end_time, value.map(|sum| (sum * 1e6).round() / 1e6))
        })
        .collect()
}

/// Compares long lists, and shows only where they differ.
#[track_caller]
pub fn same<T: PartialEq + std::fmt::Debug>(actual: &[T], expected: &[T], what: &str) {
    let common = actual
        .iter()
        .zip(expected)
        .take_while(|(a, b)| a == b)
        .count();
    let near = |list: &[T]| {
        format!(
            "{:?}",
            &list[common.min(list.len())..(common + 2).min(list.len())]
        )
    };
    assert!(
        actual.len() == common && expected.len() == common,
        "{what}: {} of {} are right, then {} instead of {}",
        common,
        expected.len(),
        near(actual),
        near(expected),
    );
}

/// One value each second.
pub fn expect(
    times: RangeInclusive<Seconds>,
    value: impl Fn(Seconds) -> f64,
) -> Vec<(Seconds, Option<f64>)> {
    times.map(|time| (time, Some(value(time)))).collect()
}

/// What metric `n` has at `time`, different from that of its neighbours. All values fit the number format, so they are exact.
pub fn sample(n: u128, time: Seconds) -> f64 {
    ((time as u64).wrapping_mul(7919 + n as u64) % 99_991) as f64
}

/// Values that hardly compress, so that files fill. They are exact too.
pub fn noise(n: u128, time: Seconds) -> f64 {
    ((time * 7919 + n as Seconds * 104_729) % 99_991) as f64
}

/// The collectors of so many metrics that their pages fill an extent, which is then written.
pub fn an_extent(tier: &Arc<dyn Tier>) -> Vec<Box<dyn Collector>> {
    (0..METRICS).map(|n| collect(tier, n, 1)).collect()
}

pub const METRICS: u128 = 109;

/// Each of the collectors stores what `value` says for it, once a second.
pub fn store(
    collectors: &mut [Box<dyn Collector>],
    times: Range<Seconds>,
    value: impl Fn(u128, Seconds) -> f64,
) {
    for time in times {
        for (n, collector) in (0..).zip(&mut *collectors) {
            collector.store(gauge(time, value(n, time)));
        }
    }
}

/// Reads a range and checks every point. The points must have no hole. Returns their number.
pub fn check(tier: &Arc<dyn Tier>, n: u128, after: Seconds, before: Seconds, what: &str) -> usize {
    let values = values(tier, n, after, before);
    if let Some(&(first, _)) = values.first() {
        let expected = expect(first..=first + values.len() as i64 - 1, |time| {
            sample(n, time)
        });
        same(&values, &expected, what);
    }
    values.len()
}

pub fn page_bytes(page: &Page) -> Vec<u8> {
    let mut bytes = vec![0; page.disk_len()];
    page.write_to(&mut bytes);
    bytes
}
