// SPDX-License-Identifier: GPL-3.0-or-later
//! Registration, ring sizes and concurrent readers.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use nd_base::{DbMode, Seconds, SnFlags, StoragePoint};
use nd_memdb::{MemTier, MemoryMode};
use nd_storage::{Collector, Metric, Priority, Sample, Tier};
use uuid::Uuid;

fn sample(second: Seconds, value: f64, flags: SnFlags) -> Sample {
    Sample {
        end_time: second as u64 * 1_000_000,
        sum: value,
        min: value,
        max: value,
        count: 1,
        anomaly_count: 0,
        flags,
    }
}

fn collect(engine: &MemTier, metric: &Arc<dyn Metric>) -> Box<dyn Collector> {
    metric.collect(1, &engine.group(0))
}

fn points(metric: &Arc<dyn Metric>, after: Seconds, before: Seconds) -> Vec<StoragePoint> {
    let mut cursor = metric.query(after, before, Priority::Normal);
    std::iter::from_fn(|| cursor.next()).collect()
}

/// The values are what `align_entries_to_pagesize` of the C daemon returns.
#[test]
fn ring_sizes() {
    let cases: [(i64, u32, u32); 11] = [
        (-1, 1024, 5),
        (0, 1024, 5),
        (6, 1024, 6),
        (1023, 1024, 1023),
        (1024, 1024, 1024),
        (1025, 2048, 1025),
        (3600, 4096, 3600),
        (4097, 5120, 4097),
        (31_536_000, 31_536_128, 31_536_000),
        (31_536_001, 31_536_128, 31_536_000),
        (i64::from(u32::MAX), 31_536_128, 31_536_000),
    ];
    for (requested, ram, alloc) in cases {
        assert_eq!(MemoryMode::Ram.ring_entries(requested), ram, "{requested}");
        assert_eq!(
            MemoryMode::Alloc.ring_entries(requested),
            alloc,
            "{requested}"
        );
        assert_eq!(MemoryMode::None.ring_entries(requested), 5, "{requested}");
    }
}

#[test]
fn a_metric_stays_registered_while_someone_holds_it() {
    let engine = MemTier::new(MemoryMode::Alloc, 3600, 1);
    assert_eq!(engine.mode(), DbMode::Alloc);
    let id = Uuid::from_u128(1);

    let metric = engine.metric_or_create(&id, 1, 10);
    assert_eq!(metric.id(), id);
    assert!(engine.retention(&id).is_none(), "no samples yet");
    let mut collector = collect(&engine, &metric);
    collector.store(sample(100, 1.0, SnFlags::DEFAULT));
    drop(metric);

    // the collector alone keeps it
    let held = engine.metric(&id).expect("registered");
    assert_eq!(
        engine.retention(&id).map(|r| (r.first, r.last)),
        Some((99, 100))
    );
    assert!(collector.finish());
    engine.delete_retention(&id);
    assert!(engine.retention(&id).is_some());
    assert_eq!(held.page_time_to_close(), None);
    drop(held);
    assert!(engine.metric(&id).is_none());
}

#[test]
fn a_new_metric_starts_empty_and_outlives_the_old_one() {
    let engine = MemTier::new(MemoryMode::Alloc, 3600, 1);
    let id = Uuid::from_u128(2);
    let old = engine.metric_or_create(&id, 1, 10);
    collect(&engine, &old).store(sample(100, 1.0, SnFlags::DEFAULT));

    let new = engine.metric_or_create(&id, 1, 10);
    assert!(new.retention().is_none());
    assert!(old.retention().is_some());
    drop(old);
    assert!(engine.metric(&id).is_some());
    assert!(!collect(&engine, &new).finish());
}

#[test]
fn statistics_say_only_where_the_history_starts() {
    let engine = MemTier::new(MemoryMode::Ram, 4096, 2);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as Seconds;
    let statistics = engine.statistics();
    let first = statistics.first_time.unwrap();
    assert!((first - (now - 8192)).abs() <= 2);
    assert_eq!((statistics.metrics, statistics.samples), (0, 0));
}

#[test]
fn queries_at_the_ends_of_time_stop() {
    let engine = MemTier::new(MemoryMode::Alloc, 5, 1);
    let metric = engine.metric_or_create(&Uuid::nil(), 1, 5);
    collect(&engine, &metric).store(sample(100, 1.0, SnFlags::DEFAULT));
    assert_eq!(points(&metric, Seconds::MAX - 2, Seconds::MAX).len(), 3);
    assert_eq!(points(&metric, Seconds::MIN, Seconds::MIN + 1).len(), 2);
    assert!(points(&metric, 101, 100).is_empty());
    assert!(
        engine
            .copy_ring(&Uuid::nil(), Seconds::MIN, Seconds::MAX, true)
            .is_some()
    );
}

#[test]
fn an_interval_of_the_largest_ring() {
    let engine = MemTier::new(MemoryMode::Ram, 3600, 1);
    let metric = engine.metric_or_create(&Uuid::nil(), 1, u32::MAX);
    let mut collector = collect(&engine, &metric);
    collector.store(sample(1000, 1.0, SnFlags::DEFAULT));
    // the longest gap that is filled, not flushed
    collector.store(sample(1000 + 31_536_127, 2.0, SnFlags::DEFAULT));
    let got = points(&metric, 1000, 1001);
    assert_eq!(got[0].sum, 1.0);
    assert!(got[1].sum.is_nan());
}

/// Storage numbers and sums of them are exact only to normal precision.
fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= b.abs() * 1e-9
}

/// Every sample has its own second as value, so a reader that saw a slot overwritten under it would get another one.
#[test]
fn readers_never_see_a_torn_ring() {
    const ENTRIES: u32 = 1500;
    const LAST: Seconds = 300_000;
    let engine = MemTier::new(MemoryMode::Alloc, ENTRIES, 1);
    let id = Uuid::nil();
    let metric = engine.metric_or_create(&id, 1, ENTRIES);
    let mut collector = collect(&engine, &metric);
    let flags = SnFlags::DEFAULT.with(SnFlags::COUNTER_SOURCE);
    let done = AtomicBool::new(false);

    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let Some(kept) = metric.retention() else {
                        continue;
                    };
                    for point in points(&metric, kept.first, kept.first + 100) {
                        assert!(point.sum.is_nan() || close(point.sum, point.end_time as f64));
                    }
                    let Some(copy) = engine.copy_ring(&id, kept.first, kept.last, true) else {
                        continue;
                    };
                    for (second, number) in (copy.first..).zip(&copy.samples) {
                        assert!(close(number.unpack(), second as f64));
                    }
                    if !copy.samples.is_empty() {
                        // the counter holds every value times one second, from second 1
                        let before = (copy.first - 1) as f64;
                        assert!(close(copy.total, before * (before + 1.0) / 2.0));
                    }
                }
            });
        }
        for second in 1..=LAST {
            collector.store(sample(second, second as f64, flags));
        }
        done.store(true, Ordering::Relaxed);
    });
}
