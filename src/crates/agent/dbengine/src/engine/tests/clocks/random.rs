// SPDX-License-Identifier: GPL-3.0-or-later
//! Random steps, against a plain list of what was stored.
//!
//! `ND_CLOCK_TEST=SEED:RUNS:STEPS` makes other runs than the fixed ones.

use super::*;
use crate::engine::live::MetricRef;

/// Whole numbers up to here are exact in the pages of all tiers.
const VALUES: usize = 99_991;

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
            random: Random::new(seed),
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
                    let value = self.random.number() as u32;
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
            wait_until("the full extents are written", || !is_writing());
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
