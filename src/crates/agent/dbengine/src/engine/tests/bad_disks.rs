// SPDX-License-Identifier: GPL-3.0-or-later
//! Disks that have errors or hang: collection goes on, and what was lost is counted.

use std::fs;

use nd_base::now_s;

use super::*;
use crate::format::FileKind;
use crate::format::files::faults::{self, Broken, Fault};

#[test]
fn files_that_cannot_be_created_opened_or_read_are_counted() {
    let temp = tempfile::tempdir().unwrap();
    let start = now_s() - 10_000;
    let errors = |engine: &Engine| {
        let tier = of_tier(engine);
        (tier.open_errors, tier.read_errors)
    };
    let dir = {
        let (engine, tier, dir) = open(temp.path());
        // the first file fails, and a directory in the way of the second stops also the root user
        let next = dir.join(FileKind::Datafile.file_name(2));
        fs::create_dir(&next).unwrap();
        let broken = Broken::new(&dir, Fault::Write(faults::DISK_BROKEN));
        a_batch(&tier, start, 1.0);
        engine.flush();
        drop(broken);
        assert!(errors(&engine).0 > 0 && errors(&engine).1 == 0);
        fs::remove_dir(&next).unwrap();
        wait_until("the pages are written", || {
            engine.flush();
            of_tier(&engine).dirty_bytes == 0
        });
        dir
    };
    let (engine, tier, _) = open(temp.path());
    assert_eq!(errors(&engine), (0, 0));
    let datafile = dir.join(FileKind::Datafile.file_name(2));
    let kept = temp.path().join("kept");
    fs::rename(&datafile, &kept).unwrap();
    assert!(points(&tier, 1).is_empty());
    let (opened, read) = errors(&engine);
    assert!(opened > 0 && read == 0);
    fs::rename(&kept, &datafile).unwrap();

    let broken = Broken::new(&dir, Fault::Read(faults::DISK_BROKEN));
    assert!(points(&tier, 1).is_empty());
    drop(broken);
    let (_, read) = errors(&engine);
    assert!(read > 0);
    assert_eq!(of_tier(&engine).extents_read, 0);
    assert_eq!(points(&tier, 1).len(), 10);
    assert_eq!(errors(&engine), (opened, read));
    assert_eq!(of_tier(&engine).extents_read, 1);
}

/// Collects far more than fits into memory while the disk has a fault, then lets the disk work again.
fn collection_goes_on(fault: Fault, state: WriterState) {
    in_time("collection", move || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 100_000;
        a_batch(&tier, start, 1.0);
        engine.flush();

        let broken = Broken::new(&dir, fault);
        let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
        for time in start + 10..start + 20_010 {
            for collector in &mut collectors {
                collector.store(sample(time, 2.0));
            }
        }
        let statistics = of_tier(&engine);
        // A broken disk is waited for, 100 ms at a time, only until it is known to be broken, which takes a second at most.
        // Waiting at each page would be two thousand waits.
        let waits = statistics.collection_waits;
        assert!(waits <= 20, "{waits}");
        assert_eq!(statistics.writer, state);
        assert!(statistics.pages_lost > 1000, "{statistics:?}");
        let all = engine.statistics();
        let room = all.hot_bytes.max(1 << 20);
        // one page per collector above the limit, at most
        assert!(all.dirty_bytes < room * 5 / 4 + (1 << 20), "{all:?}");
        // the newest samples are still there
        let newest = values(&tier, 7);
        assert_eq!(newest.last(), Some(&(start + 20_009, 2.0)));
        assert!(newest.len() > 1000, "{}", newest.len());

        drop(broken);
        wait_until("the writer works", || {
            engine.flush();
            of_tier(&engine).writer == WriterState::Working
        });
        lose_nothing(&engine);
        let lost = of_tier(&engine).pages_lost;
        for time in start + 20_010..start + 23_000 {
            for collector in &mut collectors {
                collector.store(sample(time, 3.0));
            }
        }
        drop(collectors);
        let expected = values(&tier, 7);
        engine.flush();
        assert_eq!(of_tier(&engine).pages_lost, lost);
        assert_eq!(engine.statistics().dirty_bytes, 0);
        drop((engine, tier));
        let (_engine, tier, _) = open(temp.path());
        assert_eq!(values(&tier, 7), expected);
    });
}

#[test]
fn collection_goes_on_while_the_disk_has_errors() {
    collection_goes_on(Fault::Write(faults::DISK_BROKEN), WriterState::Failing);
}

#[test]
fn collection_goes_on_while_the_disk_hangs() {
    collection_goes_on(Fault::HangWrite, WriterState::Stalled);
}

#[test]
fn a_disk_that_fails_for_a_short_time_loses_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    let broken = Broken::new(&dir, Fault::Write(faults::DISK_BROKEN));
    a_batch(&tier, start, 1.0);
    engine.flush();
    let statistics = of_tier(&engine);
    assert!(statistics.write_errors > 0 && statistics.dirty_bytes > 0);
    drop(broken);
    // by itself
    wait_until("the pages are written", || {
        of_tier(&engine).dirty_bytes == 0
    });
    assert_eq!(of_tier(&engine).pages_lost, 0);
    drop((engine, tier));
    let (_engine, tier, _) = open(temp.path());
    assert_eq!(values(&tier, 108).len(), 10);
}

#[test]
fn a_disk_that_failed_is_tried_again_for_the_next_page() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    let broken = Broken::new(&dir, Fault::Write(faults::DISK_BROKEN));
    a_batch(&tier, start, 1.0);
    engine.flush();
    for metric in 0..METRICS {
        tier.delete_retention(&id(metric));
    }
    wait_until("the deleted pages are gone", || {
        let queue = lock(&engine.tiers[0].queue);
        queue.unwritten() == 0
    });
    assert_eq!(of_tier(&engine).writer, WriterState::Failing);
    drop(broken);
    // the checks of the files would wake the writer too, a minute after the start
    *lock(&engine.stop.0) = true;
    engine.stop.1.notify_all();
    // The writer has nothing to do now, and sleeps. If this is too short for it, the test only shows less.
    thread::sleep(Duration::from_millis(100));
    a_batch(&tier, start, 1.0);
    wait_until("the disk works", || {
        of_tier(&engine).writer == WriterState::Working
    });
    engine.flush();
    assert_eq!(values(&tier, 5).len(), 10);
    let statistics = of_tier(&engine);
    assert_eq!((statistics.pages_lost, statistics.dirty_bytes), (0, 0));
}

#[test]
fn a_tier_that_hangs_does_not_slow_the_others() {
    in_time("collection", move || {
        let temp = tempfile::tempdir().unwrap();
        let engine = Engine::open(config(temp.path(), 2)).unwrap();
        engine.shared.least_room.store(0, Relaxed);
        let [good, bad] = [0, 1].map(|tier| engine.tier(tier).unwrap());
        let _broken = Broken::new(&temp.path().join("dbengine-tier1"), Fault::HangWrite);
        let start = now_s() - 100_000;
        let mut collectors: Vec<_> = (0..METRICS)
            .map(|n| (collect(&good, n), collect(&bad, n)))
            .collect();
        for time in start..start + 10_000 {
            for (good, bad) in &mut collectors {
                good.store(sample(time, 1.0));
                bad.store(sample(time, 1.0));
            }
            // the good disk may be busy: only what the other does to this tier counts
            if time % 500 == 0 {
                engine.tiers[0].flush();
            }
        }
        engine.tiers[0].flush();
        let tiers = engine.statistics().tiers;
        assert_eq!(
            (tiers[0].pages_lost, tiers[0].writer),
            (0, WriterState::Working)
        );
        assert!(tiers[1].pages_lost > 100);
    });
}

#[test]
fn a_counter_does_not_wait_for_a_disk_that_hangs() {
    // so many that the test hangs when each of them waits for the disk
    const COUNTERS: u128 = 1000;
    in_time("collection", move || {
        let temp = tempfile::tempdir().unwrap();
        let start = now_s() - 10_000;
        {
            let (engine, tier, _) = open(temp.path());
            lose_nothing(&engine);
            for metric in 0..COUNTERS {
                let mut collector = collect(&tier, metric);
                for time in start..start + 10 {
                    collector.store(rate(time, 1.0));
                }
            }
        }
        let (engine, tier, dir) = open(temp.path());
        lose_nothing(&engine);
        let broken = Broken::new(&dir, Fault::HangRead);
        let mut collectors: Vec<_> = (0..COUNTERS).map(|n| collect(&tier, n)).collect();
        for time in start + 10..start + 20 {
            for collector in &mut collectors {
                collector.store(rate(time, 1.0));
            }
        }
        // the first one has waited in vain, so the others do not
        assert!(engine.tiers[0].slow_counters.load(Relaxed));
        drop(broken);
        let mut time = start + 20;
        wait_until("the counters are read", || {
            for collector in &mut collectors {
                collector.store(rate(time, 1.0));
            }
            time += 1;
            let is_known = |metric| {
                let last = points(&tier, metric).pop().unwrap();
                last.flags.contains(SnFlags::COUNTER_VALUE_VALID)
            };
            (0..COUNTERS).all(is_known)
        });
        // the counters go on as if nothing had been
        for metric in 0..COUNTERS {
            let points = points(&tier, metric);
            assert_eq!(points.len() as Seconds, time - start);
            let counter = points.last().unwrap().counter;
            assert_eq!(counter, (time - start) as f64, "metric {metric}");
        }
    });
}
