// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts of the daemon on this engine while our clock and that of a child go wrong and right again, by random steps.
//!
//! `ND_CLOCK_MODEL_TEST=SEED:RUNS` makes other runs than the fixed ones.

use std::sync::atomic::Ordering::Relaxed;

use nd_base::{Seconds, StoragePoint};
use nd_storage::Priority;

use super::clock_tests::Random;
use super::model_tests::{GROUPINGS, START, Source, World};

/// How far a clock can be ahead: about the minute that charts wait for it, and far beyond.
const AHEAD: [Seconds; 7] = [0, 30, 50, 61, 100, 700, 3700];

#[derive(Clone, Copy, Debug)]
enum Step {
    OurClock(Seconds),
    ChildClock(Seconds),
    DefineAgain,
    Restart,
    /// So many intervals. The second dimension is not always there.
    Collect {
        source: Source,
        intervals: Seconds,
        both: bool,
    },
}

/// What is known without the daemon: up to where each dimension has samples that keep others out.
struct Expected {
    every: Seconds,
    /// The latest that the chart was given since it was defined or started again; 0 for nothing.
    chart_until: Seconds,
    /// For each dimension, the end of its last sample.
    until: [Seconds; 2],
    /// Nothing was stored since the collection began.
    is_new: [bool; 2],
    /// The collection of tier 1 began with samples that are ahead. When the limit of what counts is then in a hole of a page,
    /// its last sample is believed to be there, later than it is, and tier 1 waits until then.
    is_tier_1_late: bool,
    /// Which dimensions the last update had, for an own chart.
    collected: [bool; 2],
}

impl Expected {
    /// Collection goes on after what a reader sees when it begins. When all is ahead of our clock, nothing counts.
    fn begin(world: &World, every: Seconds, is_tier_1_late: bool) -> Self {
        let now = world.clock.load(Relaxed);
        let until = [0, 1].map(|dimension| {
            let metric = &world.dimensions[dimension].metrics[0];
            let seen = metric.retention().filter(|has| has.last <= now + 1);
            seen.map_or(0, |has| has.last)
        });
        Self {
            every,
            chart_until: 0,
            until,
            is_new: [true; 2],
            is_tier_1_late,
            collected: [false; 2],
        }
    }

    /// The rule of the model, said once more: more than a minute ahead of our clock, and a sample that is a minute or more
    /// before the last one. All dimensions start again together, also those without a sample now.
    fn restart_if_set_back(&mut self, time: Seconds, ours: Seconds) {
        if self.chart_until > ours + 60 && self.chart_until - time >= 60 {
            self.chart_until = 0;
            self.until = [time - 1; 2];
            self.is_new = [false; 2];
            self.is_tier_1_late = false;
            self.collected = [false; 2];
        }
    }

    /// Whether the sample that ends at `time` must be found in the storage. Call it before `took`.
    fn must_store(&self, source: Source, dimension: usize, time: Seconds) -> bool {
        // A sample that is not later than the last one is ignored, because samples stay in order. While that is so, the
        // clock was set back by less than a minute, or our clock does not show that one was.
        let is_later = time > self.until[dimension];
        // An own chart makes a value of two updates. After more than one interval, it may store gaps.
        let has_two = self.chart_until + self.every == time && self.collected[dimension];
        is_later && (source != Source::Own || has_two)
    }

    /// The collection began when our clock was ahead of what it is now, and nothing was stored since. Then the engine looks
    /// at the clock again before it ignores a sample, as if the collection began now.
    fn look_again(&mut self, world: &World, dimension: usize, time: Seconds, ours: Seconds) {
        let until = self.until[dimension];
        if self.is_new[dimension] && time <= until && until > ours + 1 {
            // gaps too: they are in pages like samples
            let metric = &world.dimensions[dimension].metrics[0];
            let mut seen = metric.query(1, ours + 1, Priority::Normal);
            let ends = std::iter::from_fn(|| seen.next()).map(|point| point.end_time);
            let last = ends.take_while(|end| *end <= ours + 1).last();
            self.until[dimension] = last.unwrap_or(0);
        }
    }

    fn took(&mut self, dimension: usize, time: Seconds) {
        self.until[dimension] = self.until[dimension].max(time);
        self.is_new[dimension] = false;
    }
}

struct Run {
    /// None only while it starts again.
    world: Option<World>,
    expected: Expected,
    random: Random,
    every: Seconds,
    /// The chart is collected here, not by a child.
    is_own: bool,
    /// The latest sample ever.
    latest: Seconds,
    /// The right time.
    right: Seconds,
    our_error: Seconds,
    child_error: Seconds,
    seed: u64,
    steps: Vec<Step>,
}

impl Run {
    fn new(seed: u64) -> Self {
        let mut random = Random(seed);
        let every = random.one_of(&[1, 1, 10]);
        let is_own = random.within(0, 2) == 0;
        let world = World::new(every as u32);
        Self {
            expected: Expected::begin(&world, every, false),
            world: Some(world),
            random,
            every,
            is_own,
            latest: 0,
            right: START + 7200,
            our_error: 0,
            child_error: 0,
            seed,
            steps: Vec::new(),
        }
    }

    fn world(&self) -> &World {
        self.world.as_ref().unwrap()
    }

    fn fail(&self, what: &str) -> ! {
        let Self {
            seed, every, steps, ..
        } = self;
        let steps: String = steps.iter().map(|step| format!("\n{step:?}")).collect();
        panic!("{what}\nseed {seed}, an interval of {every} s, these steps:{steps}");
    }

    fn step(&mut self) -> usize {
        let step = match self.random.within(0, 19) {
            0..=3 => Step::OurClock(self.random.one_of(&AHEAD)),
            4..=7 => Step::ChildClock(self.random.one_of(&AHEAD)),
            8 => Step::DefineAgain,
            9 => Step::Restart,
            _ => Step::Collect {
                source: match self.is_own {
                    true => Source::Own,
                    false => self.random.one_of(&[Source::Points, Source::History]),
                },
                intervals: self.random.one_of(&[3, 20, 130, 300]),
                both: self.random.within(0, 2) != 0,
            },
        };
        self.steps.push(step);
        match step {
            Step::OurClock(error) => self.our_error = error,
            Step::ChildClock(error) => self.child_error = error,
            Step::DefineAgain => {
                self.set_clock();
                self.world.as_mut().unwrap().define_again();
                self.begin();
            }
            Step::Restart => {
                self.set_clock();
                self.world = self.world.take().map(World::restart);
                self.begin();
            }
            Step::Collect {
                source,
                intervals,
                both,
            } => return self.collect(source, intervals, both),
        }
        0
    }

    fn begin(&mut self) {
        let is_ahead = self.latest > self.right;
        self.expected = Expected::begin(self.world(), self.every, is_ahead);
    }

    fn set_clock(&self) {
        let ours = self.right + self.our_error;
        self.world().clock.store(ours, Relaxed);
    }

    /// Answers how many samples were looked for.
    fn collect(&mut self, source: Source, intervals: Seconds, both: bool) -> usize {
        let mut checked = 0;
        // the first of the samples of `always` that follow each other without a hole
        let mut unbroken = None;
        let mut last = 0;
        for _ in 0..intervals {
            self.right += self.every;
            let ours = self.right + self.our_error;
            let time = match source {
                Source::Own => ours,
                _ => self.right + self.child_error,
            };
            let time = time - time % self.every;
            self.expected.restart_if_set_back(time, ours);
            // the first update of an own chart gives nothing to the storage
            let is_given = source != Source::Own || self.expected.chart_until != 0;
            for dimension in (0..1 + usize::from(both)).filter(|_| is_given) {
                let world = self.world.as_ref().unwrap();
                self.expected.look_again(world, dimension, time, ours);
            }
            let value = Self::value(time);
            if !self.world().collect(source, ours, time, value, both) {
                continue;
            }
            for dimension in 0..1 + usize::from(both) {
                let must = self.expected.must_store(source, dimension, time);
                let found = self.world().points(dimension, 0, time, time);
                // pages of tier 0 keep about seven digits
                let is_found = found.iter().any(|p| (p.sum - value).abs() < 0.01);
                checked += usize::from(must);
                if must && !is_found {
                    self.fail(&format!(
                        "dimension {dimension} has {found:?} at {time}, not {value}; our clock says {ours}"
                    ));
                }
                if must {
                    self.expected.took(dimension, time);
                }
                self.expected.collected[dimension] = true;
                if dimension == 0 {
                    unbroken = must.then(|| unbroken.unwrap_or(time));
                }
            }
            if !both {
                self.expected.collected[1] = false;
                if source == Source::Own {
                    // it has a gap there, which counts as its last sample
                    self.expected.until[1] = self.expected.until[1].max(time);
                }
            }
            self.expected.chart_until = self.expected.chart_until.max(time);
            last = time;
            self.latest = self.latest.max(time);
        }
        if let Some(first) = unbroken {
            self.check_tier_1(first, last);
        }
        checked
    }

    /// Small whole numbers, which differ from one window to the next.
    fn value(time: Seconds) -> f64 {
        (time % 977) as f64
    }

    /// Whole windows of samples that all were stored, from `first` to `last`, are points of tier 1.
    fn check_tier_1(&self, first: Seconds, last: Seconds) {
        let window = self.every * Seconds::from(GROUPINGS[1]);
        if self.expected.is_tier_1_late {
            return;
        }
        let mut end = first - first.rem_euclid(window) + window;
        // the window of the first sample can have older ones too
        let mut is_whole = false;
        // the last one or two wait for their turn
        while end + 2 * window <= last {
            let samples = (1..=GROUPINGS[1].into()).map(|n| end - window + n * self.every);
            let sum: f64 = samples.map(Self::value).sum();
            let found = self.world().points(0, 1, end, end);
            let is_right = |point: &StoragePoint| match is_whole {
                true => point.count == GROUPINGS[1] && (point.sum - sum).abs() < 0.1,
                false => Seconds::from(point.count) >= (end - first) / self.every,
            };
            if !found.iter().any(is_right) {
                self.fail(&format!(
                    "tier 1 has {found:?} at {end}, not {sum}; samples since {first}"
                ));
            }
            is_whole = true;
            end += window;
        }
    }
}

#[test]
fn samples_that_are_later_are_always_stored() {
    let (seed, runs) = match std::env::var("ND_CLOCK_MODEL_TEST") {
        Ok(asked) => {
            let (seed, runs) = asked.split_once(':').expect("SEED:RUNS");
            (seed.parse().unwrap(), runs.parse().unwrap())
        }
        Err(_) => (1, 150),
    };
    let mut checked = 0;
    for seed in seed..seed + runs {
        let mut run = Run::new(seed);
        checked += (0..30).map(|_| run.step()).sum::<usize>();
    }
    println!("{runs} runs with {checked} samples");
    assert!(checked > 100 * runs as usize);
}
