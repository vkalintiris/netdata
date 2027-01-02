// SPDX-License-Identifier: GPL-3.0-or-later
//! Replays random operations against the answers of the C engine.
//!
//! `fixtures/c-ring.txt` was written by a C program that compiled `database/ram/rrddim_mem.c` unchanged, with the number
//! packing of `libnetdata/storage_number`, `storage_counter_fold` and `align_entries_to_pagesize` taken from the C
//! sources, and stubs for the rest. A line is an operation; a line that starts with `=` is what C answered to it.
//!
//! - `n mode entries update_every`: a new metric; answers the size of the ring.
//! - `s microseconds value flags`: stores a sample. `b count second seed flags`: stores `count` samples, see `bulk`.
//! - `f` flushes, `u update_every` changes the interval, `c update_every` starts another collector.
//! - `r`: first and last second. `q after before`: the points. `p after before with_samples`: the copy of the ring.

use std::sync::Arc;

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_memdb::{MemTier, MemoryMode};
use nd_storage::{Collector, Metric, Priority, Sample, Tier};
use uuid::Uuid;

struct Run {
    engine: MemTier,
    metric: Arc<dyn Metric>,
    collector: Box<dyn Collector>,
}

impl Run {
    fn new(mode: MemoryMode, entries: i64, update_every: u32) -> Self {
        let engine = MemTier::new(mode, 3600, 1);
        let entries = u32::try_from(entries).unwrap_or(0);
        let metric = engine.metric_or_create(&Uuid::nil(), update_every, entries);
        let collector = metric.collect(update_every, &engine.group(0));
        Self {
            engine,
            metric,
            collector,
        }
    }

    fn store(&mut self, end_time: u64, value: f64, flags: u32) {
        self.collector.store(Sample {
            end_time,
            sum: value,
            min: value,
            max: value,
            count: 1,
            anomaly_count: 0,
            flags: SnFlags(flags),
        });
    }

    fn bulk(&mut self, count: u64, start: u64, seed: u64, flags: u32) {
        let step = u64::from(self.metric.update_every());
        for i in 0..count {
            let k = seed + i;
            let mut value = ((k * 7919 % 100_003) as i64 - 50_000) as f64 * 0.25;
            if k.is_multiple_of(13) {
                value = f64::NAN;
            }
            let reset = if k.is_multiple_of(997) {
                SnFlags::RESET.0
            } else {
                0
            };
            self.store((start + i * step) * 1_000_000, value, flags | reset);
        }
    }

    fn query(&self, after: Seconds, before: Seconds) -> Vec<StoragePoint> {
        let mut cursor = self.metric.query(after, before, Priority::Normal);
        let mut points = Vec::new();
        // single points and batches, in turn
        let mut batch = [StoragePoint::UNSET; 7];
        while let Some(point) = cursor.next() {
            points.push(point);
            let count = cursor.next_batch(&mut batch);
            points.extend_from_slice(&batch[..count]);
        }
        points
    }
}

fn number<T: std::str::FromStr>(word: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    word.parse().unwrap()
}

fn hex(word: &str) -> u32 {
    u32::from_str_radix(word, 16).unwrap()
}

fn check_points(points: &[StoragePoint], expected: &[&str], step: Seconds, line: usize) {
    assert_eq!(points.len(), expected.len(), "line {line}: {points:?}");
    for (point, word) in points.iter().zip(expected) {
        assert_eq!(point.start_time, point.end_time - step, "line {line}");
        assert_eq!(point.count, 1, "line {line}");
        assert!(point.counter.is_nan(), "line {line}");
        if let Some((end, flags)) = word.split_once('-').filter(|_| !word.contains(':')) {
            assert_eq!(point.end_time, number(end), "line {line}");
            assert!(point.sum.is_nan() && point.min.is_nan() && point.max.is_nan());
            assert_eq!(point.anomaly_count, 0, "line {line}");
            assert_eq!(point.flags, SnFlags(hex(flags)), "line {line}: {word}");
        } else {
            let fields: Vec<&str> = word.split(':').collect();
            assert_eq!(point.end_time, number(fields[0]), "line {line}");
            let value: f64 = number(fields[1]);
            assert_eq!(point.sum, value, "line {line}: {word}");
            assert_eq!((point.min, point.max), (value, value), "line {line}");
            assert_eq!(point.flags, SnFlags(hex(fields[2])), "line {line}: {word}");
            assert_eq!(point.anomaly_count, number(fields[3]), "line {line}");
        }
    }
}

#[test]
fn random_operations_are_answered_as_c_answers_them() {
    let script = include_str!("../fixtures/c-ring.txt");
    let mut lines = script.lines().enumerate();
    let mut run: Option<Run> = None;
    let mut answers = 0;

    while let Some((at, line)) = lines.next() {
        let line_number = at + 1;
        let words: Vec<&str> = line.split_whitespace().collect();
        let mut answer = || {
            let (_, line) = lines.next().unwrap();
            answers += 1;
            line.split_whitespace().skip(1).collect::<Vec<_>>()
        };

        if words[0] == "n" {
            let mode = match words[1] {
                "0" => MemoryMode::None,
                "1" => MemoryMode::Ram,
                _ => MemoryMode::Alloc,
            };
            let entries = number(words[2]);
            let expected: u32 = number(answer()[0]);
            assert_eq!(mode.ring_entries(entries), expected, "line {line_number}");
            run = Some(Run::new(mode, entries, number(words[3])));
            continue;
        }

        let run = run.as_mut().unwrap();
        match words[0] {
            "s" => run.store(number(words[1]), number(words[2]), hex(words[3])),
            "b" => run.bulk(
                number(words[1]),
                number(words[2]),
                number(words[3]),
                hex(words[4]),
            ),
            "f" => run.collector.flush(),
            "u" => run.collector.set_update_every(number(words[1])),
            "c" => {
                let group = run.engine.group(0);
                let next = run.metric.collect(number(words[1]), &group);
                std::mem::replace(&mut run.collector, next).finish();
            }
            "r" => {
                let expected = answer();
                let (first, last): (Seconds, Seconds) = (number(expected[0]), number(expected[1]));
                // C says 0..0 for an empty ring
                let expected = (last != 0).then_some((first, last));
                let actual = run.metric.retention().map(|r| (r.first, r.last));
                assert_eq!(actual, expected, "line {line_number}");
            }
            "q" => {
                let points = run.query(number(words[1]), number(words[2]));
                let step = Seconds::from(run.metric.update_every());
                check_points(&points, &answer(), step, line_number);
            }
            "p" => {
                let expected = answer();
                let copy = run.engine.copy_ring(
                    &Uuid::nil(),
                    number(words[1]),
                    number(words[2]),
                    words[3] == "1",
                );
                let Some(copy) = copy else {
                    assert_eq!(expected, ["none"], "line {line_number}");
                    continue;
                };
                assert_ne!(expected, ["none"], "line {line_number}: {copy:?}");
                assert_eq!(copy.counter, expected[0] == "1", "line {line_number}");
                assert_eq!(copy.update_every, number(expected[1]), "line {line_number}");
                assert_eq!(copy.stored.first, number(expected[2]), "line {line_number}");
                assert_eq!(copy.stored.last, number(expected[3]), "line {line_number}");
                assert_eq!(copy.first, number(expected[4]), "line {line_number}");
                assert_eq!(copy.total, number(expected[5]), "line {line_number}");
                let samples: Vec<u32> = copy.samples.iter().map(|n| n.0).collect();
                let expected: Vec<u32> = expected[6..].iter().map(|w| hex(w)).collect();
                assert_eq!(samples, expected, "line {line_number}");
            }
            other => panic!("line {line_number}: unknown operation {other}"),
        }
    }
    assert!(answers > 500, "the fixture has only {answers} answers");
}
