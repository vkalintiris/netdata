// SPDX-License-Identifier: GPL-3.0-or-later
//! How fast queries and the lookups of alerts are: `cargo bench -p nd-query`.

#[path = "../tests/it/fixture.rs"]
mod fixture;

use std::time::Instant;

use fixture::{BASE, many};
use nd_query::{
    Control, Dimension, Evaluator, GroupBy, Lookup, Options, Pass, Priority, Request, TimeGrouping,
    execute,
};

const NOW: i64 = 1_800_000_000;

fn main() {
    lookups();
    points();
}

/// Lookups per second, as alerts make them: 600 seconds of three dimensions.
fn lookups() {
    let metrics = many(3);
    let dimensions: Vec<Dimension> = metrics
        .iter()
        .filter_map(|m| {
            Some(Dimension {
                metric: &m.tiers.first()?.as_ref()?.metric,
                stored_as_rate: m.stored_as_rate,
                role: m.role,
            })
        })
        .collect();
    let lookup = Lookup {
        after: -600,
        before: BASE + 1200,
        now: NOW,
        grouping: TimeGrouping::Average,
        grouping_options: "",
        options: Options::UNALIGNED,
        priority: Priority::Synchronous,
    };
    let mut evaluator = Evaluator::default();
    let repeat = 100_000;
    let started = Instant::now();
    for _ in 0..repeat {
        evaluator.lookup(&lookup, 1, &dimensions).unwrap();
    }
    println!(
        "lookup: {:.1} thousand per second on one thread",
        f64::from(repeat) / started.elapsed().as_secs_f64() / 1e3
    );
}

/// Points per second over one and over 10,000 metrics.
fn points() {
    let cases = [
        ("1 metric, 1200 points, natural", 1, 0, Some(0), 2000),
        ("1 metric, 1200 points to 60 rows", 1, 60, Some(0), 2000),
        ("10000 metrics, tier 0, 60 rows", 10_000, 60, Some(0), 3),
        ("10000 metrics, tier by plan, 60 rows", 10_000, 60, None, 20),
    ];
    for (name, count, points, tier, repeat) in cases {
        let metrics = many(count);
        for threads in [1, Control::default().threads] {
            let control = Control {
                threads,
                ..Control::default()
            };
            let by_dimension = Pass {
                by: GroupBy::DIMENSION,
                ..Pass::default()
            };
            for (shape, group_by) in [("v1", None), ("v2", Some([by_dimension, Pass::default()]))] {
                let mut request = Request::new(BASE, BASE + 1200, points, NOW);
                request.tier = tier;
                if group_by.is_some() {
                    request.options = Options::VIRTUAL_POINTS;
                }
                request.group_by = group_by;
                let started = Instant::now();
                let mut read = 0;
                for _ in 0..repeat {
                    read += execute(&request, &metrics, &control).unwrap().points_read;
                }
                let seconds = started.elapsed().as_secs_f64();
                println!(
                    "{name} {shape}, {threads} threads: {:.1} M points/s, {:.3} ms per query",
                    read as f64 / seconds / 1e6,
                    seconds * 1000.0 / f64::from(repeat)
                );
            }
        }
    }
}
