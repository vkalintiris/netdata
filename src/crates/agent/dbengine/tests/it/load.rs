// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::thread;

use nd_base::now_s;
use nd_dbengine::{Engine, EngineConfig};
use nd_test::{Random, SetAtEnd, wait_until};

use crate::support::*;

#[test]
fn collection_queries_flushing_and_rotation_at_the_same_time() {
    queries_while_files_are_written_and_deleted(8 << 20);
}

/// The same with a cache that holds next to nothing: queries go to the indexes of files that rotation deletes.
#[test]
fn queries_of_files_that_are_deleted_read_their_indexes_from_disk() {
    queries_while_files_are_written_and_deleted(64 << 10);
}

fn queries_while_files_are_written_and_deleted(page_cache_bytes: u64) {
    const COLLECTORS: u128 = 4;
    const METRICS: u128 = 60;
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(EngineConfig {
        page_cache_bytes,
        pages_per_extent: 40,
        ..config(temp.path(), &[quota(3 << 20)])
    });
    let start = now_s() - 200_000;
    let length = 25_000;
    let progress: Vec<_> = (0..COLLECTORS).map(|_| AtomicI64::new(start - 1)).collect();
    let done = AtomicBool::new(false);
    let largest_cache = AtomicU64::new(0);
    let read = AtomicU64::new(0);
    thread::scope(|scope| {
        let _end = SetAtEnd(&done);
        let collecting: Vec<_> = progress
            .iter()
            .zip(0u128..)
            .map(|(progress, thread)| {
                let tier = &tier;
                scope.spawn(move || {
                    let mut collectors: Vec<_> = (0..METRICS)
                        .map(|n| (n, collect(tier, thread * 1000 + n, 1)))
                        .collect();
                    for time in start..start + length {
                        for (n, collector) in &mut collectors {
                            collector.store(gauge(time, sample(thread * 1000 + *n, time)));
                        }
                        progress.store(time, Relaxed);
                    }
                })
            })
            .collect();
        for reader in 0..4u64 {
            let (tier, engine) = (&tier, &engine);
            let (progress, done) = (&progress, &done);
            let (largest_cache, read) = (&largest_cache, &read);
            scope.spawn(move || {
                let mut random = Random::new(reader);
                while !done.load(Relaxed) {
                    let thread = u128::from(random.number()) % COLLECTORS;
                    let n = thread * 1000 + u128::from(random.number()) % METRICS;
                    let collected = progress[thread as usize].load(Relaxed);
                    let back = random.of(0..12_000) as i64;
                    let after = (collected - back).max(start);
                    let count = check(tier, n, after, collected, "while collecting");
                    // a point that was collected is there, unless rotation took it
                    let Some(retention) = tier.retention(&id(n)) else {
                        // of a thread that was done early, rotation can take everything
                        let now = progress[thread as usize].load(Relaxed);
                        assert!(collected < start || now == start + length - 1);
                        continue;
                    };
                    let expected = collected - after.max(retention.first) + 1;
                    assert!(count as i64 >= expected, "{count} of {expected} points");
                    read.fetch_add(count as u64, Relaxed);
                    largest_cache.fetch_max(engine.statistics().cache.bytes, Relaxed);
                }
            });
        }
        for collecting in collecting {
            collecting.join().unwrap();
        }
    });
    engine.flush();
    let statistics = engine.statistics();
    assert_eq!(statistics.dirty_bytes, 0);
    assert!(statistics.tiers[0].files_deleted > 5, "{statistics:?}");
    assert_eq!(
        (
            statistics.tiers[0].write_errors,
            statistics.tiers[0].pages_lost
        ),
        (0, 0)
    );
    // that rotation deletes files which queries want to read is no failure
    assert_eq!(
        (
            statistics.tiers[0].open_errors,
            statistics.tiers[0].read_errors
        ),
        (0, 0)
    );
    // The size follows the pages being collected, which are about as much as the configured size here.
    let allowed = page_cache_bytes.max(8 << 20) * 2;
    assert!(largest_cache.load(Relaxed) <= allowed, "{largest_cache:?}");
    assert!(read.load(Relaxed) > 0);
    // a thread that was done early may have nothing left
    let left = (0..COLLECTORS)
        .flat_map(|thread| (0..METRICS).map(move |n| thread * 1000 + n))
        .map(|n| check(&tier, n, 0, i64::MAX, "at the end"));
    assert!(left.sum::<usize>() > 500_000);
}

#[test]
fn a_small_cache_serves_a_large_query() {
    let temp = tempfile::tempdir().unwrap();
    let bytes = 1 << 20;
    let config = || EngineConfig {
        page_cache_bytes: bytes,
        ..config(temp.path(), &[quota(0)])
    };
    let start = now_s() - 200_000;
    let (engine, tier) = open(config());
    let mut collectors: Vec<_> = (0..200).map(|n| collect(&tier, n, 1)).collect();
    store(&mut collectors, start..start + 20_000, sample);
    drop(collectors);
    drop((engine, tier));

    let (engine, tier) = open(config());
    thread::scope(|scope| {
        for reader in 0..8 {
            let (engine, tier) = (&engine, &tier);
            scope.spawn(move || {
                for n in (reader..200).step_by(8) {
                    assert_eq!(check(tier, n, 0, i64::MAX, "small cache"), 20_000);
                    let cache = engine.statistics().cache;
                    // a part for the pages, and at least 5 MiB for extents
                    assert!(cache.bytes <= bytes + (5 << 20), "{cache:?}");
                }
            });
        }
    });
    let cache = engine.statistics().cache;
    assert!(cache.evicted > 0 && cache.hits > 0, "{cache:?}");
}

#[test]
fn a_query_over_all_metrics_does_not_read_the_extents_again_and_again() {
    static LOOKS: AtomicUsize = AtomicUsize::new(0);
    let temp = tempfile::tempdir().unwrap();
    // the pages take four times the memory of the cache
    let config = || EngineConfig {
        page_cache_bytes: 4 << 20,
        available_memory: || {
            LOOKS.fetch_add(1, Relaxed);
            Some(4 << 30)
        },
        memory_protection_bytes: 1 << 30,
        ..config(temp.path(), &[quota(0)])
    };
    let start = now_s() - 200_000;
    let metrics = 2000;
    {
        let (_engine, tier) = open(config());
        let mut collectors: Vec<_> = (0..metrics).map(|n| collect(&tier, n, 1)).collect();
        store(&mut collectors, start..start + 2000, sample);
    }
    let (engine, tier) = open(config());
    let on_disk = tier.statistics().disk_used;
    // the cache may grow once the maintenance has looked at the memory: with the second look the first one is over
    let before = LOOKS.load(Relaxed);
    wait_until("two looks", || LOOKS.load(Relaxed) >= before + 2);
    for round in 0..2 {
        // in an order that no extent has
        for n in 0..metrics {
            assert_eq!(check(&tier, n * 1009 % metrics, 0, i64::MAX, "all"), 2000);
        }
        let read = engine.statistics().tiers[0].bytes_read;
        assert!(read < on_disk * 7 / 2, "round {round}: {read} of {on_disk}");
    }
}

#[test]
fn a_small_cache_costs_no_samples() {
    for page_cache_bytes in [0, 64 << 10] {
        let temp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig {
            page_cache_bytes,
            raw_pages: true,
            ..config(temp.path(), &[quota(0), quota(0)])
        })
        .unwrap();
        let start = now_s() - 10_000;
        thread::scope(|scope| {
            for part in 0..4 {
                let tiers = [engine.tier(0).unwrap(), engine.tier(1).unwrap()];
                scope.spawn(move || {
                    let mut collectors: Vec<_> = (part * 1000..(part + 1) * 1000)
                        .flat_map(|n| tiers.each_ref().map(|tier| collect(tier, n, 1)))
                        .collect();
                    store(&mut collectors, start..start + 500, |_, _| 1.0);
                    // all pages are ended at once
                    drop(collectors);
                });
            }
        });
        engine.flush();
        for tier in engine.statistics().tiers {
            assert_eq!((tier.pages_lost, tier.samples_lost), (0, 0));
        }
        let tier = engine.tier(0).unwrap();
        for metric in (0..4000).step_by(97) {
            assert_eq!(points(&tier, metric, 0, i64::MAX).len(), 500);
        }
    }
}
