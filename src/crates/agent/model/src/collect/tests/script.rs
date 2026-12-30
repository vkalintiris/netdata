// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs sequences of input and compares what is stored with what C stored.
//!
//! How `cases.txt` was made: random scripts ran through `rrdset-collection.c`, `rrddim-collection.c` and
//! `rrddim-backfill.c` of revision 5e09cda807, compiled with an engine that prints what it gets. That C was patched first,
//! with a21f6b017b and db37f5bdf3, and where it is wrong and this code differs on purpose:
//!
//! - a counter that overflows grows by one more; the last value also decides the range it overflowed in;
//! - the last interval of an update gets the value itself, also when the chart is not aligned to its interval;
//! - time never goes backwards between updates, where C gets a huge unsigned number;
//! - totals of counters add exact differences;
//! - a tier that is backfilled does not get the point being stored twice.
//!
//! Three cases end early, before an update that C takes though the clock stepped back: see [`Timing::After`].
//!
//! In the file, the lines after an input line are its results: `=` a stored sample, `F` a flush, `U` a new interval, `S` the
//! state of the chart and `D` that of a dimension. Doubles are bits in hexadecimal. `ND_COLLECT_CASES` names another file.
//! `ND_COLLECT_TIER0` compares only tier 0, for results of older revisions.

use std::{collections::VecDeque, sync::Arc};

use nd_base::{Algorithm, DbMode, SnFlags, StoragePoint};
use nd_storage::Sample;

use super::world::{Event, Shape, World, spec};
use crate::{
    collect::{Anomalies, Now, ReplicatedState, Timing},
    *,
};

struct Predictor;
impl Hooks for Predictor {
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        time: i64,
        _: f64,
        exists: bool,
    ) -> Option<bool> {
        Some(exists && (time + number::<i64>(&dimension.id)) % 7 == 0)
    }
}

fn number<T: std::str::FromStr>(text: &str) -> T {
    text.parse()
        .unwrap_or_else(|_| panic!("not a number: {text}"))
}
fn double(text: &str) -> f64 {
    match text.strip_prefix('x') {
        Some(bits) => f64::from_bits(u64::from_str_radix(bits, 16).unwrap()),
        None => number(text),
    }
}
fn collected(text: &str) -> Collected {
    if text.starts_with('x') {
        Collected::Float(double(text))
    } else {
        Collected::Integer(number(text))
    }
}
fn flags(text: &str) -> SnFlags {
    SnFlags(u32::from_str_radix(text, 16).unwrap())
}
fn at(wall: &str) -> Now {
    Now {
        wall: number(wall),
        since_boot: 1,
    }
}

fn same(ours: f64, theirs: f64) -> bool {
    ours.is_nan() && theirs.is_nan()
        || (ours - theirs).abs() <= 1e-9 * ours.abs().max(theirs.abs()).max(1.0)
}
fn bits(text: &str) -> f64 {
    f64::from_bits(u64::from_str_radix(text, 16).unwrap())
}

fn new_world(words: &[&str]) -> World {
    let shape = Shape {
        gap_when_lost: number(words[2]),
        backfill: match words[3] {
            "none" => Backfill::None,
            "full" => Backfill::Full,
            _ => Backfill::New,
        },
        modulo: Some(number(words[4])),
        entries: number(words[5]),
        mode: if words[6] == "1" {
            DbMode::Alloc
        } else {
            DbMode::DbEngine
        },
        update_every: number(words[7]),
        store_first: words[8] == "1",
        groupings: words[9..].iter().map(|word| number(word)).collect(),
    };
    World::new(shape, Arc::new(Predictor))
}

struct Run {
    world: World,
    replication: Option<collect::Replication>,
}

impl Run {
    fn input(&mut self, words: &[&str]) {
        let chart = self.world.chart.clone();
        let dimensions = self.world.dimensions.clone();
        if !matches!(words[0], "r" | "rd" | "rs" | "rend") {
            self.replication.take();
        }
        let begin = || chart.begin_replication(at("0")).unwrap();
        match words[0] {
            "dim" => {
                let algorithm = match words[1] {
                    "0" => Algorithm::Absolute,
                    "1" => Algorithm::Incremental,
                    "2" => Algorithm::PercentOfIncrementalRow,
                    _ => Algorithm::PercentOfAbsoluteRow,
                };
                self.world.add(DimensionSpec {
                    multiplier: number(words[2]),
                    divisor: number(words[3]),
                    float: words[4] == "1",
                    ignore_resets: words[5] == "1",
                    ..spec(algorithm)
                });
            }
            "seed" => {
                let (dimension, tier): (usize, usize) = (number(words[1]), number(words[2]));
                let every = i64::from(chart.update_every());
                let grouping =
                    i64::from(chart.lock_collection().dimensions()[dimension].tiers[tier].grouping);
                let sum = double(words[4]);
                let count: u32 = number(words[5]);
                let source = match dimensions[dimension].info().algorithm {
                    Algorithm::Incremental => SnFlags::COUNTER_SOURCE,
                    _ => SnFlags::ORDINARY_SOURCE,
                };
                let end_time: i64 = number(words[3]);
                self.world
                    .points(dimension, tier)
                    .lock()
                    .push(StoragePoint {
                        min: sum / f64::from(count),
                        max: sum / f64::from(count),
                        sum,
                        start_time: end_time - every * grouping,
                        end_time,
                        count,
                        flags: SnFlags::NOT_ANOMALOUS.with(source),
                        ..StoragePoint::UNSET
                    });
            }
            "sync" => {
                chart.set_flags(ChartFlags::SYNC_CLOCK);
            }
            "ue" => chart.set_update_every(number(words[1])),
            "u" => {
                let mut update = chart.begin_update(at(words[1])).unwrap();
                let (timing, values) = match words[2] {
                    "now" => (Timing::Now, &words[3..]),
                    "at" => (Timing::At(number(words[3])), &words[4..]),
                    kind => (
                        Timing::After {
                            elapsed: number(words[3]),
                            trusted: kind == "trust",
                            at: None,
                        },
                        &words[4..],
                    ),
                };
                for (dimension, value) in dimensions.iter().zip(values) {
                    if *value != "-" {
                        update.set(dimension, collected(value)).unwrap();
                    }
                }
                update.finish(timing);
            }
            "p" => {
                let anomalies = if words[4] == "child" {
                    Anomalies::Child
                } else {
                    Anomalies::Here
                };
                let end = number(words[3]);
                let mut points = chart
                    .begin_points(at(words[1]), number(words[2]), end, end, anomalies)
                    .unwrap();
                for (dimension, point) in dimensions.iter().zip(words[5..].chunks(3)) {
                    if point[0] != "-" {
                        points
                            .store(
                                dimension,
                                collected(point[0]),
                                double(point[1]),
                                flags(point[2]),
                            )
                            .unwrap();
                    }
                }
                points.finish();
            }
            "r" => {
                let replication = self.replication.get_or_insert_with(begin);
                let end = number(words[2]);
                replication.point(number(words[1]), end, Some(end)).unwrap();
                for (dimension, point) in dimensions.iter().zip(words[3..].chunks(2)) {
                    if point[0] != "-" {
                        replication
                            .store(dimension, double(point[0]), flags(point[1]))
                            .unwrap();
                    }
                }
            }
            "rd" => {
                let state = ReplicatedState {
                    last_collected_time: number(words[2]),
                    last_collected: collected(words[3]),
                    last_calculated: double(words[4]),
                    last_stored: double(words[5]),
                };
                let dimension = &dimensions[number::<usize>(words[1])];
                let replication = self.replication.as_mut().unwrap();
                replication.restore_dimension(dimension, state).unwrap();
            }
            "rs" => {
                let replication = self.replication.as_mut().unwrap();
                replication.restore_chart(number(words[1]), number(words[2]));
            }
            "rend" => {
                let replication = self.replication.take().unwrap();
                match number(words[1]) {
                    0 => replication.finish(),
                    every => replication.finish_and_go_live(every, 0),
                }
            }
            "end" => {
                for state in chart.lock_collection().dimensions_mut() {
                    state.finish_collectors(DbMode::DbEngine);
                }
            }
            other => panic!("unknown input {other}"),
        }
    }

    fn check(&self, words: &[&str], events: &mut VecDeque<(usize, usize, Event)>) -> Option<bool> {
        let mut event = || {
            let (dimension, tier, event) = events.pop_front()?;
            (dimension == number(words[1]) && tier == number(words[2])).then_some(event)
        };
        Some(match words[0] {
            "=" => {
                let Event::Stored(Sample {
                    end_time,
                    sum,
                    min,
                    max,
                    count,
                    anomaly_count,
                    flags: ours,
                }) = event()?
                else {
                    return None;
                };
                end_time == number(words[3])
                    && same(sum, bits(words[4]))
                    && same(min, bits(words[5]))
                    && same(max, bits(words[6]))
                    && count == number(words[7])
                    && anomaly_count == number(words[8])
                    && if std::env::var_os("ND_COLLECT_TIER0").is_some() {
                        // that revision had no counter pages
                        ours.0 & SnFlags::USER.0 == flags(words[9]).0 & SnFlags::USER.0
                    } else {
                        ours == flags(words[9])
                    }
            }
            "F" => event()? == Event::Flushed,
            "U" => event()? == Event::UpdateEvery(number(words[3])),
            "S" => {
                let collection = self.world.chart.lock_collection();
                collection.last_collected == number(words[1])
                    && collection.last_updated == number(words[2])
                    && collection.counter_done == number(words[3])
                    && collection.current_entry == number(words[4])
                    && self.world.chart.last_updated()
                        == (collection.last_updated / 1_000_000) as i64
            }
            _ => {
                let collection = self.world.chart.lock_collection();
                let state = &collection.dimensions()[number::<usize>(words[1])];
                // C has 0 before the first point, and here it is a gap
                let shown = if state.last_stored.is_nan() && bits(words[2]) == 0.0 {
                    0.0
                } else {
                    state.last_stored
                };
                same(shown, bits(words[2])) && state.counter == number(words[3])
            }
        })
    }
}

#[test]
fn stores_what_c_stores() {
    let file = std::env::var("ND_COLLECT_CASES").ok();
    let text = match &file {
        Some(name) => std::fs::read_to_string(name).unwrap(),
        None => include_str!("cases.txt").to_owned(),
    };
    let only_first = std::env::var_os("ND_COLLECT_TIER0").is_some();
    let mut run: Option<Run> = None;
    let mut events = VecDeque::new();
    let (mut cases, mut stored) = (0, 0);
    let (mut case, mut input) = ("", "");
    let mut failed = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.starts_with('#') {
            continue;
        }
        let words: Vec<_> = line.split(' ').collect();
        let is_result = matches!(words[0], "=" | "F" | "U" | "S" | "D");
        if failed.last() == Some(&case) && words[0] != "case" {
            continue;
        }
        if is_result {
            if only_first && matches!(words[0], "=" | "F" | "U") && words[2] != "0" {
                continue;
            }
            stored += usize::from(words[0] == "=");
            let next = events.front().copied();
            let run = run.as_ref().unwrap();
            if run.check(&words, &mut events) != Some(true) {
                eprintln!(
                    "line {}: {case}\n  {input}\n  C {line}\n  {next:?}",
                    index + 1
                );
                failed.push(case);
            }
            continue;
        }
        if !events.is_empty() {
            eprintln!("line {}: {case}\n  {input}\n  more {events:?}", index + 1);
            failed.push(case);
            events.clear();
        }
        if words[0] == "case" {
            events.clear();
            case = line;
            cases += 1;
            run = Some(Run {
                world: new_world(&words),
                replication: None,
            });
            continue;
        }
        input = line;
        let Some(run) = &mut run else { continue };
        run.input(&words);
        events.extend(std::mem::take(&mut *run.world.log.lock()));
        if only_first {
            events.retain(|(_, tier, _)| *tier == 0);
        }
    }
    println!("{cases} cases, {stored} samples, {} failed", failed.len());
    assert!(failed.is_empty() && events.is_empty() && stored > 0);
}
