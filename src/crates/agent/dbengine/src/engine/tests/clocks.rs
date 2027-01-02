// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples under a clock that is wrong for a while: the cases that random steps and daemons have found. The rules are those
//! of [`Times`](super::times::Times).

mod random;

use std::collections::BTreeMap;

use nd_storage::{Priority, Retention};
use tempfile::TempDir;

use super::*;
use crate::engine::series::{Found, ReadGroup, ReaderOptions, Resolution, SeriesRequest};

/// The right time at the start of a test.
const START: Seconds = 1_800_000_000;
const MINUTE: Seconds = 60;
const DAY: Seconds = 86_400;
const YEAR: Seconds = 365 * DAY;

/// An engine with two tiers and a clock of its own, which can be opened again.
struct Bench {
    /// It ends before its directory goes.
    engine: Option<Engine>,
    dir: TempDir,
    clock: Arc<AtomicI64>,
    /// Seconds since the start, besides the real ones.
    uptime: Arc<AtomicU64>,
    quota: u64,
    max_retention: Option<Seconds>,
}

impl Bench {
    fn new(quota: u64) -> Self {
        let mut bench = Self {
            dir: tempfile::tempdir().unwrap(),
            clock: Arc::new(AtomicI64::new(START)),
            uptime: Arc::default(),
            quota,
            max_retention: None,
            engine: None,
        };
        bench.restart();
        bench
    }

    fn restart(&mut self) {
        self.engine = None;
        let tier = TierConfig {
            max_disk_bytes: self.quota,
            max_retention: self.max_retention,
        };
        let engine = Engine::open(EngineConfig {
            direct_io: false,
            available_memory: || None,
            reader_threads: 2,
            clock: Arc::clone(&self.clock),
            uptime: Arc::clone(&self.uptime),
            ..EngineConfig::new(self.dir.path(), vec![tier, tier])
        })
        .unwrap();
        // the first look at the files is over
        engine.flush();
        self.engine = Some(engine);
    }

    fn engine(&self) -> &Engine {
        self.engine.as_ref().unwrap()
    }

    fn now(&self) -> Seconds {
        self.clock.load(Relaxed)
    }

    fn set_clock(&self, now: Seconds) {
        self.clock.store(now, Relaxed);
    }

    /// Time goes by, and the files are looked at each minute.
    fn wait_minutes(&self, minutes: u64) {
        for _ in 0..minutes {
            self.clock.fetch_add(60, Relaxed);
            self.uptime.fetch_add(60, Relaxed);
            self.engine().check_files();
            self.engine().flush();
        }
    }

    fn files(&self) -> u64 {
        self.engine().statistics().tiers[0].files
    }

    fn tier(&self, tier: usize) -> Arc<dyn Tier> {
        self.engine().tier(tier).unwrap()
    }

    fn retention(&self, tier: usize, metric: u128) -> Option<Retention> {
        self.tier(tier).retention(&id(metric))
    }

    fn collect(&self, tier: usize, metric: u128, step: u32) -> Box<dyn Collector> {
        let tier = self.tier(tier);
        tier.metric_or_create(&id(metric), step, 0)
            .collect(step, &tier.group(metric as u64 * 77))
    }

    /// Stores a sample every `step` seconds from `first` to `last`, with the clock at each of them, and ends the page.
    fn session(&self, metric: u128, step: u32, first: Seconds, last: Seconds, value: f64) {
        let mut collector = self.collect(0, metric, step);
        for time in (first..=last).step_by(step as usize) {
            self.set_clock(time);
            collector.store(sample(time, value));
        }
        drop(collector);
        self.engine().flush();
    }

    /// Stores other metrics, from the number `noise` on, until the next file is begun.
    fn fill_file(&self, noise: &mut u128) {
        let created = || self.engine().statistics().tiers[0].files_created;
        let before = created();
        wait_until("a new file", || {
            *noise += 1;
            let mut collector = self.collect(0, *noise, 1);
            for i in 0..1000 {
                let value = (i * 7919 + *noise as i64 * 104_729) % 99_991;
                collector.store(sample(self.now() - 1000 + i, value as f64));
            }
            drop(collector);
            self.engine().flush();
            created() != before
        });
    }

    /// The samples of a range as charts read them.
    fn query(&self, tier: usize, metric: u128, first: Seconds, last: Seconds) -> Points {
        let Some(metric) = self.tier(tier).metric(&id(metric)) else {
            return Vec::new();
        };
        let mut cursor = metric.query(first, last, Priority::Normal);
        let mut points = Vec::new();
        let mut batch = [StoragePoint::GAP; 64];
        loop {
            let count = cursor.next_batch(&mut batch);
            if count == 0 {
                return points;
            }
            let found = batch[..count].iter().filter(|point| !point.sum.is_nan());
            points.extend(found.map(|point| (point.end_time, rounded(point.sum))));
        }
    }

    /// The same as PromQL reads them.
    fn series(&self, tier: usize, metric: u128, first: Seconds, last: Seconds) -> Points {
        let request = SeriesRequest {
            first,
            last,
            counter: false,
            tier: Some(tier),
            resolution: None,
        };
        self.read(metric, &request)
    }

    fn read(&self, metric: u128, request: &SeriesRequest) -> Points {
        let go_on = &|| false;
        let series = self.engine().series(&id(metric), request, None, go_on);
        let Some(series) = series.unwrap() else {
            return Vec::new();
        };
        let options = ReaderOptions {
            last: request.last,
            only_ends: false,
            absolute: false,
        };
        let mut reader = series.reader(&ReadGroup::default(), options);
        let mut points = Vec::new();
        for (i, span) in series.spans().iter().enumerate() {
            reader.open(i, go_on).unwrap();
            loop {
                let page = match reader.next_page(i, 0, go_on).unwrap() {
                    Found::End => break,
                    Found::Hole(_) => continue,
                    Found::Page(page) => page,
                };
                let mut position = 0;
                while position < page.entries {
                    let run = reader.values(i, position, None, 64, |at, value| {
                        let slot = Seconds::from(position + at as u32);
                        let time = page.first + slot * Seconds::from(page.cadence);
                        if let Some(value) = value
                            && (span.first..=span.last).contains(&time)
                        {
                            points.push((time, rounded(value)));
                        }
                    });
                    position += run.unwrap() as u32;
                }
            }
        }
        points
    }
}

type Points = Vec<(Seconds, f64)>;

/// The number format of tier 0 is not exact in the last digits.
fn rounded(value: f64) -> f64 {
    (value * 1e3).round() / 1e3
}

const STEPS: [u32; 3] = [1, 10, 60];

#[test]
fn a_page_far_ahead_hides_nothing_that_is_collected_later() {
    for (metric, step) in (0..).zip(STEPS) {
        let mut bench = Bench::new(0);
        let every = Seconds::from(step);
        let ahead = START + YEAR;
        let old = START - 1000 * every;
        bench.session(metric, step, old, old + 9 * every, 1.0);
        bench.session(metric, step, ahead, ahead + 9 * every, 1.0);
        bench.set_clock(START);
        bench.restart();
        let mut collector = bench.collect(0, metric, step);
        let mut expected: Points = (0..10).map(|slot| (old + slot * every, 1.0)).collect();
        let first = START + 10;
        for time in (first..first + 2000 * every).step_by(step as usize) {
            bench.set_clock(time);
            collector.store(sample(time, 2.0));
            expected.push((time, 2.0));
        }
        for what in ["collected", "written", "ended"] {
            let end = expected.last().unwrap().0;
            let query = bench.query(0, metric, 1, i64::MAX);
            assert_eq!(query.len(), expected.len(), "{what}, every {step} s");
            assert_eq!(query, expected, "{what}, every {step} s");
            assert_eq!(bench.series(0, metric, 1, i64::MAX), expected, "{what}");
            let retention = bench.retention(0, metric).unwrap();
            assert_eq!((retention.first, retention.last), (old, end), "{what}");
            if what == "collected" {
                collector.flush();
                bench.engine().flush();
            } else {
                drop(collector);
                collector = bench.collect(0, 1000, 1);
            }
        }
    }
}

/// A coarse tier with such a page still says where its samples end, so that a finer one goes on from there.
#[test]
fn a_page_far_ahead_does_not_take_the_place_of_a_finer_tier() {
    let mut bench = Bench::new(0);
    let ahead = START + YEAR;
    let mut coarse = bench.collect(1, 0, 60);
    bench.set_clock(ahead);
    coarse.store(sample(ahead, 1.0));
    drop(coarse);
    bench.set_clock(START);
    bench.restart();
    let (mut fine, mut coarse) = (bench.collect(0, 0, 1), bench.collect(1, 0, 60));
    let end = START + 3630;
    for time in START + 1..=end {
        bench.set_clock(time);
        fine.store(sample(time, 2.0));
        if time % 60 == 0 {
            coarse.store(sample(time, 2.0));
        }
    }
    let read = || {
        let request = SeriesRequest {
            first: START + 1200,
            last: end,
            counter: false,
            tier: None,
            resolution: Some(Resolution {
                max_cadence: 60,
                needed: end,
                fine_tail: true,
            }),
        };
        bench.read(0, &request)
    };
    let before = read();
    assert_eq!(before.last(), Some(&(end, 2.0)));
    assert!(before.len() < 100, "{}", before.len());
    coarse.flush();
    bench.engine().flush();
    assert_eq!(read(), before);
}

#[test]
fn the_later_of_two_overlapping_pages_is_served_whole() {
    for (metric, step) in (0..).zip(STEPS) {
        let mut bench = Bench::new(0);
        let every = Seconds::from(step);
        let time = |slot: Seconds| START + slot * every;
        bench.session(metric, step, time(0), time(600), 1.0);
        // a clock that was ahead is right again, or one is behind now
        bench.set_clock(time(100) - 2);
        bench.restart();
        bench.session(metric, step, time(100), time(400), 2.0);
        bench.set_clock(time(600));
        let expected: Points = (0..=600)
            .map(|slot| {
                let later = (100..=400).contains(&slot);
                (time(slot), if later { 2.0 } else { 1.0 })
            })
            .collect();
        for restarted in [false, true] {
            if restarted {
                bench.restart();
            }
            let served = [
                ("query", bench.query(0, metric, 1, i64::MAX)),
                ("series", bench.series(0, metric, 1, i64::MAX)),
            ];
            for (reader, points) in served {
                let new = points.iter().filter(|point| point.1 == 2.0).count();
                assert_eq!(new, 301, "{reader}, every {step} s");
                assert_eq!(points, expected, "every {step} s");
            }
        }
    }
}

/// A clock that is behind at the start and is corrected soon. The charts store gaps for what it jumped over, or nothing.
#[test]
fn what_a_clock_jumps_over_is_not_hidden() {
    for (tier, step, stores_gaps) in [
        (0, 1, false),
        (0, 1, true),
        (0, 10, true),
        (1, 60, false),
        (1, 60, true),
    ] {
        let mut bench = Bench::new(0);
        let every = Seconds::from(step);
        let time = |slot: Seconds| START + slot * every;
        let store = |bench: &Bench, slots: &[Seconds], value| {
            let mut collector = bench.collect(tier, 0, step);
            let mut next = slots[0];
            for &slot in slots {
                for gap in next..slot {
                    bench.set_clock(time(gap));
                    if stores_gaps {
                        collector.store(sample(time(gap), f64::NAN));
                    }
                }
                bench.set_clock(time(slot));
                collector.store(sample(time(slot), value));
                next = slot + 1;
            }
        };
        store(&bench, &(0..=100).collect::<Vec<_>>(), 1.0);
        bench.engine().flush();
        bench.set_clock(time(50) - 2);
        bench.restart();
        let new = [50, 51, 101, 102];
        store(&bench, &new, 2.0);
        let expected: Points = (0..=102)
            .map(|slot| (time(slot), if new.contains(&slot) { 2.0 } else { 1.0 }))
            .collect();
        let what = format!("tier {tier}, every {step} s, gaps {stores_gaps}");
        for _ in 0..2 {
            assert_eq!(bench.query(tier, 0, 1, i64::MAX), expected, "{what}");
            assert_eq!(bench.series(tier, 0, 1, i64::MAX), expected, "{what}");
            bench.restart();
        }
    }
}

/// PromQL looks up the pages of 65536 samples at once. Here the later page ends with the first of these ranges.
#[test]
fn an_older_page_that_goes_on_in_the_next_lookup_is_not_read_again_from_its_start() {
    for (metric, step) in (0..).zip(STEPS) {
        let bench = Bench::new(0);
        let every = Seconds::from(step);
        let time = |slot: Seconds| START + slot * every;
        let first = time(400 - 65_536);
        bench.session(metric, step, first, first + every, 1.0);
        bench.session(metric, step, time(0), time(600), 1.0);
        // before the next collector begins, which goes on after what it sees
        bench.set_clock(time(100) - 2);
        bench.session(metric, step, time(100), time(400), 2.0);
        bench.set_clock(time(600));
        let later = |slot| {
            if (100..=400).contains(&slot) {
                2.0
            } else {
                1.0
            }
        };
        let mut expected = vec![(first, 1.0), (first + every, 1.0)];
        expected.extend((0..=600).map(|slot| (time(slot), later(slot))));
        assert_eq!(
            bench.series(0, metric, 1, i64::MAX),
            expected,
            "every {step} s"
        );
    }
}

#[test]
fn rotation_finds_good_samples_behind_a_file_that_has_only_future_ones() {
    for (metric, step) in (0..).zip(STEPS) {
        let bench = Bench::new(8 << 19);
        // one file after the other: before the clock jumps, with a clock that is ahead, and after it was corrected
        let mut noise = 1000;
        let mut fill = || bench.fill_file(&mut noise);
        let every = Seconds::from(step);
        bench.session(metric, step, START, START + 9 * every, 1.0);
        fill();
        let ahead = START + YEAR;
        bench.session(metric, step, ahead, ahead + 9 * every, 1.0);
        fill();
        let good = START + 100 * every;
        bench.set_clock(good);
        let mut collector = bench.collect(0, metric, step);
        let mut expected = Vec::new();
        for i in 0..500 {
            bench.set_clock(good + i * every);
            collector.store(sample(bench.now(), 2.0));
            expected.push((bench.now(), 2.0));
        }
        collector.flush();
        bench.engine().flush();
        let deleted = || bench.engine().statistics().tiers[0].files_deleted;
        assert_eq!(deleted(), 0);
        while deleted() == 0 {
            fill();
        }
        assert_eq!(deleted(), 1);
        let retention = bench.retention(0, metric).unwrap();
        assert_eq!(retention.first, good, "every {step} s");
        assert_eq!(bench.query(0, metric, 1, i64::MAX), expected);
        assert_eq!(bench.series(0, metric, 1, i64::MAX), expected);
    }
}

#[test]
fn rotation_forgets_an_end_that_goes_with_its_file() {
    for (metric, step) in (0..).zip(STEPS) {
        let bench = Bench::new(8 << 19);
        let mut noise = 1000;
        let every = Seconds::from(step);
        let time = |slot: Seconds| START + slot * every;
        // the right clock, one that is behind, and one that is ahead
        bench.session(metric, step, time(1000), time(1009), 1.0);
        bench.fill_file(&mut noise);
        bench.session(metric, step, time(0), time(9), 2.0);
        bench.session(metric, step, START + YEAR, START + YEAR + every, 3.0);
        bench.set_clock(time(2000));
        let last = || bench.retention(0, metric).map(|retention| retention.last);
        assert_eq!(last(), Some(time(1009)), "every {step} s");
        while bench.engine().statistics().tiers[0].files_deleted == 0 {
            bench.fill_file(&mut noise);
        }
        assert_eq!(last(), Some(time(9)), "every {step} s");
    }
}

/// A page with one sample does not say its interval. The latest page that counts does, or the samples after it are missed.
#[test]
fn a_page_far_ahead_does_not_keep_an_old_interval() {
    let mut bench = Bench::new(0);
    let ahead = START + YEAR;
    bench.session(0, 60, ahead, ahead + 600, 1.0);
    bench.set_clock(START);
    bench.restart();
    bench.session(0, 10, START + 10, START + 600, 1.0);
    bench.session(0, 10, START + 610, START + 610, 1.0);
    bench.restart();
    bench.session(0, 10, START + 620, START + 900, 1.0);
    let expected: Points = (1..=90).map(|slot| (START + slot * 10, 1.0)).collect();
    assert_eq!(bench.query(0, 0, 1, START + 900), expected);
}

/// Twelve files with ten days of samples of the metric 0, and a retention of five days.
fn ten_days() -> Bench {
    let mut bench = Bench::new(0);
    // the size of a file follows from the quota, which is not used up
    (bench.quota, bench.max_retention) = (51 << 20, Some(5 * DAY));
    bench.restart();
    let mut noise = 1000;
    for day in -10..=0 {
        let start = START + day * DAY;
        bench.session(0, 1, start, start + 10, 1.0);
        bench.fill_file(&mut noise);
    }
    bench
}

#[test]
fn a_clock_ahead_for_a_moment_deletes_no_history() {
    let mut bench = ten_days();
    bench.max_retention = Some(20 * DAY);
    bench.restart();
    let all = bench.query(0, 0, 1, i64::MAX);
    assert!(bench.files() >= 11);
    // in a run, and from the start of one
    for restarts in [false, true] {
        let now = bench.now();
        bench.set_clock(now + YEAR);
        if restarts {
            bench.restart();
        }
        bench.wait_minutes(9);
        bench.set_clock(now + 9 * MINUTE);
        bench.wait_minutes(60);
        assert_eq!(bench.engine().statistics().tiers[0].files_deleted, 0);
        assert_eq!(bench.query(0, 0, 1, i64::MAX), all);
    }
}

#[test]
fn a_shorter_retention_deletes_old_files_one_after_the_other() {
    let mut bench = ten_days();
    // nothing of the oldest file can be read: it has no time, and must not stop those after it from going
    bench.engine = None;
    let dir = bench.dir.path().join("dbengine");
    let journal = std::fs::File::options()
        .write(true)
        .open(dir.join("journalfile-1-0000000001.njf"));
    journal.unwrap().set_len(4096).unwrap();
    std::fs::remove_file(dir.join("journalfile-1-0000000001.njfv2")).unwrap();
    bench.restart();
    let files = bench.files();
    bench.wait_minutes(9);
    assert_eq!(bench.files(), files);
    bench.wait_minutes(3);
    assert_eq!(bench.files(), files - 1);
    bench.wait_minutes(6 * 60);
    // the first of those that stay was begun with older samples
    let first = bench.retention(0, 0).unwrap().first;
    assert!(
        (START - 6 * DAY..=START - 4 * DAY).contains(&first),
        "{first}"
    );
    assert!(bench.files() > 3);
}

/// A child whose clock was an hour ahead goes on some seconds ahead of this one.
#[test]
fn a_child_that_stays_a_little_ahead_goes_on_after_a_correction() {
    let bench = Bench::new(0);
    let mut collector = bench.collect(0, 0, 1);
    for time in START + 3600..START + 3700 {
        collector.store(sample(time, 1.0));
    }
    // told so, it goes on at that time
    collector.restart_at(START + 105);
    for time in START + 105..START + 200 {
        bench.set_clock(time - 5);
        collector.store(sample(time, 2.0));
    }
    let found = bench.query(0, 0, START, START + 1000);
    assert_eq!(found.len(), 95);
    // what is a little late is refused as before
    collector.store(sample(START + 150, 3.0));
    assert_eq!(bench.query(0, 0, START, START + 1000), found);
}

/// The daemon starts with samples of a clock that was ahead, and is ahead again. Before the first sample is stored, it is
/// corrected. Nobody but the engine knows of these samples.
#[test]
fn a_collector_without_samples_follows_the_clock() {
    for back in [30, 3600] {
        let mut bench = Bench::new(0);
        bench.session(0, 1, START, START + 100, 1.0);
        let ahead = START + 200 + back;
        bench.session(0, 1, ahead - 10, ahead, 1.0);
        bench.restart();
        let mut collector = bench.collect(0, 0, 1);
        // refused with the clock of then, by a child whose clock is right
        collector.store(sample(START + 199, 9.0));
        for time in START + 200..START + 210 {
            bench.set_clock(time);
            collector.store(sample(time, 2.0));
        }
        let found = bench.query(0, 0, START + 101, START + 209);
        let expected: Points = (200..210).map(|n| (START + n, 2.0)).collect();
        assert_eq!(found, expected, "{back}");
        // now it stores, so only who collects can say that the clock was set back
        bench.set_clock(START + 100);
        collector.store(sample(START + 100, 3.0));
        assert_eq!(
            bench.query(0, 0, START + 100, START + 100),
            [(START + 100, 1.0)]
        );
        // the engine counts it once
        assert_eq!(bench.tier(0).statistics().collected_metrics, 1);
        drop(collector);
        assert_eq!(bench.tier(0).statistics().collected_metrics, 0);
    }
}

/// The files tell no interval for it, and what is known of the metric can be longer.
#[test]
fn a_page_with_one_sample_hides_only_the_sample_of_its_time() {
    for (before, after) in [(5, 60), (60, 5)] {
        let mut bench = Bench::new(8 << 19);
        bench.session(0, before, START, START + 600, 1.0);
        if before == 5 {
            // then the journal has no other page of the metric
            bench.fill_file(&mut 1000);
        }
        bench.set_clock(START + 298);
        bench.restart();
        bench.session(0, 5, START + 330, START + 330, 2.0);
        bench.restart();
        bench.set_clock(START + 600);
        drop(bench.collect(0, 0, after));
        let mut expected: BTreeMap<_, _> = (START..=START + 600)
            .step_by(before as usize)
            .map(|time| (time, 1.0))
            .collect();
        expected.insert(START + 330, 2.0);
        let expected: Points = expected.into_iter().collect();
        assert_eq!(bench.series(0, 0, 1, i64::MAX), expected);
        assert_eq!(bench.query(0, 0, 1, i64::MAX), expected);
    }
}

/// Rotation tells the metrics first what is left, and then takes the file out of the list. Who settles the times of a
/// metric in between would find the file that goes, and bring its samples back.
#[test]
fn who_asks_during_rotation_does_not_bring_back_what_goes() {
    let bench = Bench::new(8 << 19);
    let mut noise = 1000;
    let ahead = START + YEAR;
    let deleted = || bench.engine().statistics().tiers[0].files_deleted;
    for round in 0..40 {
        // the file that goes always has the end of the metric
        let (reached, later) = (START + round * 100, ahead - round * 1000);
        bench.session(0, 1, later, later + 500, 1.0);
        bench.set_clock(reached);
        bench.session(0, 1, reached, reached + 10, 1.0);
        // rotation has to look for these too, after the metric 0
        for metric in 1..=1000 {
            bench.collect(0, metric, 1).store(sample(reached, 1.0));
        }
        let before = deleted();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let _end = SetAtEnd(&done);
            for reader in 0..3 {
                let (bench, done) = (&bench, &done);
                scope.spawn(move || {
                    let oldest = || bench.engine().tiers[0].files()[0].fileno;
                    // the end of what it sees is inside of a page each time, so the files are asked
                    for step in (0..).take_while(|_| !done.load(Relaxed)) {
                        let round = (step + reader) % (round + 1);
                        let before = oldest();
                        bench.set_clock(ahead - round * 1000 + 100 + step % 300);
                        bench.retention(0, 0);
                        // the next one would correct it
                        if oldest() != before {
                            break;
                        }
                    }
                });
            }
            if round > 6 {
                wait_until("a file to go", || {
                    bench.fill_file(&mut noise);
                    deleted() != before
                });
            }
        });
        bench.set_clock(ahead + YEAR);
        if round <= 6 {
            bench.fill_file(&mut noise);
        }
        let tier = &bench.engine().tiers[0];
        // none when several files went
        let stored = MetricRef::find(tier, id(0).as_bytes()).and_then(|metric| {
            let (pages, _) = tier.pages(&metric.entry, 1, i64::MAX);
            let first = pages.iter().map(|page| page.start).min()?;
            let last = pages.iter().map(|page| page.end).max()?;
            Some(Retention { first, last })
        });
        assert_eq!(bench.retention(0, 0), stored);
    }
}

/// Files of C and replication can have them: pages of a metric at two frequencies.
#[test]
fn a_time_has_the_same_points_wherever_the_query_starts() {
    let mut bench = Bench::new(0);
    bench.session(0, 10, START + 10, START + 100, 1.0);
    bench.set_clock(START + 48);
    bench.restart();
    bench.session(0, 1, START + 50, START + 60, 2.0);
    bench.set_clock(START + 200);
    bench.restart();
    let query = |after, before| -> Vec<_> {
        let metric = bench.tier(0).metric(&id(0)).unwrap();
        let points = nd_model_test::points(&*metric, START + after, START + before);
        let times = |p: &StoragePoint| (p.start_time - START, p.end_time - START, p.sum);
        points.iter().map(times).collect()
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

#[test]
fn a_page_that_the_clock_is_inside_of_is_served_up_to_the_clock() {
    let mut bench = Bench::new(0);
    bench.session(0, 1, START, START + 1000, 1.0);
    bench.set_clock(START + 100);
    bench.restart();
    // as in C, a second ahead is not ahead
    let expected: Points = (START..=START + 101).map(|time| (time, 1.0)).collect();
    assert_eq!(bench.query(0, 0, 1, i64::MAX), expected);
}

/// It would look just collected after each start.
#[test]
fn a_metric_with_all_samples_ahead_keeps_its_own_times() {
    let mut bench = Bench::new(0);
    bench.session(0, 1, START, START + 600, 1.0);
    bench.set_clock(START - 1000);
    bench.restart();
    let retention = bench.retention(0, 0).unwrap();
    assert_eq!((retention.first, retention.last), (START, START + 600));
}

#[test]
fn rotation_with_a_clock_behind_the_samples_forgets_no_metric() {
    let mut bench = Bench::new(100 << 20);
    let end = START + 30_000;
    bench.set_clock(end);
    let mut collectors: Vec<_> = (0..METRICS).map(|n| bench.collect(0, n, 1)).collect();
    for time in START..=end {
        for (n, collector) in collectors.iter_mut().enumerate() {
            collector.store(sample(time, noise(time, n)));
        }
    }
    drop(collectors);
    bench.quota = 4 << 20;
    bench.set_clock(START - 1_000_000);
    bench.restart();
    bench.engine().check_files();
    bench.engine().flush();
    assert!(bench.engine().statistics().tiers[0].files_deleted > 0);
    for n in [0, 50, 108] {
        // its own times, also for who looks for what was just collected
        let retention = bench.retention(0, n).unwrap();
        assert!(retention.first > START && retention.last == end);
        let value = |time| (time, noise(time, n as usize));
        let expected: Points = (retention.first..=end).map(value).collect();
        assert!(bench.query(0, n, 1, i64::MAX) == expected, "metric {n}");
    }
}

#[test]
fn collection_goes_on_after_a_clock_that_was_ahead() {
    let bench = Bench::new(0);
    let engine = bench.engine();
    let now = START;
    // the wrong time comes in a page of its own, in one that is closed, or on disk
    for (metric, (jump, closed, written)) in (0..).zip([
        (YEAR, false, false),
        (YEAR, true, false),
        (YEAR, true, true),
        (300, false, false),
        (300, true, false),
    ]) {
        let mut collector = bench.collect(0, metric, 1);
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
        let retention = bench.retention(0, metric).unwrap();
        assert_eq!(retention.first, now - 20, "{what}");
        // 300 s are jumped over on the same page, which has gaps up to there
        let end = if metric >= 3 { now + 1 } else { now };
        assert_eq!(retention.last, end, "{what}");
        let expected: Vec<_> = (now - 20..now - 10)
            .map(|time| (time, 1.0))
            .chain((now - 5..=now).map(|time| (time, 2.0)))
            .collect();
        assert_eq!(bench.query(0, metric, 1, i64::MAX), expected, "{what}");
        // an old sample is still refused
        collector.store(sample(now - 7, 3.0));
        assert_eq!(bench.retention(0, metric).unwrap().last, end, "{what}");
        drop(collector);
    }
    assert_eq!(engine.statistics().hot_bytes, 0);
    engine.flush();
    assert_eq!(engine.statistics().dirty_bytes, 0);
}
