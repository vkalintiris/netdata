// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples under a clock that is wrong for a while: random steps against a plain list of what was stored, and the cases
//! that such steps have found. The rules are those of [`Times`](super::times::Times).
//!
//! `ND_CLOCK_TEST=SEED:RUNS:STEPS` makes other runs than the fixed ones.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use nd_base::{Microseconds, Seconds, SnFlags, StoragePoint};
use nd_storage::{Collector, Priority, Retention, Sample, Tier};
use tempfile::TempDir;

use super::live::MetricRef;
use super::series::{Found, ReadGroup, ReaderOptions, Resolution, SeriesRequest};
use super::sync::lock;
use super::{Engine, EngineConfig, TierConfig};

/// The right time at the start of a test.
const START: Seconds = 1_800_000_000;
const MINUTE: Seconds = 60;
const DAY: Seconds = 86_400;
const YEAR: Seconds = 365 * DAY;
/// Whole numbers up to here are exact in the pages of all tiers.
const VALUES: usize = 99_991;

fn id(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128((n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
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
        while created() == before {
            *noise += 1;
            let mut collector = self.collect(0, *noise, 1);
            for i in 0..1000 {
                let value = (i * 7919 + *noise as i64 * 104_729) % 99_991;
                collector.store(sample(self.now() - 1000 + i, value as f64));
            }
            drop(collector);
            self.engine().flush();
        }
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

// ---- random steps

pub struct Random(pub u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// From `low` to `high`, both included.
    pub fn within(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next() % (high - low + 1) as u64) as i64
    }

    pub fn one_of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.next() as usize % list.len()]
    }
}

#[derive(Clone, Copy)]
struct Stored {
    time: Seconds,
    step: Seconds,
    /// Samples of different runs are never on the same page.
    run: u32,
}

/// What a reader may find at a time.
#[derive(Clone, Copy)]
struct Wanted {
    index: usize,
    /// It is between two samples of what was stored later, so it may be hidden.
    may_miss: bool,
}

/// A metric, and the list of all that it has accepted. The value of a sample is its place in the list.
struct Line {
    tier: usize,
    metric: u128,
    step: u32,
    stored: Vec<Stored>,
    /// Rotation has deleted those before.
    first_left: usize,
    run: u32,
    collector: Option<Box<dyn Collector>>,
    /// The collector goes on after this.
    last: Seconds,
    /// The collector has stored nothing yet.
    is_new: bool,
}

impl Line {
    fn value(index: usize) -> f64 {
        (index % VALUES) as f64
    }

    fn begin(&mut self, bench: &Bench) {
        // as the daemon does before it collects
        self.last = self.last_seen(bench);
        self.collector = Some(bench.collect(self.tier, self.metric, self.step));
        self.is_new = true;
        self.run += 1;
    }

    /// The list does not say it: in a hole of a page it can be later than the last sample.
    fn last_seen(&self, bench: &Bench) -> Seconds {
        let retention = bench.retention(self.tier, self.metric);
        let believed = retention.filter(|r| r.first <= bench.now() + 1);
        believed.map_or(0, |r| r.last)
    }

    fn last_without_collector(&self, bench: &Bench) -> Seconds {
        let tier = &bench.engine().tiers[self.tier];
        let metric = MetricRef::find(tier, id(self.metric).as_bytes()).unwrap();
        metric.state().times.end_collection();
        let last = self.last_seen(bench);
        metric.state().times.collected(self.last);
        last
    }

    /// Stores the samples that are due after `from` up to the clock.
    fn collect(&mut self, bench: &Bench, from: Seconds) {
        let now = bench.now();
        let step = Seconds::from(self.step);
        let mut time = from - from.rem_euclid(step) + step;
        while time <= now {
            if self.collector.is_none() {
                self.begin(bench);
            } else if self.is_new && self.last > now + 1 && time <= self.last {
                // the clock was set back before the first sample: as if the collector began now
                self.last = self.last_without_collector(bench);
            }
            // who collects tells the engine, as nd-model does
            let goes_back = self.last > now + 60;
            if let (true, Some(collector)) = (goes_back, &mut self.collector) {
                collector.restart_at(time);
            }
            if time > self.last || goes_back {
                self.run += u32::from(goes_back);
                self.stored.push(Stored {
                    time,
                    step,
                    run: self.run,
                });
                self.last = time;
                self.is_new = false;
            }
            let value = Self::value(self.stored.len().saturating_sub(1));
            let collector = self.collector.as_mut().unwrap();
            // what is refused has a value that nothing else has
            let accepted = self.stored.last().is_some_and(|s| s.time == time);
            collector.store(sample(time, if accepted { value } else { 1e6 }));
            time += step;
        }
    }

    /// The interval of a sample. The files do not say that of a page with only one.
    fn step_of(&self, index: usize) -> Seconds {
        let this = self.stored[index];
        let is_next = |a: Stored, b: Stored| a.run == b.run && a.time + a.step == b.time;
        let before = index.checked_sub(1).map(|i| self.stored[i]);
        let after = self.stored.get(index + 1);
        let is_alone = !before.is_some_and(|before| is_next(before, this))
            && !after.is_some_and(|after| is_next(this, *after));
        if is_alone { 60 } else { this.step }
    }

    /// Learns from the oldest page what rotation has left.
    fn find_first_left(&mut self, bench: &Bench) {
        let tier = &bench.engine().tiers[self.tier];
        let Some(metric) = MetricRef::find(tier, id(self.metric).as_bytes()) else {
            self.first_left = self.stored.len();
            return;
        };
        let (pages, error) = tier.pages(&metric.entry, 1, Seconds::from(u32::MAX));
        assert!(error.is_none());
        let Some(oldest) = pages.iter().min_by_key(|page| page.written) else {
            self.first_left = self.stored.len();
            return;
        };
        let data = tier.load(&metric.entry, oldest).unwrap();
        let value = crate::page::Cursor::new(&data.page, 0, data.update_every)
            .next(&data.page)
            .unwrap()
            .sum;
        let value = rounded(value);
        let found = (self.first_left..self.stored.len())
            .find(|&i| self.stored[i].time == oldest.start && Self::value(i) == value);
        self.first_left = found.expect("the oldest page has a sample of the list");
    }

    /// The latest sample of each time.
    fn wanted(&self) -> BTreeMap<Seconds, Wanted> {
        let mut wanted: BTreeMap<Seconds, Wanted> = BTreeMap::new();
        for index in self.first_left..self.stored.len() {
            let new = self.stored[index];
            let from = new.time - self.step_of(index) + 1;
            for (_, older) in wanted.range_mut(from..new.time) {
                older.may_miss = true;
            }
            let latest = Wanted {
                index,
                may_miss: false,
            };
            wanted.insert(new.time, latest);
        }
        wanted
    }

    fn check(&mut self, bench: &Bench, random: &mut Random) -> Result<(), String> {
        self.find_first_left(bench);
        let wanted = self.wanted();
        let retention = bench.retention(self.tier, self.metric);
        let (Some((&first, _)), Some((&end, _))) =
            (wanted.first_key_value(), wanted.last_key_value())
        else {
            return match retention {
                None => Ok(()),
                Some(_) => Err(format!("{retention:?} of nothing")),
            };
        };
        let retention = retention.ok_or("no retention")?;
        let mut limit = bench.now() + 1;
        if self.collector.is_some() {
            limit = limit.max(self.last);
        }
        if first > limit {
            limit = Seconds::MAX;
        }
        let last = wanted.range(..=limit).next_back().map_or(end, |(&t, _)| t);
        // a hole in a page that the clock is inside of
        let in_hole = self.stored[self.first_left..].windows(2).any(|pair| {
            pair[0].run == pair[1].run && pair[0].time <= limit && pair[1].time > limit
        });
        let right_end = match in_hole {
            true => (last..=limit).contains(&retention.last),
            false => retention.last == last,
        };
        if retention.first != first || !right_end {
            return Err(format!("{retention:?} instead of {first}..{last}"));
        }

        let whole = (1, Seconds::from(u32::MAX));
        let mut ranges = vec![whole];
        for _ in 0..3 {
            let near = random.within(first, end);
            let length = random.one_of(&[10, 600, 7200, DAY, YEAR]);
            ranges.push((near, near + random.within(0, length)));
        }
        for (from, to) in ranges {
            let points = bench.query(self.tier, self.metric, from, to);
            self.compare(&wanted, &points, (from, to.min(limit)), true)
                .map_err(|e| format!("query {from}..{to}: {e}"))?;
            let points = bench.series(self.tier, self.metric, from, to);
            self.compare(&wanted, &points, (from, to.min(limit)), false)
                .map_err(|e| format!("series {from}..{to}: {e}"))?;
        }
        Ok(())
    }

    fn compare(
        &self,
        wanted: &BTreeMap<Seconds, Wanted>,
        points: &Points,
        (from, to): (Seconds, Seconds),
        skips_after_page: bool,
    ) -> Result<(), String> {
        if let Some(pair) = points.windows(2).find(|pair| pair[0].0 >= pair[1].0) {
            return Err(format!("{} after {}", pair[1].0, pair[0].0));
        }
        let mut points = points.iter().peekable();
        if from <= to {
            for (&time, want) in wanted.range(from..=to) {
                let stored = self.stored[want.index];
                if let Some(found) = points.next_if(|(t, _)| *t <= time) {
                    if *found != (time, Self::value(want.index)) {
                        let value = Self::value(want.index);
                        return Err(format!("{found:?} instead of {:?}", (time, value)));
                    }
                    continue;
                }
                // as in C: after a page, a query goes on one of its steps later
                let is_skipped = skips_after_page
                    && wanted
                        .range(time - 60..time)
                        .any(|(&before, other)| time < before + self.step_of(other.index));
                if !want.may_miss && !is_skipped {
                    return Err(format!("{time} is missing, of run {}", stored.run));
                }
            }
        }
        match points.next() {
            None => Ok(()),
            Some(more) => Err(format!("{more:?} is too much, up to {to}")),
        }
    }
}

/// The steps of one run. The clock is right when `offset` is 0.
struct Run {
    bench: Bench,
    random: Random,
    right: Seconds,
    offset: Seconds,
    lines: Vec<Line>,
    noise: u128,
    log: Vec<String>,
}

impl Run {
    fn new(seed: u64) -> Self {
        let mut lines = Vec::new();
        for tier in 0..2 {
            for step in [1, 2, 10, 60] {
                lines.push(Line {
                    tier,
                    metric: lines.len() as u128,
                    step,
                    stored: Vec::new(),
                    first_left: 0,
                    run: 0,
                    collector: None,
                    last: 0,
                    is_new: true,
                });
            }
        }
        Self {
            // files of 512 KiB
            bench: Bench::new(5 << 19),
            random: Random(seed),
            right: START,
            offset: 0,
            lines,
            noise: 1000,
            log: Vec::new(),
        }
    }

    fn step(&mut self) {
        match self.random.within(0, 99) {
            0..=44 => {
                let length = self.random.one_of(&[30, 300, 3000, 6000]);
                let length = self.random.within(1, length);
                self.log.push(format!("collect {length}"));
                self.collect(length);
            }
            45..=54 => {
                self.log.push("flush".into());
                self.bench.engine().flush();
            }
            55..=62 => {
                let line = self.random.one_of(&[0, 1, 2, 3, 4, 5, 6, 7]);
                self.log.push(format!("close the page of {line}"));
                let line = &mut self.lines[line];
                line.run += 1;
                if let Some(collector) = &mut line.collector {
                    collector.flush();
                }
            }
            63..=67 => {
                let line = self.random.one_of(&[0, 1, 2, 3, 4, 5, 6, 7]);
                self.log.push(format!("end the collector of {line}"));
                self.lines[line].collector = None;
                if self.random.within(0, 1) == 1 {
                    self.log.push("begin another one".into());
                    self.lines[line].begin(&self.bench);
                }
            }
            68..=70 => {
                let line = self.random.one_of(&[0, 1, 2, 3, 4, 5, 6, 7]);
                let step = self.random.one_of(&[1, 2, 10, 60]);
                self.log.push(format!("{line} every {step}"));
                let line = &mut self.lines[line];
                // the same interval goes on in the same page
                line.run += u32::from(step != line.step);
                line.step = step;
                if let Some(collector) = &mut line.collector {
                    collector.set_update_every(step);
                }
            }
            71..=76 => {
                self.log.push("restart".into());
                self.lines.iter_mut().for_each(|line| line.collector = None);
                self.bench.restart();
            }
            77..=80 => {
                let tier = self.random.one_of(&[0, 1]);
                self.log.push(format!("rotate {tier}"));
                self.rotate(tier);
            }
            81..=89 if self.offset != 0 => {
                self.log.push("the clock is right".into());
                self.offset = 0;
            }
            _ => {
                let far = self
                    .random
                    .one_of(&[30, 10 * MINUTE, 180 * MINUTE, 30 * DAY, 20 * YEAR]);
                self.offset = self.random.within(-far, far);
                self.log.push(format!("the clock is {} ahead", self.offset));
            }
        }
        self.bench.set_clock(self.right + self.offset);
    }

    fn collect(&mut self, length: Seconds) {
        let end = self.right + length;
        while self.right < end {
            let before = self.bench.now();
            self.right = end.min(self.right + 10);
            self.bench.set_clock(self.right + self.offset);
            for line in &mut self.lines {
                line.collect(&self.bench, before);
            }
        }
    }

    /// Fills files of a tier until one is deleted.
    fn rotate(&mut self, tier: usize) {
        let deleted = || self.bench.engine().statistics().tiers[tier].files_deleted;
        let before = deleted();
        let now = self.bench.now();
        while deleted() == before {
            for _ in 0..40 {
                self.noise += 1;
                let mut collector = self.bench.collect(tier, self.noise, 1);
                for time in now - 1000..=now {
                    let value = self.random.next() as u32;
                    collector.store(sample(time, f64::from(value)));
                }
            }
            self.bench.engine().flush();
            // indexes of the full files
            self.bench.engine().check_files();
            self.bench.engine().flush();
        }
    }

    fn check(&mut self) -> Result<(), String> {
        // full extents are written while nobody waits for it
        for tier in &self.bench.engine().tiers {
            let is_writing = || {
                let queue = lock(&tier.queue);
                queue.is_writing() || queue.unwritten() >= 109
            };
            while is_writing() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for (i, line) in self.lines.iter_mut().enumerate() {
            line.check(&self.bench, &mut self.random)
                .map_err(|e| format!("metric {i}, every {} s: {e}", line.step))?;
        }
        Ok(())
    }
}

/// Returns the number of samples that were stored.
fn random_steps(seed: u64, steps: usize) -> usize {
    let mut run = Run::new(seed);
    for step in 0..steps {
        run.step();
        if let Err(error) = run.check() {
            let from = run.log.len().saturating_sub(25);
            panic!(
                "seed {seed}, step {step}, clock {} ({} ahead): {error}\nafter {:#?}",
                run.bench.now(),
                run.offset,
                &run.log[from..]
            );
        }
    }
    run.lines.iter().map(|line| line.stored.len()).sum()
}

#[test]
fn random_steps_serve_what_the_list_says() {
    let (seed, runs, steps) = match std::env::var("ND_CLOCK_TEST") {
        Ok(asked) => {
            let mut numbers = asked.split(':').map(|n| n.parse::<u64>().unwrap());
            let mut next = || numbers.next().expect("SEED:RUNS:STEPS");
            (next(), next(), next())
        }
        Err(_) => (1, 4, 60),
    };
    let samples: usize = (seed..seed + runs)
        .map(|seed| random_steps(seed, steps as usize))
        .sum();
    println!("{runs} runs of {steps} steps with {samples} samples");
}

// ---- cases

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
            while deleted() == before && round > 6 {
                bench.fill_file(&mut noise);
            }
            done.store(true, Relaxed);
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
