// SPDX-License-Identifier: GPL-3.0-or-later
//! What the engine does when the disk fails or hangs, when a callback misbehaves, and when others use it wrongly.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::mpsc;

use nd_base::{Microseconds, SnFlags, StoragePoint, now_s};
use nd_storage::{Collector, Priority, Sample};

use super::file::DataFile;
use super::*;
use crate::format::FileKind;
use crate::format::files::faults::{self, Fault};

/// The pages of 109 metrics fill an extent.
const METRICS: u128 = 109;

/// A disk with a fault until this is dropped, so that a test that fails does not wait for it.
struct Broken(PathBuf);

impl Broken {
    fn new(dir: &Path, fault: Fault) -> Self {
        faults::set(dir, Some(fault));
        Self(dir.to_owned())
    }
}

impl Drop for Broken {
    fn drop(&mut self) {
        faults::set(&self.0, None);
    }
}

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
    Sample {
        end_time: time as Microseconds * 1_000_000,
        sum: value,
        min: value,
        max: value,
        count: 1,
        anomaly_count: 0,
        flags: SnFlags::NOT_ANOMALOUS,
    }
}

fn rate(time: Seconds, value: f64) -> Sample {
    Sample {
        flags: SnFlags::NOT_ANOMALOUS.with(SnFlags::COUNTER_SOURCE),
        ..sample(time, value)
    }
}

fn collect(tier: &Arc<dyn Tier>, metric: u128) -> Box<dyn Collector> {
    tier.metric_or_create(&id(metric), 1, 0)
        .collect(1, &tier.group(0))
}

fn points(tier: &Arc<dyn Tier>, metric: u128) -> Vec<StoragePoint> {
    let Some(metric) = tier.metric(&id(metric)) else {
        return Vec::new();
    };
    let mut cursor = metric.query(0, Seconds::MAX, Priority::Normal);
    std::iter::from_fn(|| cursor.next()).collect()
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

fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `work` in another thread, so that a test for a deadlock ends.
fn in_time<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(work()));
    receiver
        .recv_timeout(Duration::from_secs(60))
        .unwrap_or_else(|_| panic!("it hangs: {what}"))
}

fn of_tier(engine: &Engine) -> IoStatistics {
    engine.statistics().tiers[0]
}

// ---- the counters of failures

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
        faults::set(&dir, Some(Fault::Write(faults::DISK_BROKEN)));
        a_batch(&tier, start, 1.0);
        engine.flush();
        faults::set(&dir, None);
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

    faults::set(&dir, Some(Fault::Read(faults::DISK_BROKEN)));
    assert!(points(&tier, 1).is_empty());
    faults::set(&dir, None);
    let (_, read) = errors(&engine);
    assert!(read > 0);
    assert_eq!(of_tier(&engine).extents_read, 0);
    assert_eq!(points(&tier, 1).len(), 10);
    assert_eq!(errors(&engine), (opened, read));
    assert_eq!(of_tier(&engine).extents_read, 1);
}

// ---- a small cache

#[test]
fn a_small_cache_costs_no_samples() {
    for page_cache_bytes in [0, 64 << 10] {
        let temp = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineConfig {
            page_cache_bytes,
            ..config(temp.path(), 2)
        })
        .unwrap();
        let start = now_s() - 10_000;
        thread::scope(|scope| {
            for part in 0..4 {
                let tiers = [engine.tier(0).unwrap(), engine.tier(1).unwrap()];
                scope.spawn(move || {
                    let mut collectors: Vec<_> = (part * 1000..(part + 1) * 1000)
                        .flat_map(|metric| tiers.each_ref().map(|tier| collect(tier, metric)))
                        .collect();
                    for time in start..start + 500 {
                        for collector in &mut collectors {
                            collector.store(sample(time, 1.0));
                        }
                    }
                    // all pages at once
                });
            }
        });
        engine.flush();
        for tier in engine.statistics().tiers {
            assert_eq!((tier.pages_lost, tier.samples_lost), (0, 0));
        }
        let tier = engine.tier(0).unwrap();
        for metric in (0..4000).step_by(97) {
            assert_eq!(points(&tier, metric).len(), 500);
        }
    }
}

// ---- panics

#[test]
fn a_panic_in_the_writer_costs_one_extent() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    a_batch(&tier, start, 1.0);
    engine.flush();
    faults::set(&dir, Some(Fault::Panic));
    a_batch(&tier, start + 10, 2.0);
    engine.flush();
    let statistics = of_tier(&engine);
    assert_eq!(statistics.writer_panics, 1);
    assert_eq!(u128::from(statistics.pages_lost), METRICS);
    assert_eq!(u128::from(statistics.samples_lost), METRICS * 10);
    assert_eq!(tier.retention(&id(5)).unwrap().last, start + 9);

    a_batch(&tier, start + 20, 3.0);
    engine.flush();
    let statistics = of_tier(&engine);
    assert_eq!(statistics.writer, WriterState::Working);
    assert_eq!(u128::from(statistics.pages_lost), METRICS);
    assert_eq!(engine.statistics().dirty_bytes, 0);
    drop((engine, tier));
    let (engine, tier, _) = open(temp.path());
    let kept: Vec<_> = values(&tier, 5).iter().map(|(_, value)| *value).collect();
    assert_eq!(kept, [[1.0; 10], [3.0; 10]].concat());
    engine.shutdown();
    assert_eq!(of_tier(&engine).writer, WriterState::Ended);
}

#[test]
fn a_panic_after_the_write_leaves_nothing_to_wait_for() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    faults::set(&dir, Some(Fault::PanicInPublish));
    a_batch(&tier, start, 1.0);
    let engine = in_time("flush", move || {
        engine.flush();
        engine
    });
    let statistics = of_tier(&engine);
    assert_eq!(statistics.writer_panics, 1);
    assert_eq!(u128::from(statistics.pages_lost), METRICS);
    assert_eq!(statistics.dirty_bytes, 0);
    a_batch(&tier, start + 10, 2.0);
    let shutdown = move || {
        engine.shutdown();
        engine
    };
    let engine = in_time("shutdown", shutdown);
    assert_eq!(u128::from(of_tier(&engine).pages_lost), METRICS);
}

#[test]
fn a_panic_in_a_write_of_several_extents_costs_only_what_has_caused_it() {
    let temp = tempfile::tempdir().unwrap();
    let (mut engine, tier, dir) = open(temp.path());
    // the pages of a round fit
    engine.shared.least_room.store(queue::LEAST_ROOM, Relaxed);
    let start = now_s() - 1_000_000;
    let mut batches = 0;
    // until the builders were fast enough for a write of several
    while of_tier(&engine).writer_panics == 0 {
        assert!(batches < 4000);
        faults::set(&dir, Some(Fault::HangWrite));
        for _ in 0..40 {
            a_batch(&tier, start + batches * 10, 1.0);
            batches += 1;
        }
        assert_eq!(of_tier(&engine).pages_lost, 0);
        // one extent of this test fits
        faults::set(&dir, Some(Fault::PanicAbove(16 << 10)));
        engine = in_time("flush", move || {
            engine.flush();
            engine
        });
    }
    faults::set(&dir, None);
    let statistics = of_tier(&engine);
    assert_eq!((statistics.pages_lost, statistics.dirty_bytes), (0, 0));
    drop((engine, tier));
    let (_engine, tier, _) = open(temp.path());
    assert_eq!(values(&tier, 5).len(), batches as usize * 10);
}

fn panics_once() -> Option<u64> {
    static CALLED: AtomicBool = AtomicBool::new(false);
    assert!(CALLED.swap(true, Relaxed), "the first call fails");
    None
}

#[test]
fn a_panic_in_the_maintenance_does_not_end_it() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig {
        available_memory: panics_once,
        ..config(temp.path(), 1)
    })
    .unwrap();
    let tier = engine.tier(0).unwrap();
    let before = engine.statistics().cache.capacity;
    // the cache grows with what is collected
    let mut collectors: Vec<_> = (0..5000).map(|n| collect(&tier, n)).collect();
    let time = now_s();
    for collector in &mut collectors {
        collector.store(sample(time, 1.0));
    }
    wait_until("the cache grows", || {
        engine.statistics().cache.capacity > before
    });
}

// ---- memory

#[test]
fn the_memory_of_collected_pages_is_exact() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, _) = open(temp.path());
    let start = now_s() - 30_000;
    let mut collector = collect(&tier, 1);
    let mut largest = 0;
    for time in start..start + 20_000 {
        // a reader holds the page while the sample arrives
        let metric = tier.metric(&id(1)).unwrap();
        let mut cursor = metric.query(time - 5, time, Priority::Synchronous);
        let _ = cursor.next();
        collector.store(sample(time, 1.0));
        largest = largest.max(engine.statistics().hot_bytes);
    }
    // a page has 4 KiB of samples, and a copy that grows can have room for twice as many
    assert!((1000..9000).contains(&largest), "{largest}");
    drop(collector);
    assert_eq!(engine.statistics().hot_bytes, 0);
    engine.flush();
    assert_eq!(engine.statistics().dirty_bytes, 0);
}

// ---- disks

/// Stores one sample of each collector. Only a sample that starts a page waits for the writer, for 100 ms at most, so
/// beyond these waits the round has `slack`, which is what a loaded machine needs to wake a thread. The clock is read
/// around the round: where reading it is slow, reading it around each sample takes longer than all the samples.
fn store_round(
    engine: &Engine,
    collectors: &mut [Box<dyn Collector>],
    slack: Duration,
    sample: impl Fn(usize) -> Sample,
) {
    let waits = || engine.tiers[0].counters.collection_waits.load(Relaxed);
    let (waits_before, began) = (waits(), Instant::now());
    for (n, collector) in collectors.iter_mut().enumerate() {
        collector.store(sample(n));
    }
    let (took, waited) = (began.elapsed(), waits() - waits_before);
    let allowed = slack + Duration::from_millis(100) * waited as u32;
    assert!(took < allowed, "{took:?} with {waited} waits");
}

/// Collects far more than fits into memory while the disk has a fault, then lets the disk work again.
fn collection_goes_on(fault: Fault, state: WriterState) {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 100_000;
    a_batch(&tier, start, 1.0);
    engine.flush();

    let broken = Broken::new(&dir, fault);
    let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
    for time in start + 10..start + 20_010 {
        let slack = Duration::from_millis(600);
        store_round(&engine, &mut collectors, slack, |_| sample(time, 2.0));
    }
    let statistics = of_tier(&engine);
    // A broken disk is waited for only until it is known to be broken, which takes a second at most. Waiting at each
    // page would be two thousand waits.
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
}

#[test]
fn collection_goes_on_while_the_disk_has_errors() {
    collection_goes_on(Fault::Write(faults::DISK_BROKEN), WriterState::Failing);
}

#[test]
fn collection_goes_on_while_the_disk_is_full() {
    collection_goes_on(Fault::Write(faults::DISK_FULL), WriterState::Failing);
}

#[test]
fn collection_goes_on_while_the_disk_hangs() {
    collection_goes_on(Fault::HangWrite, WriterState::Stalled);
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

/// Ends all collectors, and returns how long that took.
fn end_all(collectors: Vec<Vec<Box<dyn Collector>>>) -> Duration {
    let began = Instant::now();
    thread::scope(|scope| {
        for part in collectors {
            scope.spawn(move || drop(part));
        }
    });
    began.elapsed()
}

#[test]
fn the_end_of_many_metrics_loses_nothing_and_waits_for_nobody() {
    for fault in [Fault::SlowWrite(10 << 20), Fault::HangWrite] {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 100_000;
        let ending = many_open_pages(&tier, 10_000, start);
        let before = engine.shared.unsaved();
        assert!(before > 10 << 20, "{before}");
        let mut going_on: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
        for collector in &mut going_on {
            collector.store(sample(start, 1.0));
        }

        let broken = Broken::new(&dir, fault);
        let took = end_all(ending);
        // at 100 ms for each page it would be minutes
        assert!(took < Duration::from_secs(5), "{took:?}");
        // others start and end pages all the time
        for time in start + 1..start + 5000 {
            for collector in &mut going_on {
                collector.store(sample(time, 1.0));
            }
        }
        assert_eq!(of_tier(&engine).pages_lost, 0, "{fault:?}");
        drop(broken);
        drop(going_on);
        engine.flush();
        assert_eq!(engine.statistics().dirty_bytes, 0);
        // the memory of that time is not for ever
        let (most, _) = engine.shared.limits();
        assert!(most < 2 << 20, "{most}");
        drop((engine, tier));
        let (_engine, tier, _) = open(temp.path());
        for metric in (1000..11_000).step_by(97) {
            assert_eq!(values(&tier, metric).len(), 100, "metric {metric}");
        }
        assert_eq!(values(&tier, 1).len(), 5000);
    }
}

#[test]
fn the_memory_has_a_limit_after_many_metrics_ended() {
    for fault in [Fault::SlowWrite(1 << 20), Fault::HangWrite] {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 100_000;
        let ending = many_open_pages(&tier, 1500, start);
        let peak = engine.shared.unsaved();
        let _broken = Broken::new(&dir, fault);
        end_all(ending);
        // more than fits, by metrics that take little at a time
        let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
        let mut largest = 0;
        for time in start..start + 30_000 {
            let slack = Duration::from_secs(2);
            store_round(&engine, &mut collectors, slack, |n| {
                sample(time, noise(time, n))
            });
            largest = largest.max(engine.shared.unsaved());
        }
        // what was collected, once more for the disk, a quarter of it, and pages of the last second
        let limit = peak * 9 / 4 + (1 << 20);
        assert!(largest < limit, "{largest} of {limit}");
        let statistics = of_tier(&engine);
        if fault == Fault::HangWrite {
            assert!(statistics.pages_lost > 100, "{statistics:?}");
        } else {
            assert!(statistics.collection_waits > 0, "{statistics:?}");
        }
        let last = start + 29_999;
        assert_eq!(values(&tier, 7).last(), Some(&(last, noise(last, 7))));
    }
}

#[test]
fn a_disk_that_fails_for_a_short_time_loses_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    faults::set(&dir, Some(Fault::Write(faults::DISK_BROKEN)));
    a_batch(&tier, start, 1.0);
    engine.flush();
    let statistics = of_tier(&engine);
    assert!(statistics.write_errors > 0 && statistics.dirty_bytes > 0);
    faults::set(&dir, None);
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
    faults::set(&dir, Some(Fault::Write(faults::DISK_BROKEN)));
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
    faults::set(&dir, None);
    // the writer has nothing to do now
    thread::sleep(Duration::from_millis(100));
    let began = Instant::now();
    a_batch(&tier, start, 1.0);
    wait_until("the disk works", || {
        of_tier(&engine).writer == WriterState::Working
    });
    // not only at the next check of the files
    assert!(began.elapsed() < Duration::from_secs(15), "{began:?}");
    engine.flush();
    assert_eq!(values(&tier, 5).len(), 10);
    let statistics = of_tier(&engine);
    assert_eq!((statistics.pages_lost, statistics.dirty_bytes), (0, 0));
}

#[test]
fn a_tier_that_hangs_does_not_slow_the_others() {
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
    }
    let tiers = engine.statistics().tiers;
    assert_eq!(
        (tiers[0].pages_lost, tiers[0].writer),
        (0, WriterState::Working)
    );
    assert!(tiers[1].pages_lost > 100);
}

#[test]
fn a_counter_does_not_wait_for_a_disk_that_hangs() {
    let temp = tempfile::tempdir().unwrap();
    let start = now_s() - 10_000;
    {
        let (_engine, tier, _) = open(temp.path());
        for metric in 0..20 {
            let mut collector = collect(&tier, metric);
            for time in start..start + 10 {
                collector.store(rate(time, 1.0));
            }
        }
    }
    let (engine, tier, dir) = open(temp.path());
    faults::set(&dir, Some(Fault::HangRead));
    let mut collectors: Vec<_> = (0..20).map(|n| collect(&tier, n)).collect();
    let began = Instant::now();
    for time in start + 10..start + 20 {
        for collector in &mut collectors {
            collector.store(rate(time, 1.0));
        }
    }
    // only the first one waits
    assert!(began.elapsed() < Duration::from_secs(1), "{began:?}");
    faults::set(&dir, None);
    thread::sleep(Duration::from_millis(300));
    for time in start + 20..start + 30 {
        for collector in &mut collectors {
            collector.store(rate(time, 1.0));
        }
    }
    // the counters go on as if nothing had been
    for metric in 0..20 {
        let points = points(&tier, metric);
        assert_eq!(points.len(), 30);
        let last = points.last().unwrap();
        assert!(last.flags.contains(SnFlags::COUNTER_VALUE_VALID));
        assert_eq!(last.counter, 30.0, "metric {metric}");
    }
    drop(engine);
}

// ---- the end

#[test]
fn a_shutdown_with_a_limit_does_not_wait_for_a_disk_that_hangs() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    faults::set(&dir, Some(Fault::HangWrite));
    a_batch(&tier, start, 1.0);
    a_batch(&tier, start + 10, 1.0);
    let mut collector = collect(&tier, 500);
    collector.store(sample(start, 1.0));
    let began = Instant::now();
    let given_up = engine.shutdown_within(Duration::from_millis(200));
    assert!(began.elapsed() < Duration::from_secs(3), "{began:?}");
    assert_eq!(u128::from(given_up), 2 * METRICS + 1);
    // others hear the same, and none waits for what was given up
    assert_eq!(engine.shutdown_within(Duration::ZERO), given_up);
    let engine = in_time("a flush after the end", move || {
        engine.flush();
        engine
    });
    drop(engine);
    // the writer that is left behind could still write
    let again = Engine::open(config(temp.path(), 1));
    assert!(matches!(again, Err(OpenError::Locked { tier: 0, .. })));
    faults::set(&dir, None);
    wait_until("the lock is free", || {
        Engine::open(config(temp.path(), 1)).is_ok()
    });
}

#[test]
fn a_second_shutdown_has_its_own_limit() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    let broken = Broken::new(&dir, Fault::HangWrite);
    a_batch(&tier, start, 1.0);
    a_batch(&tier, start + 10, 1.0);
    let mut collector = collect(&tier, 500);
    collector.store(sample(start, 1.0));
    let pages = 2 * METRICS as u64 + 1;
    let millis = Duration::from_millis;
    thread::scope(|scope| {
        let first = scope.spawn(|| engine.shutdown_within(Duration::from_secs(60)));
        wait_until("the first one is at it", || lock(&engine.threads).is_none());
        let began = Instant::now();
        assert_eq!(engine.shutdown_within(millis(200)), pages);
        let long = Duration::from_secs(60);
        assert_eq!(engine.shutdown_while_writing(millis(200), long), pages);
        assert!(began.elapsed() < Duration::from_secs(5), "{began:?}");
        let third = scope.spawn(|| engine.shutdown_within(Duration::from_secs(60)));
        drop(broken);
        assert_eq!(first.join().unwrap(), 0);
        assert_eq!(third.join().unwrap(), 0);
    });
    assert_eq!(engine.shutdown_within(Duration::ZERO), 0);
}

#[test]
fn a_shutdown_ends_when_the_disk_has_errors() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    faults::set(&dir, Some(Fault::Write(faults::DISK_BROKEN)));
    for batch in 0..20 {
        a_batch(&tier, start + batch * 10, 1.0);
    }
    let began = Instant::now();
    engine.shutdown();
    assert!(began.elapsed() < Duration::from_secs(10), "{began:?}");
    assert_eq!(u128::from(of_tier(&engine).pages_lost), 20 * METRICS);
}

#[test]
fn a_shutdown_with_time_left_stores_everything() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, _) = open(temp.path());
    let start = now_s() - 10_000;
    a_batch(&tier, start, 1.0);
    assert_eq!(engine.shutdown_within(Duration::from_secs(60)), 0);
    drop((engine, tier));
    let (_engine, tier, _) = open(temp.path());
    assert_eq!(values(&tier, 3).len(), 10);
}

#[test]
fn a_shutdown_takes_its_time_while_the_disk_gets_on() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 100_000;
    drop(many_open_pages(&tier, 5000, start));
    let _open = many_open_pages(&tier, 5000, start + 1000);
    let broken = Broken::new(&dir, Fault::SlowWrite(1 << 20));
    let began = Instant::now();
    let patience = Duration::from_secs(2);
    let lost = engine.shutdown_while_writing(patience, Duration::from_secs(60));
    assert_eq!(lost, 0);
    assert!(began.elapsed() > patience, "{began:?}");
    drop(broken);
    assert_eq!(engine.statistics().dirty_bytes, 0);
    drop((engine, tier));
    let (_engine, tier, _) = open(temp.path());
    for metric in (1000..6000).step_by(97) {
        assert_eq!(values(&tier, metric).len(), 200, "metric {metric}");
    }
}

#[test]
fn a_very_slow_disk_gets_on_too() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let _open = many_open_pages(&tier, 1500, now_s() - 100_000);
    let _broken = Broken::new(&dir, Fault::SlowWrite(150 << 10));
    let began = Instant::now();
    let patience = Duration::from_millis(2500);
    let lost = engine.shutdown_while_writing(patience, Duration::from_secs(60));
    assert_eq!(lost, 0);
    // the first write alone takes longer
    assert!(began.elapsed() > patience, "{began:?}");
}

#[test]
fn a_shutdown_gives_up_a_disk_that_hangs_or_takes_too_long() {
    for (fault, patience, limit) in [
        (Fault::HangWrite, 300, 60_000),
        (Fault::SlowWrite(512 << 10), 60_000, 3000),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let _open = many_open_pages(&tier, 10_000, now_s() - 100_000);
        let _broken = Broken::new(&dir, fault);
        let began = Instant::now();
        let millis = Duration::from_millis;
        let lost = engine.shutdown_while_writing(millis(patience), millis(limit));
        assert!(began.elapsed() < Duration::from_secs(10), "{began:?}");
        // each page is stored or told as lost, but those that the writer has can still be stored
        let stored = of_tier(&engine).extents_written * 109;
        assert!(lost + stored >= 10_000, "{lost} and {stored}");
        assert_eq!(lost == 10_000, fault == Fault::HangWrite, "{lost}");
    }
}

// ---- callbacks

/// Collects until files are rotated, for callbacks on rotation.
fn rotate(tier: &Arc<dyn Tier>, is_done: &AtomicUsize) {
    let start = now_s() - 1_000_000;
    let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(tier, n)).collect();
    let mut time = start;
    while is_done.load(Relaxed) == 0 && time < start + 200_000 {
        for (n, collector) in collectors.iter_mut().enumerate() {
            let noise = (time * 7919 + n as i64 * 104_729) % 9_999_991;
            collector.store(sample(time, noise as f64));
        }
        time += 1;
    }
    // an engine that has ended takes samples faster than the disk takes its last files
    wait_until("rotation", || is_done.load(Relaxed) > 0);
}

fn rotating(dir: &Path, on_rotation: impl Fn(usize) + Send + Sync + 'static) -> Engine {
    Engine::open(EngineConfig {
        tiers: vec![TierConfig {
            max_disk_bytes: 3 << 20,
            max_retention: None,
        }],
        on_rotation: Some(Arc::new(on_rotation)),
        ..config(dir, 1)
    })
    .unwrap()
}

#[test]
fn a_callback_may_wait_for_the_engine() {
    let temp = tempfile::tempdir().unwrap();
    let place: Arc<Mutex<Option<std::sync::Weak<Engine>>>> = Arc::default();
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
    Engine::open(config(temp.path(), 1)).unwrap();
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
        let first = now_s() - 900_000;
        for round in 0..2 {
            rotate(&tier, &AtomicUsize::new(1));
            // later than the round before, or its samples are refused
            let start = first + round * 30_000;
            let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
            for time in start..start + 30_000 {
                for (n, collector) in collectors.iter_mut().enumerate() {
                    let noise = (time * 7919 + n as i64 * 104_729) % 9_999_991;
                    collector.store(sample(time, noise as f64));
                }
            }
        }
        let newest = values(&tier, 7).last().map(|(time, _)| *time);
        assert_eq!(newest, Some(first + 59_999));
        // files are deleted behind collection, which can be far ahead
        wait_until("files are deleted", || of_tier(&engine).files_deleted > 2);
        let statistics = of_tier(&engine);
        assert_eq!((statistics.writer_panics, statistics.pages_lost), (0, 0));
        drop(engine);
    });
    assert_eq!(calls.load(Relaxed), 2);
}

// ---- retention

#[test]
fn a_page_that_is_lost_leaves_no_retention() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    let mut collector = collect(&tier, 1);
    (start..start + 10).for_each(|time| collector.store(sample(time, 1.0)));
    drop(collector);
    engine.flush();
    faults::set(&dir, Some(Fault::Write(faults::DISK_FULL)));
    for metric in [1, 2] {
        let mut collector = collect(&tier, metric);
        (start + 10..start + 20).for_each(|time| collector.store(sample(time, 1.0)));
    }
    let retention = tier.retention(&id(1)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 19));
    // it gives up
    engine.tiers[0].shared.dirty_bytes[0].fetch_add(1 << 30, Relaxed);
    engine.tiers[0].wait_for_room();
    engine.tiers[0].shared.dirty_bytes[0].fetch_sub(1 << 30, Relaxed);
    assert_eq!(of_tier(&engine).pages_lost, 2);
    let retention = tier.retention(&id(1)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 9));
    assert_eq!(tier.retention(&id(2)), None);
    // without samples and without users, it is forgotten
    assert!(tier.metric(&id(2)).is_none());
    faults::set(&dir, None);
}

/// Some indexed files with the metrics 0 to 108, of which the first has the metric 1000 too.
fn indexed_files(dir: &Path) -> Vec<Arc<DataFile>> {
    let start = now_s() - 100_000;
    let engine = Engine::open(EngineConfig {
        tiers: vec![TierConfig {
            max_disk_bytes: 40 << 20,
            max_retention: None,
        }],
        ..config(dir, 1)
    })
    .unwrap();
    let tier = engine.tier(0).unwrap();
    let mut early = collect(&tier, 1000);
    // before all others, whatever file their first pages are in
    (0..3).for_each(|i| early.store(sample(start - 5000 + i, 1.0)));
    drop(early);
    let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
    for time in start..start + 8000 {
        for (n, collector) in collectors.iter_mut().enumerate() {
            let noise = (time * 7919 + n as i64 * 104_729) % 9_999_991;
            collector.store(sample(time, noise as f64));
        }
    }
    drop(collectors);
    engine.flush();
    engine.check_files();
    engine.flush();
    let files = engine.tiers[0].files().to_vec();
    assert!(files.len() > 4 && files[..4].iter().all(|file| file.is_sealed()));
    files
}

#[test]
fn an_index_that_cannot_be_read_forgets_no_metric_and_keeps_no_other() {
    for damaged in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        indexed_files(temp.path());
        let engine = Engine::open(EngineConfig {
            tiers: vec![TierConfig {
                max_disk_bytes: 40 << 20,
                max_retention: None,
            }],
            ..config(temp.path(), 1)
        })
        .unwrap();
        engine.flush();
        let tier = Arc::clone(&engine.tiers[0]);
        let files = tier.files();
        let first = |metric| {
            let entry = tier.registry.get(id(metric).as_bytes())?;
            tier.retention(&entry).map(|retention| retention.first)
        };
        let first_in = |file: &DataFile, metric| {
            let metrics = file.metrics().unwrap();
            let found = metrics
                .iter()
                .find(|(uuid, _)| uuid == id(metric).as_bytes());
            found.map(|(_, first)| *first)
        };
        assert_eq!(first(1000), files[0].first_time());
        let in_third = first_in(&files[2], 3);
        assert!(in_third.is_some());

        let second = tier.dir.file(FileKind::JournalV2, files[1].fileno);
        let kept = temp.path().join("kept");
        fs::rename(&second, &kept).unwrap();
        // a directory in its place is an error of the system, not a missing file
        match damaged {
            true => fs::write(&second, [0; 9000]).unwrap(),
            false => fs::create_dir(&second).unwrap(),
        }
        let lock = nd_sys::DirLock::take(temp.path());
        let mut writer = Writer {
            tier: Arc::clone(&tier),
            active: None,
            last_fileno: 100,
            next_transaction: 1000,
            unsure: Vec::new(),
            undeleted: Vec::new(),
            aging: Default::default(),
            settling: None,
            _lock: lock.unwrap().unwrap(),
        };
        writer.update_retention(&files[0], &files[1..]);
        if damaged {
            // what the file has is lost anyway
            assert_eq!((first(1000), first(3)), (None, in_third));
            assert!(writer.unsure.is_empty());
            continue;
        }
        let bound = files[1].first_time();
        // the one that ended before that file cannot be in it
        assert_eq!((first(1000), first(3)), (None, bound));
        tier.change_files(|files| {
            files.remove(0);
        });
        // later the file can be read
        fs::remove_dir(&second).unwrap();
        fs::rename(&kept, &second).unwrap();
        writer.settle_retention();
        assert_eq!((first(1000), first(3)), (None, first_in(&files[1], 3)));
        assert!(writer.unsure.is_empty());
    }
}

#[test]
fn a_journal_that_is_read_in_part_is_not_indexed_for_good() {
    let temp = tempfile::tempdir().unwrap();
    let files = indexed_files(temp.path());
    let dir = temp.path().join("dbengine");
    // the index is gone, and the journal has errors
    let index = dir.join(FileKind::JournalV2.file_name(files[1].fileno));
    fs::remove_file(&index).unwrap();
    let all = files[1].samples();
    faults::set(&dir, Some(Fault::Read(faults::DISK_BROKEN)));
    {
        let (engine, _, _) = open(temp.path());
        engine.check_files();
        engine.flush();
        assert!(!index.exists());
    }
    faults::set(&dir, None);
    let (engine, _, _) = open(temp.path());
    assert_eq!(engine.tiers[0].files()[1].samples(), all);
    assert!(index.exists());
}

/// Backup programs on Windows hold a file for minutes.
#[test]
fn a_pair_that_cannot_be_deleted_is_deleted_later() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, _, _) = open(temp.path());
    // a second tier whose writer does not run
    let dir = open::lock_tier(&engine.shared.config, 1).unwrap().unwrap();
    let mut writer = open::open_tier(&engine.shared, 1, dir).unwrap();
    let file = Arc::clone(&writer.tier.files()[0]);
    let [datafile, journal] =
        [FileKind::Datafile, FileKind::Journal].map(|kind| writer.tier.dir.file(kind, file.fileno));
    // no system deletes a directory as a file
    fs::remove_file(&datafile).unwrap();
    fs::create_dir(&datafile).unwrap();
    writer.delete(&file);
    assert_eq!(writer.undeleted, [file.fileno]);
    // a start of the daemon now finds a whole pair
    assert!(journal.exists());
    writer.delete_again();
    assert!(journal.exists());

    fs::remove_dir(&datafile).unwrap();
    writer.delete_again();
    assert!(!journal.exists() && writer.undeleted.is_empty());
}

// ---- order

#[test]
fn a_page_of_a_deleted_metric_takes_no_other_with_it() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    faults::set(&dir, Some(Fault::HangWrite));
    a_batch(&tier, start, 1.0);
    wait_until("the writer is at work", || {
        lock(&engine.tiers[0].queue).is_writing()
    });
    tier.delete_retention(&id(5));
    let mut collector = collect(&tier, 5);
    for time in start..start + 10 {
        collector.store(sample(time, 2.0));
    }
    drop(collector);
    faults::set(&dir, None);
    // the old page is written, the new one is not
    wait_until("the old page is written", || {
        !lock(&engine.tiers[0].queue).is_writing()
    });
    let expected: Vec<_> = (start..start + 10).map(|time| (time, 2.0)).collect();
    assert_eq!(values(&tier, 5), expected);
    engine.flush();
    let retention = tier.retention(&id(5)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 9));
}

#[test]
fn a_flush_does_not_wait_for_what_comes_later() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, _) = open(temp.path());
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        for thread in 0..4 {
            let (tier, done) = (&tier, &done);
            scope.spawn(move || {
                let mut collector = collect(tier, thread);
                let mut time = now_s() - 10_000_000;
                while !done.load(Relaxed) {
                    // each sample has its own page
                    collector.store(sample(time, 1.0));
                    collector.flush();
                    time += 1;
                }
            });
        }
        for _ in 0..20 {
            let closed = lock(&engine.tiers[0].queue).closed_pages();
            engine.flush();
            let queue = lock(&engine.tiers[0].queue);
            assert!(queue.oldest().is_none_or(|oldest| oldest > closed));
        }
        done.store(true, Relaxed);
    });
}

// ---- others that use it

#[test]
fn a_directory_has_one_engine() {
    let temp = tempfile::tempdir().unwrap();
    let (first, tier, _) = open(temp.path());
    let error = Engine::open(config(temp.path(), 1)).err().unwrap();
    assert!(
        matches!(error, OpenError::Locked { tier: 0, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("dbengine"), "{error}");
    first.shutdown();
    // whoever still reads does not keep the directory
    let second = Engine::open(config(temp.path(), 1)).unwrap();
    drop((first, tier));
    assert!(Engine::open(config(temp.path(), 1)).is_err());
    drop(second);
    // a tier above the first one is no less used
    let dir = temp.path().join("dbengine-tier1");
    fs::create_dir(&dir).unwrap();
    let _held = nd_sys::DirLock::take(&dir).unwrap().unwrap();
    let error = Engine::open(config(temp.path(), 3)).err().unwrap();
    assert!(
        matches!(error, OpenError::Locked { tier: 1, .. }),
        "{error}"
    );
}

#[test]
fn a_tier_that_cannot_be_opened_leaves_those_below_it() {
    let temp = tempfile::tempdir().unwrap();
    // a file where the directory should be
    fs::write(temp.path().join("dbengine-tier1"), "").unwrap();
    let engine = Engine::open(config(temp.path(), 3)).unwrap();
    assert_eq!(engine.tier_count(), 1);
    assert!(engine.tier(0).is_some() && engine.tier(1).is_none());
    let missing: Vec<_> = engine.missing_tiers().iter().map(|m| m.tier).collect();
    assert_eq!(missing, [1, 2]);
    // what they hold must not be taken for gone
    assert!(engine.hides_history());
    drop(engine);
    fs::rename(
        temp.path().join("dbengine-tier1"),
        temp.path().join("other"),
    )
    .unwrap();
    // an unfinished index that cannot be removed is no reason
    let dir = temp.path().join("dbengine");
    fs::create_dir(dir.join("journalfile-1-0000000009.njfv2.new")).unwrap();
    let engine = Engine::open(config(temp.path(), 3)).unwrap();
    assert_eq!((engine.tier_count(), engine.missing_tiers()), (3, &[][..]));
    assert!(!engine.hides_history());
    drop(engine);
    // fewer tiers than there are on disk is what was asked for
    let engine = Engine::open(config(temp.path(), 1)).unwrap();
    assert!(!engine.hides_history());
    drop(engine);
    // without tier 0 there is nothing to collect to
    fs::remove_dir_all(&dir).unwrap();
    fs::write(&dir, "").unwrap();
    let error = Engine::open(config(temp.path(), 3)).err().unwrap();
    assert!(matches!(error, OpenError::Tier { tier: 0, .. }), "{error}");
}

#[test]
fn a_second_collector_is_ignored_until_the_first_ends() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, _) = open(temp.path());
    let start = now_s() - 1000;
    let mut first = collect(&tier, 1);
    let mut second = tier.metric(&id(1)).unwrap().collect(10, &tier.group(0));
    for time in start..start + 10 {
        second.store(sample(time, 2.0));
        first.store(sample(time, 1.0));
        second.flush();
    }
    let expected: Vec<_> = (start..start + 10).map(|time| (time, 1.0)).collect();
    assert_eq!(values(&tier, 1), expected);
    assert_eq!(tier.metric(&id(1)).unwrap().update_every(), 1);
    assert_eq!(of_tier(&engine).duplicate_collectors, 1);
    assert_eq!(tier.statistics().collected_metrics, 1);
    // a chart that was made again may come before the end of the old one
    drop(first);
    second.store(sample(start + 20, 2.0));
    assert_eq!(values(&tier, 1).last(), Some(&(start + 20, 2.0)));
    assert!(second.finish());
    assert_eq!(tier.statistics().collected_metrics, 0);
}

// ---- pages that overlap

#[test]
fn a_time_has_the_same_points_wherever_the_query_starts() {
    let temp = tempfile::tempdir().unwrap();
    let start = (now_s() - 10_000) / 100 * 100;
    // files of C and replication can have them: the same metric at two frequencies
    for (from, to, step, value) in [(10, 100, 10, 1.0), (50, 60, 1, 2.0)] {
        let (_engine, tier, _) = open(temp.path());
        tier.delete_retention(&id(1));
        let mut collector = tier
            .metric_or_create(&id(1), step, 0)
            .collect(step, &tier.group(0));
        let mut time = from;
        while time <= to {
            collector.store(sample(start + time, value));
            time += Seconds::from(step);
        }
    }
    let (_engine, tier, _) = open(temp.path());
    let query = |after, before| {
        let metric = tier.metric(&id(1)).unwrap();
        let mut cursor = metric.query(start + after, start + before, Priority::Normal);
        let points = std::iter::from_fn(|| cursor.next());
        points
            .map(|p| (p.start_time - start, p.end_time - start, p.sum))
            .collect::<Vec<_>>()
    };
    let all = query(1, 200);
    // the first point of the later page, at 50, is for a part of the coarse one there
    let mut expected: Vec<_> = (1..=4).map(|i| (i * 10 - 10, i * 10, 1.0)).collect();
    expected.extend((50..=60).map(|time| (time - 1, time, 2.0)));
    expected.extend((7..=10).map(|i| (i * 10 - 10, i * 10, 1.0)));
    assert_eq!(all, expected);
    for after in 1..=100 {
        let some = query(after, 200);
        let expected: Vec<_> = all.iter().copied().filter(|p| p.1 >= after).collect();
        assert_eq!(some, expected, "from {after}");
        assert_eq!(some.last(), Some(&(90, 100, 1.0)));
    }
}

// ---- clocks

#[test]
fn collection_goes_on_after_a_clock_that_was_ahead() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, _) = open(temp.path());
    let now = now_s();
    let year = 365 * 86_400;
    // the wrong time comes in a page of its own, in one that is closed, or on disk
    for (metric, (jump, closed, written)) in (0..).zip([
        (year, false, false),
        (year, true, false),
        (year, true, true),
        (300, false, false),
        (300, true, false),
    ]) {
        let mut collector = collect(&tier, metric);
        for time in now - 20..now - 10 {
            collector.store(sample(time, 1.0));
        }
        collector.store(sample(now + jump, 9.0));
        if closed {
            collector.flush();
        }
        if written {
            engine.flush();
        }
        // who collects finds that the clock was set back
        collector.restart_at(now - 5);
        for time in now - 5..=now {
            collector.store(sample(time, 2.0));
        }
        let what = format!("metric {metric}");
        let retention = tier.retention(&id(metric)).unwrap();
        assert_eq!(retention.first, now - 20, "{what}");
        // 300 s are jumped over on the same page, which has gaps up to there
        let ends = if metric >= 3 {
            now + 1..=now_s() + 1
        } else {
            now..=now
        };
        assert!(ends.contains(&retention.last), "{what}");
        let real: Vec<_> = values(&tier, metric)
            .into_iter()
            .filter(|(_, value)| !value.is_nan())
            .collect();
        let expected: Vec<_> = (now - 20..now - 10)
            .map(|time| (time, 1.0))
            .chain((now - 5..=now).map(|time| (time, 2.0)))
            .collect();
        assert_eq!(real, expected, "{what}");
        // an old sample is still refused
        collector.store(sample(now - 7, 3.0));
        assert_eq!(
            tier.retention(&id(metric)).unwrap().last,
            retention.last,
            "{what}"
        );
        drop(collector);
    }
    assert_eq!(engine.statistics().hot_bytes, 0);
    engine.flush();
    assert_eq!(engine.statistics().dirty_bytes, 0);
}
