// SPDX-License-Identifier: GPL-3.0-or-later
use std::fs;
use std::sync::Arc;

use nd_base::{SnFlags, StoragePoint, now_s};
use nd_dbengine::{Engine, EngineConfig};
use nd_storage::{Collector, Priority, Sample, Tier};
use nd_test::wait_for;

use crate::support::*;

#[test]
fn samples_are_the_same_in_memory_on_disk_and_after_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let start = now_s() - 10_000;
    let end = start + 4999;
    for raw_pages in [false, true] {
        let dir = temp.path().join(format!("raw-{raw_pages}"));
        fs::create_dir(&dir).unwrap();
        let config = || EngineConfig {
            raw_pages,
            ..config(&dir, &[quota(0)])
        };
        let (engine, tier) = open(config());
        let mut collectors: Vec<_> = (0..20).map(|n| collect(&tier, n, 1)).collect();
        store(&mut collectors, start..end + 1, sample);
        let check = |tier: &Arc<dyn Tier>, what: &str| {
            for n in [0, 7, 19] {
                let value = |time| sample(n, time);
                same(
                    &values(tier, n, 0, i64::MAX),
                    &expect(start..=end, value),
                    what,
                );
                let part = values(tier, n, start + 1500, start + 2500);
                same(&part, &expect(start + 1500..=start + 2500, value), what);
                assert_eq!(values(tier, n, end + 1, end + 100), []);
                assert_eq!(values(tier, n, 1, start - 1), []);
                let retention = tier.retention(&id(n)).unwrap();
                assert_eq!((retention.first, retention.last), (start, end));
            }
        };
        check(&tier, "in memory");
        assert!(engine.statistics().dirty_bytes > 0);
        engine.flush();
        assert_eq!(engine.statistics().dirty_bytes, 0);
        check(&tier, "flushed");
        for collector in collectors {
            assert!(collector.finish());
        }
        assert_eq!(engine.statistics().hot_bytes, 0);
        engine.shutdown();
        check(&tier, "after the shutdown");
        assert_eq!(tier.statistics().samples, 100_000);
        drop((engine, tier));

        let (engine, tier) = open(config());
        check(&tier, "restarted");
        assert_eq!(tier.statistics().samples, 100_000);
        assert_eq!(tier.statistics().metrics, 20);
        assert!(engine.statistics().tiers[0].bytes_read > 0);
    }
}

#[test]
fn gaps_and_time_that_goes_back() {
    let temp = tempfile::tempdir().unwrap();
    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    let start = (now_s() - 100_000) / 10 * 10;
    let mut collector = collect(&tier, 1, 10);
    for time in [0, 10, 40, 30, 40, 50] {
        collector.store(gauge(start + time, time as f64));
    }
    let gap = |time| (start + time, None);
    let value = |time: i64| (start + time, Some(time as f64));
    // a hole in a page is stored; what comes late is not
    let mut expected = vec![value(0), value(10), gap(20), gap(30), value(40), value(50)];
    assert_eq!(values(&tier, 1, 0, i64::MAX), expected);
    // a time between two samples starts a page
    collector.store(gauge(start + 65, 65.0));
    collector.store(gauge(start + 75, 75.0));
    expected.extend([value(65), value(75)]);
    assert_eq!(values(&tier, 1, 0, i64::MAX), expected);
    // a hole longer than a page is not stored
    collector.store(gauge(start + 50_005, 50_005.0));
    expected.push(value(50_005));
    assert_eq!(values(&tier, 1, 0, i64::MAX), expected);
    assert_eq!(values(&tier, 1, start + 76, start + 50_000), []);
    // the interval of a point is that of its page
    let point = points(&tier, 1, start + 41, start + 50)[0];
    assert_eq!((point.start_time, point.end_time), (start + 40, start + 50));

    // a page with nothing but gaps is not kept, and no retention comes from it
    let mut empty = collect(&tier, 2, 1);
    empty.store(gauge(start, f64::NAN));
    empty.flush();
    assert_eq!(tier.retention(&id(2)), None);
    assert!(!empty.finish());
    assert!(
        tier.metric(&id(2)).is_none(),
        "a metric without samples is forgotten"
    );
}

#[test]
fn another_frequency_starts_another_page() {
    let temp = tempfile::tempdir().unwrap();
    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    let start = (now_s() - 10_000) / 10 * 10;
    let mut collector = collect(&tier, 1, 1);
    collector.store(gauge(start, 1.0));
    collector.store(gauge(start + 1, 2.0));
    collector.set_update_every(10);
    let metric = tier.metric(&id(1)).unwrap();
    assert_eq!(metric.update_every(), 10);
    assert_eq!(metric.page_time_to_close(), None);
    collector.store(gauge(start + 10, 3.0));
    let left = metric.page_time_to_close().unwrap();
    assert!((3400..=10_230).contains(&left) && left % 10 == 0, "{left}");
    collector.store(gauge(start + 20, 4.0));
    assert_eq!(metric.page_time_to_close(), Some(left - 10));
    let durations: Vec<_> = points(&tier, 1, 0, i64::MAX)
        .iter()
        .map(|p| p.end_time - p.start_time)
        .collect();
    assert_eq!(durations, [1, 1, 10, 10]);
}

#[test]
fn a_query_can_be_extended_to_the_end_of_its_page() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    let start = now_s() - 5000;
    let mut collector = collect(&tier, 1, 1);
    for time in start..start + 100 {
        collector.store(gauge(time, 1.0));
    }
    collector.flush();
    for time in start + 100..start + 200 {
        collector.store(gauge(time, 1.0));
    }
    engine.flush();
    for priority in [
        Priority::Synchronous,
        Priority::SynchronousFirst,
        Priority::Low,
    ] {
        let metric = tier.metric(&id(1)).unwrap();
        let mut cursor = metric.query(start + 10, start + 50, priority);
        assert_eq!(cursor.extend_to_optimal_before(), start + 99);
        let mut count = 0;
        while cursor.next().is_some() {
            count += 1;
        }
        assert_eq!(count, 90);
    }
}

#[test]
fn counters_go_on_after_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let start = now_s() - 9000;
    // The engine waits a moment for the disk to tell the counter. On a slow disk the first samples are stored without it.
    let mut known_at_once = 0;
    let until_known = |tier: &Arc<dyn Tier>, collector: &mut dyn Collector, time: &mut i64| {
        let from = *time + 1;
        wait_for("the counter from before the restart", || {
            *time += 1;
            collector.store(rate(*time, 2.0));
            let stored = points(tier, 1, *time, *time);
            let is_known = stored[0].flags.contains(SnFlags::COUNTER_VALUE_VALID);
            is_known.then_some(*time == from)
        })
    };
    for raw_pages in [false, true] {
        let dir = temp.path().join(format!("raw-{raw_pages}"));
        fs::create_dir(&dir).unwrap();
        let mut time = start;
        let mut stored = 0;
        for run in 0..3 {
            let (engine, tier) = open(EngineConfig {
                raw_pages,
                ..config(&dir, &[quota(0)])
            });
            let mut collector = collect(&tier, 1, 1);
            let before = time;
            let is_at_once = until_known(&tier, &mut *collector, &mut time);
            known_at_once += usize::from(run > 0 && is_at_once);
            for _ in 1..1500 {
                time += 1;
                collector.store(rate(time, 2.0));
            }
            stored += (time - before) as usize;
            // the hole of a restart
            time += 5;
            engine.flush();
            let points = points(&tier, 1, 0, i64::MAX);
            assert_eq!(points.len(), stored);
            let is_known = |p: &StoragePoint| p.flags.contains(SnFlags::COUNTER_VALUE_VALID);
            assert!(points.iter().filter(|p| is_known(p)).count() >= 1500 * (run + 1));
            for (i, point) in points.iter().enumerate().filter(|(_, p)| is_known(p)) {
                assert_eq!(point.counter, 2.0 * (i + 1) as f64);
            }
        }
        // a reset is kept, and so is a sample of another kind
        let (_engine, tier) = open(EngineConfig {
            raw_pages,
            ..config(&dir, &[quota(0)])
        });
        let mut collector = collect(&tier, 1, 1);
        known_at_once += usize::from(until_known(&tier, &mut *collector, &mut time));
        let mut reset = rate(time + 1, 3.0);
        reset.flags = reset.flags.with(SnFlags::RESET);
        collector.store(reset);
        collector.store(gauge(time + 2, 5.0));
        collector.store(rate(time + 3, 1.0));
        let last = points(&tier, 1, time + 1, time + 3);
        assert_eq!(last[0].counter, 3.0);
        assert!(!last[1].flags.contains(SnFlags::COUNTER_SOURCE));
        // the counter also passed over the second of the other kind
        assert_eq!(last[2].counter, 9.0);
    }
    assert!(known_at_once > 0, "it never waits for the counter");
}

#[test]
fn a_deleted_metric_has_no_samples() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    let start = now_s() - 5000;
    let mut collector = collect(&tier, 1, 1);
    for time in start..start + 10 {
        collector.store(gauge(time, 1.0));
    }
    collector.flush();
    collector.store(gauge(start + 10, 1.0));
    tier.delete_retention(&id(1));
    assert_eq!(tier.retention(&id(1)), None);
    assert_eq!(values(&tier, 1, 0, i64::MAX), []);
    engine.flush();
    assert_eq!(tier.statistics().samples, 0);
    assert_eq!(engine.statistics().hot_bytes, 0);
    // collection goes on
    collector.store(gauge(start + 11, 2.0));
    assert_eq!(values(&tier, 1, 0, i64::MAX), [(start + 11, Some(2.0))]);
}

#[test]
fn a_coarse_counter_goes_on_over_ordinary_samples() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), &[quota(0), quota(0)])).unwrap();
    let tier = engine.tier(1).unwrap();
    let start = (now_s() - 10_000) / 60 * 60;
    let mut collector = collect(&tier, 1, 60);
    let of_a_minute = |sample: Sample| Sample {
        sum: sample.sum * 60.0,
        count: 60,
        ..sample
    };
    collector.store(of_a_minute(rate(start, 2.0)));
    collector.store(of_a_minute(gauge(start + 60, 3.0)));
    collector.store(of_a_minute(rate(start + 120, 1.0)));
    let counters: Vec<_> = points(&tier, 1, 0, i64::MAX)
        .iter()
        .map(|p| {
            p.flags
                .contains(SnFlags::COUNTER_VALUE_VALID)
                .then_some(p.counter)
        })
        .collect();
    assert_eq!(counters, [Some(120.0), None, Some(360.0)]);
}

#[test]
fn a_second_collector_is_ignored_until_the_first_ends() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    let start = now_s() - 1000;
    let mut first = collect(&tier, 1, 1);
    let mut second = tier.metric(&id(1)).unwrap().collect(10, &tier.group(0));
    for time in start..start + 10 {
        second.store(gauge(time, 2.0));
        first.store(gauge(time, 1.0));
        second.flush();
    }
    let expected: Vec<_> = (start..start + 10).map(|time| (time, Some(1.0))).collect();
    assert_eq!(values(&tier, 1, 0, i64::MAX), expected);
    assert_eq!(tier.metric(&id(1)).unwrap().update_every(), 1);
    assert_eq!(engine.statistics().tiers[0].duplicate_collectors, 1);
    assert_eq!(tier.statistics().collected_metrics, 1);
    // a chart that was made again may come before the end of the old one
    drop(first);
    second.store(gauge(start + 20, 2.0));
    assert_eq!(
        values(&tier, 1, start + 20, i64::MAX),
        [(start + 20, Some(2.0))]
    );
    assert!(second.finish());
    assert_eq!(tier.statistics().collected_metrics, 0);
}

#[test]
fn the_memory_of_collected_pages_is_exact() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(EngineConfig {
        raw_pages: true,
        ..config(temp.path(), &[quota(0)])
    });
    let start = now_s() - 30_000;
    let mut collector = collect(&tier, 1, 1);
    let mut largest = 0;
    for time in start..start + 20_000 {
        // a reader holds the page while the sample arrives
        let metric = tier.metric(&id(1)).unwrap();
        let mut cursor = metric.query(time - 5, time, Priority::Synchronous);
        let _ = cursor.next();
        collector.store(gauge(time, 1.0));
        largest = largest.max(engine.statistics().hot_bytes);
    }
    // a page has 4 KiB of samples, and a copy that grows can have room for twice as many
    assert!((1000..9000).contains(&largest), "{largest}");
    drop(collector);
    assert_eq!(engine.statistics().hot_bytes, 0);
    engine.flush();
    assert_eq!(engine.statistics().dirty_bytes, 0);
}
