// SPDX-License-Identifier: GPL-3.0-or-later
//! The running engine, through the traits that the daemon uses.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;
use nd_base::{Seconds, SnFlags};
use nd_dbengine::format::journal_v1::Transaction;
use nd_dbengine::format::{FileKind, TierDir};
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_storage::{Priority, Tier};

fn expect(
    from: Seconds,
    to: Seconds,
    value: impl Fn(Seconds) -> f64,
) -> Vec<(Seconds, Option<f64>)> {
    (from..=to).map(|time| (time, Some(value(time)))).collect()
}

fn small(time: Seconds) -> f64 {
    (time % 1000) as f64
}

#[test]
fn samples_are_the_same_in_memory_on_disk_and_after_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let start = now() - 10_000;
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
        for time in start..=end {
            for (n, collector) in collectors.iter_mut().enumerate() {
                collector.store(gauge(time, small(time) + n as f64));
            }
        }
        let check = |tier: &Arc<dyn Tier>, what: &str| {
            for n in [0, 7, 19] {
                let value = |time| small(time) + n as f64;
                same(
                    &values(tier, n, 0, i64::MAX),
                    &expect(start, end, value),
                    what,
                );
                let part = values(tier, n, start + 1500, start + 2500);
                same(&part, &expect(start + 1500, start + 2500, value), what);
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
    let start = (now() - 100_000) / 10 * 10;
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
    let start = (now() - 10_000) / 10 * 10;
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
    let start = now() - 5000;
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
    let start = now() - 9000;
    for raw_pages in [false, true] {
        let dir = temp.path().join(format!("raw-{raw_pages}"));
        fs::create_dir(&dir).unwrap();
        let mut time = start;
        for run in 0..3 {
            let (engine, tier) = open(EngineConfig {
                raw_pages,
                ..config(&dir, &[quota(0)])
            });
            let mut collector = collect(&tier, 1, 1);
            for _ in 0..1500 {
                time += 1;
                collector.store(rate(time, 2.0));
            }
            // the hole of a restart
            time += 5;
            engine.flush();
            let points = points(&tier, 1, 0, i64::MAX);
            assert_eq!(points.len(), 1500 * (run + 1));
            for (i, point) in points.iter().enumerate() {
                assert!(point.flags.contains(SnFlags::COUNTER_VALUE_VALID));
                assert_eq!(point.counter, 2.0 * (i + 1) as f64);
            }
        }
        // a reset is kept, and so is a sample of another kind
        let (_engine, tier) = open(EngineConfig {
            raw_pages,
            ..config(&dir, &[quota(0)])
        });
        let mut collector = collect(&tier, 1, 1);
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
}

/// Files that C recorded: the engine reads them, and collection goes on where C has stopped.
#[test]
fn files_of_c_are_served_and_continued() {
    for (fixture, tier_number) in [
        ("counter-gorilla-tier0", 0),
        ("counter-raw-tier0", 0),
        ("counter-tier1", 1),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let name = ["dbengine", "dbengine-tier1"][tier_number];
        let dir = temp.path().join(name);
        fs::create_dir(&dir).unwrap();
        for kind in [FileKind::Datafile, FileKind::Journal, FileKind::JournalV2] {
            let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(fixture)
                .join(kind.file_name(1));
            if from.exists() {
                fs::copy(from, dir.join(kind.file_name(1))).unwrap();
            }
        }
        // the metrics of the fixture, from its recovery
        let copy = tempfile::tempdir().unwrap();
        let recorded = nd_dbengine::format::TierDir::new(copy.path(), false);
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), copy.path().join(entry.file_name())).unwrap();
        }
        let (_, table) = run(&recorded, tier_number);

        let engine = Engine::open(config(temp.path(), &[quota(0), quota(0)])).unwrap();
        let tier = engine.tier(tier_number).unwrap();
        let mut counters = 0;
        for (uuid, retention) in &table.0 {
            let uuid = uuid::Uuid::from_bytes(*uuid);
            let metric = tier.metric(&uuid).unwrap();
            assert_eq!(metric.retention().unwrap().first, retention.first_time_s);
            assert_eq!(metric.retention().unwrap().last, retention.last_time_s);
            let mut cursor = metric.query(0, i64::MAX, Priority::Normal);
            let mut last = None;
            let mut previous = retention.first_time_s - 1;
            while let Some(point) = cursor.next() {
                assert!(point.end_time > previous);
                previous = point.end_time;
                last = Some(point);
            }
            assert_eq!(previous, retention.last_time_s, "{fixture}");
            let last = last.unwrap();
            if !last.flags.contains(SnFlags::COUNTER_VALUE_VALID) {
                continue;
            }
            counters += 1;
            let update_every = metric.update_every();
            let time = retention.last_time_s + i64::from(update_every);
            let mut collector = metric.collect(update_every, &tier.group(0));
            collector.store(rate(time, 1.0));
            let next = metric.query(time, time, Priority::Normal).next().unwrap();
            assert_eq!(
                next.counter,
                last.counter + f64::from(update_every),
                "{fixture}"
            );
        }
        assert!(counters > 0, "{fixture}");
    }
}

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
                count.fetch_add(1, Ordering::Relaxed);
            }
        })),
        ..config(temp.path(), &[quota(max)])
    };
    let (engine, tier) = open(config());
    let start = now() - 100_000;
    // a metric that ends early disappears with its file
    let mut early = collect(&tier, 1000, 1);
    for time in start..start + 100 {
        early.store(gauge(time, 1.0));
    }
    assert!(early.finish());
    let mut collectors: Vec<_> = (0..109).map(|n| collect(&tier, n, 1)).collect();
    let noise =
        |n: usize, time: Seconds| ((time as u64 * 7919 + n as u64 * 104_729) % 99_991) as f64;
    let end = start + 30_000;
    for time in start..=end {
        for (n, collector) in collectors.iter_mut().enumerate() {
            collector.store(gauge(time, noise(n, time)));
        }
    }
    engine.flush();
    let statistics = tier.statistics();
    assert!(statistics.disk_used <= max, "{}", statistics.disk_used);
    assert!(statistics.disk_used > max / 2);
    // it is told by another thread
    let start_of_wait = std::time::Instant::now();
    while rotated.load(Ordering::Relaxed) <= 3 {
        assert!(start_of_wait.elapsed().as_secs() < 60);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(tier.metric(&id(1000)).is_none());
    assert_eq!(statistics.metrics, 109);

    let check = |tier: &Arc<dyn Tier>| {
        let mut firsts = Vec::new();
        for n in [0, 50, 108] {
            let retention = tier.retention(&id(n)).unwrap();
            assert!(retention.first > start && retention.last == end);
            let expected = expect(retention.first, end, |time| noise(n as usize, time));
            same(&values(tier, n, 0, i64::MAX), &expected, "rotated");
            firsts.push(retention.first);
        }
        firsts
    };
    let firsts = check(&tier);
    let on_disk: u64 = fs::read_dir(temp.path().join("dbengine"))
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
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

/// Stored by a clock that is ahead of the one of the next start, which looks like a clock that is behind then. Each
/// sample is `value`.
fn session(
    dir: &std::path::Path,
    metric: u128,
    times: std::ops::RangeInclusive<Seconds>,
    value: f64,
) {
    let (engine, tier) = open(config(dir, &[quota(0)]));
    let mut collector = collect(&tier, metric, 1);
    for time in times {
        collector.store(gauge(time, value));
    }
    assert!(collector.finish());
    engine.flush();
}

#[test]
fn rotation_with_a_clock_behind_the_samples_forgets_no_metric() {
    let temp = tempfile::tempdir().unwrap();
    let start = now() + 1_000_000;
    let end = start + 30_000;
    let noise =
        |n: usize, time: Seconds| ((time as u64 * 7919 + n as u64 * 104_729) % 99_991) as f64;
    {
        let (engine, tier) = open(config(temp.path(), &[quota(100 << 20)]));
        let mut collectors: Vec<_> = (0..109).map(|n| collect(&tier, n, 1)).collect();
        for time in start..=end {
            for (n, collector) in collectors.iter_mut().enumerate() {
                collector.store(gauge(time, noise(n, time)));
            }
        }
        engine.flush();
    }
    let max = 4 << 20;
    let (engine, tier) = open(config(temp.path(), &[quota(max)]));
    engine.check_files();
    engine.flush();
    assert!(engine.statistics().tiers[0].files_deleted > 0);
    for n in [0, 50, 108] {
        // its own times, also for who looks for what was just collected
        let retention = tier.retention(&id(n)).unwrap();
        assert!(retention.first > start && retention.last == end);
        let expected = expect(retention.first, end, |time| noise(n as usize, time));
        same(&values(&tier, n, 0, i64::MAX), &expected, "ahead");
    }
}

#[test]
fn a_page_that_the_clock_is_inside_of_is_served_up_to_the_clock() {
    let temp = tempfile::tempdir().unwrap();
    let start = now() - 100;
    session(temp.path(), 1, start..=start + 1000, 1.0);
    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    let found = values(&tier, 1, 0, i64::MAX);
    assert!(found.len() > 100 && found.len() < 200, "{}", found.len());
    assert!(found.iter().all(|point| point.1 == Some(1.0)));
}

/// It would look just collected after each start.
#[test]
fn a_metric_with_all_samples_ahead_keeps_its_own_times() {
    let temp = tempfile::tempdir().unwrap();
    let start = now() + 1000;
    session(temp.path(), 1, start..=start + 600, 1.0);
    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    let retention = tier.retention(&id(1)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 600));
}

/// A clock that was ahead left pages where later ones are.
#[test]
fn of_overlapping_pages_the_one_written_later_wins() {
    let temp = tempfile::tempdir().unwrap();
    let start = now() + 1000;
    session(temp.path(), 1, start..=start + 600, 1.0);
    session(temp.path(), 1, start + 100..=start + 400, 2.0);
    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    let expected = expect(start, start + 600, |time| {
        if (start + 100..=start + 400).contains(&time) {
            2.0
        } else {
            1.0
        }
    });
    same(&values(&tier, 1, 0, i64::MAX), &expected, "overlap");
}

#[test]
fn rotation_by_time_waits_after_a_start() {
    let temp = tempfile::tempdir().unwrap();
    let day = 86_400;
    let old = now() - 10 * day;
    let recent = now() - 10_000;
    let limited = TierConfig {
        max_disk_bytes: 100 << 20,
        max_retention: Some(5 * day),
    };
    let unlimited = quota(20 << 20);
    let files = {
        let (engine, tier) = open(config(temp.path(), &[unlimited]));
        for (metric, start) in [(1, old), (2, recent)] {
            for block in 0..6 {
                // enough noise to fill several files
                let mut collectors: Vec<_> = (0..109)
                    .map(|n| collect(&tier, metric * 1000 + n, 1))
                    .collect();
                for time in start + block * 1100..start + (block + 1) * 1100 {
                    for (n, collector) in collectors.iter_mut().enumerate() {
                        let noise = (time * 7919 + n as i64 * 104_729) % 9_999_991;
                        collector.store(gauge(time, noise as f64));
                    }
                }
            }
            engine.flush();
        }
        assert_eq!(tier.retention(&id(1000)).unwrap().first, old);
        engine.statistics().tiers[0].files
    };
    assert!(files > 5);
    // zero is no limit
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
        assert_eq!(tier.retention(&id(1000)).unwrap().first, old);
    }
    // nor does anything go at a start, when the clock may not be right yet
    let (engine, tier) = open(config(temp.path(), &[limited]));
    engine.check_files();
    engine.flush();
    engine.shutdown();
    assert_eq!(engine.statistics().tiers[0].files_deleted, 0);
    assert_eq!(tier.retention(&id(1000)).unwrap().first, old);
}

#[test]
fn a_deleted_metric_has_no_samples() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    let start = now() - 5000;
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
fn a_directory_that_takes_no_files_stops_nothing() {
    if !without_rights("a_directory_that_takes_no_files_stops_nothing") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(100 << 20)]));
    let dir = temp.path().join("dbengine");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let start = now() - 50_000;
    let mut collectors: Vec<_> = (0..109).map(|n| collect(&tier, n, 1)).collect();
    for time in start..start + 10_000 {
        for (n, collector) in collectors.iter_mut().enumerate() {
            collector.store(gauge(time, ((time * 7919 + n as i64) % 9_999_991) as f64));
        }
    }
    engine.flush();
    // the file that is there grows past its size
    let statistics = engine.statistics();
    assert_eq!(
        (statistics.tiers[0].files, statistics.tiers[0].pages_lost),
        (1, 0)
    );
    assert_eq!(values(&tier, 5, 0, i64::MAX).len(), 10_000);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_coarse_counter_goes_on_over_ordinary_samples() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(config(temp.path(), &[quota(0), quota(0)])).unwrap();
    let tier = engine.tier(1).unwrap();
    let start = (now() - 10_000) / 60 * 60;
    let mut collector = collect(&tier, 1, 60);
    let of_a_minute = |sample: nd_storage::Sample| nd_storage::Sample {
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

/// Ids are only counted up: one near the end of its range, from a damaged journal, must not stop the writer.
#[test]
fn a_transaction_id_at_the_end_of_its_range_does_not_stop_writing() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    engine.shutdown();
    drop((engine, tier));

    let damaged = Transaction {
        id: u64::MAX - 1,
        extent_offset: 4096,
        extent_size: 512,
        descriptors: Vec::new(),
    };
    let journal = TierDir::new(temp.path().join("dbengine"), false).file(FileKind::Journal, 1);
    let mut bytes = fs::read(&journal).unwrap();
    bytes.extend(damaged.encode());
    fs::write(&journal, bytes).unwrap();

    let start = now() - 1000;
    let (engine, tier) = open(config(temp.path(), &[quota(0)]));
    let mut collector = collect(&tier, 0, 1);
    for time in start..start + 100 {
        collector.store(gauge(time, small(time)));
    }
    assert!(collector.finish());
    engine.shutdown();
    drop((engine, tier));

    let (_engine, tier) = open(config(temp.path(), &[quota(0)]));
    let value = |time| small(time);
    same(
        &values(&tier, 0, 0, i64::MAX),
        &expect(start, start + 99, value),
        "after a restart",
    );
}
