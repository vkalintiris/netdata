// SPDX-License-Identifier: GPL-3.0-or-later
//! Random metrics and windows: the rows must be those of [`Plain`], and no switch of tiers may lose a second.
//!
//! `ND_QUERY_CASES` sets how many (`cargo test --release -p nd-query random`), `ND_QUERY_SEED` the first of them; a
//! failure names its seed, and `ND_QUERY_CASES=1 ND_QUERY_SEED=<seed>` repeats it alone.

use nd_base::{STORAGE_TIERS, Seconds, SnFlags, StoragePoint};
use nd_storage::{Priority, Retention};
use nd_timegroup::{Aggregator, Smoothing, TimeGrouping};

use super::{Stored, plain::Plain};
use crate::engine;
use crate::execute::{Buffers, Samples, Settings, prepare, run};
use crate::flags::{Options, ValueFlags};
use crate::plan::{TierData, Tiers};
use crate::window::{self, Database, Window, WindowRequest};

/// A multiple of a day.
const BASE: Seconds = 1_699_920_000;

/// SplitMix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Both ends included.
    fn between(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next() % (high - low + 1) as u64) as i64
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.next().is_multiple_of(n)
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.next() as usize % from.len()]
    }
}

/// The samples of one metric at tier 0.
fn samples(random: &mut Random, interval: Seconds) -> Vec<StoragePoint> {
    let mut points = Vec::new();
    let mut end = BASE + random.between(0, 50) * interval;
    let mut step = interval;
    let scale = random.pick(&[1.0, 0.1, 1e-7, 1e12]);
    let negative = random.one_in(3);
    while points.len() < 1500 {
        // the lengths of rows and of coarse points are about these
        let length = random.pick(&[1, 2, 5, 30, 200]);
        let length = random.between(1, length);
        let kind = random.between(0, 9);
        if kind == 0 {
            // nothing is stored
            end += length * step;
            continue;
        }
        if kind == 1 && random.one_in(4) {
            step = interval * random.between(1, 4);
        }
        let constant = random.between(0, 3) as f64;
        for _ in 0..length {
            end += step;
            let value = match kind {
                2 => f64::NAN,
                3 => constant,
                4 => 0.0,
                _ => random.between(if negative { -500 } else { 0 }, 1000) as f64 * scale,
            };
            let anomalous = value.is_finite() && random.one_in(7);
            points.push(StoragePoint {
                start_time: end - step,
                end_time: end,
                sum: value,
                min: value,
                max: value,
                anomaly_count: u32::from(anomalous),
                flags: if random.one_in(40) {
                    SnFlags::RESET
                } else {
                    SnFlags::NONE
                },
                ..StoragePoint::GAP
            });
        }
        if random.one_in(12) {
            break;
        }
    }
    points
}

/// What a tier with this interval makes of them.
fn rolled_up(samples: &[StoragePoint], width: Seconds) -> Vec<StoragePoint> {
    let mut points: Vec<StoragePoint> = Vec::new();
    for sample in samples {
        let end = (sample.end_time + width - 1) / width * width;
        if points.last().is_none_or(|p| p.end_time != end) {
            points.push(StoragePoint {
                start_time: end - width,
                end_time: end,
                ..StoragePoint::GAP
            });
        }
        let point = points.last_mut().unwrap();
        point.flags = point.flags.with(sample.flags);
        if !sample.sum.is_finite() {
            continue;
        }
        if point.sum.is_nan() {
            *point = StoragePoint {
                start_time: point.start_time,
                end_time: point.end_time,
                flags: point.flags,
                ..*sample
            };
        } else {
            point.sum += sample.sum;
            point.min = point.min.min(sample.min);
            point.max = point.max.max(sample.max);
            point.count += 1;
            point.anomaly_count += sample.anomaly_count;
        }
    }
    points
}

/// Repeats points, steps back in time, or loses and widens some.
fn damage(random: &mut Random, points: &mut Vec<StoragePoint>) {
    for _ in 0..random.between(1, 4) {
        if points.is_empty() {
            return;
        }
        let at = random.between(0, points.len() as i64 - 1) as usize;
        let length = random.between(1, 20) as usize;
        let some: Vec<_> = points[at..(at + length).min(points.len())].to_vec();
        match random.between(0, 4) {
            0 => drop(points.splice(at..at, some)),
            1 => drop(points.splice(
                at..at,
                vec![some[0]; random.pick(&[1, 3, 99, 100, 101, 250])],
            )),
            2 => points[at..at + some.len()].reverse(),
            3 => drop(points.drain(at..at + some.len())),
            _ => points[at].start_time -= random.between(1, 100),
        }
    }
}

pub(super) struct Case {
    pub metrics: Vec<Option<(Stored, u32)>>,
    pub window: Window,
    pub grouping: TimeGrouping,
    pub grouping_options: &'static str,
    pub options: Options,
    pub forced: Option<usize>,
    pub resampling: Seconds,
    pub stored_as_rate: bool,
    pub last_value: Option<f64>,
}

impl Case {
    /// `None` when the numbers give no window.
    fn new(random: &mut Random) -> Option<Self> {
        let interval = random.pick(&[1, 1, 1, 2, 5, 10]);
        let samples = samples(random, interval);
        let (first, last) = (samples.first()?.end_time, samples.last()?.end_time);
        let duration = last - first + interval;

        let mut metrics = Vec::new();
        let mut width = interval;
        let tiers = random.pick(&[1, 2, 2, 3, 3]);
        for tier in 0..tiers {
            let mut points = if tier == 0 {
                samples.clone()
            } else {
                width *= random.pick(&[2, 5, 6, 10, 60]);
                rolled_up(&samples, width)
            };
            // finer tiers start later, and coarser ones end sooner
            if tier + 1 < tiers && !random.one_in(4) {
                let from = first + random.between(0, duration);
                points.retain(|p| p.end_time >= from);
            }
            if tier > 0 {
                let until = last - random.between(0, 2) * width - random.between(0, duration / 4);
                points.retain(|p| p.end_time <= until);
            }
            if random.one_in(8) {
                points.retain(|_| !random.one_in(10));
            }
            let ends = points.first().zip(points.last());
            let kept = ends.map(|(first, last)| Retention {
                first: first.end_time,
                last: last.end_time,
            });
            if random.one_in(10) {
                damage(random, &mut points);
            }
            metrics.push(kept.map(|kept| (Stored::new(points, kept), width as u32)));
        }

        let grouping = random.pick(TimeGrouping::NAMES).1;
        // average and sum are most of what is asked
        let grouping = random.pick(&[grouping, grouping, TimeGrouping::Average, TimeGrouping::Sum]);
        let grouping_options = if grouping.is_condition() {
            random.pick(&[
                ">0",
                "=0",
                "!=gap",
                "gap",
                "<100",
                ">=500",
                "",
                "!=0",
                "=previous",
            ])
        } else {
            random.pick(&["", "", "10", "99.5"])
        };
        let grouping_options = match grouping.check_options(grouping_options) {
            Ok(()) => grouping_options,
            Err(_) => ">1",
        };
        let mut options = Options::empty();
        for (option, n) in [
            (Options::ABSOLUTE, 4),
            (Options::ANOMALY_BIT, 6),
            (Options::UNALIGNED, 3),
            (Options::NATURAL_POINTS, 3),
            (Options::VIRTUAL_POINTS, 3),
        ] {
            options.set(option, random.one_in(n));
        }
        let forced = random
            .one_in(5)
            .then(|| random.between(0, tiers - 1) as usize);
        let resampling = if random.one_in(6) {
            random.pick(&[10, 60, 90, 600])
        } else {
            0
        };
        // rows from a fraction of a point to all of it
        let points = random.pick(&[1, 2, 7, 40, 300, 2000]);
        let points = random.between(1, points) as usize;
        let after = first + random.between(-duration / 5, duration);
        let before = after + random.between(1, duration + duration / 5 + 1);
        let window = window::calculate(
            &WindowRequest {
                after,
                before,
                points,
                now: last + 100_000,
                resampling,
                options,
                latest: grouping == TimeGrouping::Latest,
            },
            &Database {
                kept: Some(Retention { first, last }),
                update_every: interval,
                tier_update_every: None,
            },
        )?;
        Some(Self {
            metrics,
            window,
            grouping,
            grouping_options,
            options,
            forced,
            resampling,
            stored_as_rate: random.one_in(2),
            last_value: random.one_in(2).then(|| random.between(-3, 3) as f64),
        })
    }

    pub(super) fn tiers(&self) -> Tiers<'_> {
        let mut tiers: Tiers = [None; STORAGE_TIERS];
        for (slot, metric) in tiers.iter_mut().zip(&self.metrics) {
            *slot = metric
                .as_ref()
                .map(|(metric, interval)| TierData::new(metric, *interval));
        }
        tiers
    }

    fn aggregator(&self) -> Aggregator {
        engine::aggregator(
            self.grouping,
            self.grouping_options,
            &Smoothing::default(),
            &self.window,
        )
    }

    fn run(&self, samples: &mut Samples, buffers: &mut Buffers) {
        let settings = Settings::new(
            self.window,
            self.grouping,
            self.options,
            self.forced,
            Priority::Normal,
            self.resampling,
        );
        let tiers = self.tiers();
        let prepared = prepare(
            &settings,
            &tiers,
            self.stored_as_rate,
            self.last_value,
            buffers,
        );
        let stop = || Ok(());
        run(
            &settings,
            prepared,
            &mut self.aggregator(),
            samples,
            buffers,
            &stop,
        )
        .unwrap();
    }
}

fn first_cases() -> (u64, u64) {
    let number = |name: &str, default| {
        std::env::var(name).map_or(default, |text| text.parse::<u64>().unwrap())
    };
    (number("ND_QUERY_SEED", 1), number("ND_QUERY_CASES", 20_000))
}

/// Conditions about gaps and about the value before need the order and the number of gaps, which `Plain` does not have.
fn is_plain(case: &Case) -> bool {
    let gaps = case.grouping_options.contains("gap");
    !(case.grouping.is_condition() && (gaps || case.grouping_options.contains("previous")))
}

#[test]
fn rows_are_as_the_words_say() {
    let (seed, cases) = first_cases();
    let (mut samples, mut buffers) = (Samples::default(), Buffers::default());
    let (mut compared, mut joined, mut rows) = (0, 0, 0);
    for seed in seed..seed + cases {
        let Some(case) = Case::new(&mut Random(seed)).filter(is_plain) else {
            continue;
        };
        case.run(&mut samples, &mut buffers);
        let Some(plain) = Plain::new(&case, &samples.plan) else {
            continue;
        };
        compared += 1;
        joined += usize::from(samples.plan.entries().len() > 1);
        let mut aggregator = case.aggregator();
        let mut counted = 0;
        for row in 0..plain.rows() {
            let expected = plain.row(row, &mut aggregator);
            counted += expected.counted;
            let flags = samples.flags[row];
            let value = (!flags.contains(ValueFlags::EMPTY)).then_some(samples.values[row]);
            let reset = flags.contains(ValueFlags::RESET);
            let near = match (expected.value, value) {
                (Some(a), Some(b)) => (a - b).abs() <= 1e-9 * plain.largest,
                (a, b) => a == b,
            };
            assert!(
                near && (expected.anomaly_rate, expected.reset) == (samples.anomaly[row], reset),
                "seed {seed}: {:?} {:?} {:?}, {:?}, {:?}: row {row} is {value:?} {} {reset}, not {expected:?}",
                case.grouping,
                case.grouping_options,
                case.options,
                case.window,
                samples.plan,
                samples.anomaly[row],
            );
            rows += 1;
        }
        assert_eq!(samples.stats.count, counted, "seed {seed}: samples");
    }
    println!("{compared} of {cases} cases, {joined} with more tiers, {rows} rows");
    assert!(compared > cases / 5);
}

/// Where all tiers have the same rate without a hole, no switch may lose or repeat a second.
#[test]
fn switches_of_tiers_keep_every_second() {
    let (seed, cases) = first_cases();
    let (mut samples, mut buffers) = (Samples::default(), Buffers::default());
    let mut switched = 0;
    for seed in seed..seed + cases {
        let random = &mut Random(seed);
        // as the database has them: each tier a whole number of points of the one below
        let middle = random.between(2, 20);
        let widths = [1, middle, middle * random.pick(&[2, 6, 60])];
        // the finer a tier, the later it starts
        let coarse = widths[2] + random.between(1, 200);
        let starts = [random.between(400, 800), random.between(0, 400), 0].map(|s| coarse + s);
        let last = coarse + widths[2] + random.between(1000, 3000);
        let metrics = widths.into_iter().zip(starts).map(|(width, start)| {
            let first = if width == widths[2] {
                0
            } else {
                start / width * width
            };
            Some(super::steady(width, first, last / width * width, 1.0))
        });
        let width = random.between(1, 200);
        let grouping = random.pick(&[
            TimeGrouping::Sum,
            TimeGrouping::Average,
            TimeGrouping::Max,
            TimeGrouping::PercentageOfTime,
            TimeGrouping::PercentageOfSamples,
        ]);
        let case = Case {
            metrics: metrics.collect(),
            window: super::window(BASE + coarse, ((last - coarse) / width) as usize, width),
            grouping,
            grouping_options: if grouping.is_condition() { ">0" } else { "" },
            options: Options::empty(),
            forced: None,
            resampling: 0,
            stored_as_rate: true,
            last_value: None,
        };
        case.run(&mut samples, &mut buffers);
        switched += usize::from(samples.plan.entries().len() > 1);
        let expected = match grouping {
            TimeGrouping::Sum => width as f64,
            _ if grouping.is_condition() => 100.0,
            _ => 1.0,
        };
        for (row, value) in samples.values.iter().enumerate() {
            assert!(
                (value - expected).abs() < 1e-6,
                "seed {seed}: {grouping:?}, row {row} is {value}, not {expected}: {:?}, {:?}, {widths:?}",
                case.window,
                samples.plan,
            );
        }
    }
    println!("{switched} of {cases} cases with a switch");
}
