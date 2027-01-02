// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::thread;

use nd_base::{lock, now_s};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_storage::Tier;
use nd_test::wait_until;

use nd_test::in_time;

use crate::support::*;

#[test]
fn rotation_keeps_the_quota_and_the_retention() {
    let temp = tempfile::tempdir().unwrap();
    let rotated = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&rotated);
    let max = 4 << 20;
    let config = || EngineConfig {
        on_rotation: Some(Arc::new({
            let count = Arc::clone(&count);
            move |tier| {
                assert_eq!(tier, 0);
                count.fetch_add(1, Relaxed);
            }
        })),
        ..config(temp.path(), &[quota(max)])
    };
    let (engine, tier) = open(config());
    let start = now_s() - 100_000;
    // a metric that ends early disappears with its file
    let mut early = collect(&tier, 1000, 1);
    for time in start..start + 100 {
        early.store(gauge(time, 1.0));
    }
    assert!(early.finish());
    let mut collectors = an_extent(&tier);
    let end = start + 30_000;
    store(&mut collectors, start..end + 1, noise);
    engine.flush();
    let statistics = tier.statistics();
    assert!(statistics.disk_used <= max, "{}", statistics.disk_used);
    assert!(statistics.disk_used > max / 2);
    // it is told by another thread
    wait_until("the callbacks", || rotated.load(Relaxed) > 3);
    assert!(tier.metric(&id(1000)).is_none());
    assert_eq!(statistics.metrics, 109);

    let check = |tier: &Arc<dyn Tier>| {
        let mut firsts = Vec::new();
        for n in [0, 50, 108] {
            let retention = tier.retention(&id(n)).unwrap();
            assert!(retention.first > start && retention.last == end);
            let expected = expect(retention.first..=end, |time| noise(n, time));
            same(&values(tier, n, 0, i64::MAX), &expected, "rotated");
            firsts.push(retention.first);
        }
        firsts
    };
    let firsts = check(&tier);
    let on_disk: u64 = fs::read_dir(temp.path().join("dbengine"))
        .unwrap()
        // Windows keeps an old size in the list of a directory while a file is open
        .map(|entry| fs::metadata(entry.unwrap().path()).unwrap().len())
        .sum();
    assert_eq!(on_disk, tier.statistics().disk_used);
    drop(collectors);
    drop((engine, tier));

    // the files agree
    let (engine, tier) = open(config());
    engine.flush();
    for (before, after) in firsts.iter().zip(check(&tier)) {
        assert!(after >= *before);
    }
}

#[test]
fn a_retention_of_zero_or_less_is_no_limit() {
    let temp = tempfile::tempdir().unwrap();
    let old = now_s() - 10 * 86_400;
    let recent = now_s() - 10_000;
    let files = {
        let (engine, tier) = open(config(temp.path(), &[quota(20 << 20)]));
        // more than one file of each
        for start in [old, recent] {
            store(&mut an_extent(&tier), start..start + 6600, noise);
            engine.flush();
        }
        engine.statistics().tiers[0].files
    };
    assert!(files > 3, "{files}");
    for max_retention in [Some(0), Some(-1), None] {
        let no_limit = TierConfig {
            max_disk_bytes: 0,
            max_retention,
        };
        let (engine, tier) = open(config(temp.path(), &[no_limit]));
        engine.check_files();
        engine.flush();
        let statistics = engine.statistics().tiers[0];
        assert_eq!((statistics.files, statistics.files_deleted), (files, 0));
        assert_eq!(tier.statistics().max_retention, None);
        assert_eq!(tier.retention(&id(0)).unwrap().first, old);
    }
}

/// Collects until `is_done` counts something, for callbacks on rotation.
fn rotate(tier: &Arc<dyn Tier>, is_done: &AtomicUsize) {
    let mut collectors = an_extent(tier);
    let start = now_s() - 1_000_000;
    for time in start..start + 200_000 {
        if is_done.load(Relaxed) > 0 {
            return;
        }
        store(&mut collectors, time..time + 1, noise);
    }
    // an engine that has ended takes samples faster than the disk takes its last files
    wait_until("rotation", || is_done.load(Relaxed) > 0);
}

fn rotating(dir: &Path, on_rotation: impl Fn(usize) + Send + Sync + 'static) -> Engine {
    Engine::open(EngineConfig {
        on_rotation: Some(Arc::new(on_rotation)),
        ..config(dir, &[quota(3 << 20)])
    })
    .unwrap()
}

#[test]
fn a_callback_may_wait_for_the_engine() {
    let temp = tempfile::tempdir().unwrap();
    let place: Arc<Mutex<Option<Weak<Engine>>>> = Arc::default();
    let done = Arc::new(AtomicUsize::new(0));
    let engine = Arc::new(rotating(temp.path(), {
        let (place, done) = (Arc::clone(&place), Arc::clone(&done));
        move |_| {
            let engine = lock(&place).clone().and_then(|engine| engine.upgrade());
            if let Some(engine) = engine {
                engine.flush();
                done.fetch_add(1, Relaxed);
            }
        }
    }));
    *lock(&place) = Some(Arc::downgrade(&engine));
    in_time("flush in the callback", move || {
        rotate(&engine.tier(0).unwrap(), &done);
        engine.flush();
    });
}

#[test]
fn a_callback_may_drop_the_engine() {
    let temp = tempfile::tempdir().unwrap();
    let place: Arc<Mutex<Option<Arc<Engine>>>> = Arc::default();
    let done = Arc::new(AtomicUsize::new(0));
    let engine = Arc::new(rotating(temp.path(), {
        let (place, done) = (Arc::clone(&place), Arc::clone(&done));
        move |_| {
            let engine = lock(&place).take();
            if let Some(engine) = engine {
                assert_eq!(Arc::strong_count(&engine), 1);
                drop(engine);
                done.fetch_add(1, Relaxed);
            }
        }
    }));
    let tier = engine.tier(0).unwrap();
    *lock(&place) = Some(engine);
    let of_thread = Arc::clone(&done);
    in_time("the engine ends in the callback", move || {
        rotate(&tier, &of_thread);
    });
    // everything has ended, and the directory is free
    Engine::open(config(temp.path(), &[quota(0)])).unwrap();
}

#[test]
fn a_callback_may_panic_or_never_return() {
    let temp = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = rotating(temp.path(), {
        let calls = Arc::clone(&calls);
        move |_| {
            assert!(calls.fetch_add(1, Relaxed) > 0, "the first call panics");
            loop {
                thread::park();
            }
        }
    });
    let tier = engine.tier(0).unwrap();
    in_time("the callback hangs", move || {
        let start = now_s() - 900_000;
        store(&mut an_extent(&tier), start..start + 60_000, noise);
        let newest = tier.retention(&id(7)).map(|retention| retention.last);
        assert_eq!(newest, Some(start + 59_999));
        // files are deleted behind collection, which can be far ahead
        let statistics = || engine.statistics().tiers[0];
        wait_until("files are deleted", || statistics().files_deleted > 2);
        let statistics = statistics();
        assert_eq!((statistics.writer_panics, statistics.pages_lost), (0, 0));
        drop(engine);
    });
    assert_eq!(calls.load(Relaxed), 2);
}
