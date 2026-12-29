// SPDX-License-Identifier: GPL-3.0-or-later
//! Times and peak memory for many metrics, over an in-memory engine. Run it in release, one size at a time, with
//! `WEIGHTS_METRICS=100000 cargo test --release -p nd-weights --test measure -- --ignored --nocapture`.

mod common;

use std::sync::Arc;

use common::{BASE, fixture};
use nd_query::{Control, Instance, MetricInput};
use nd_weights::{Method, Request, run};

/// `count` metrics in charts of their own, sharing the samples of the fixture.
fn many(count: usize) -> Vec<MetricInput> {
    let one = fixture();
    (0..count)
        .map(|i| {
            let mut metric = one[i % one.len()].clone();
            let chart = &metric.instance;
            metric.instance = Arc::new(Instance {
                id: format!("{}_{}", chart.id, i / one.len()),
                name: chart.name.clone(),
                units: chart.units.clone(),
                update_every: chart.update_every,
                labels: Vec::new(),
                alerts: Vec::new(),
                node: chart.node.clone(),
                context: chart.context.clone(),
            });
            metric
        })
        .collect()
}

/// The most memory the process had, in MiB.
fn peak() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmHWM:"))
                .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        })
        .map_or(0, |kb| kb / 1024)
}

#[test]
#[ignore = "a measurement, not a test"]
fn measure() {
    let count = std::env::var("WEIGHTS_METRICS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let metrics = many(count);
    println!("{count} metrics, {} MiB before", peak());
    // a highlight of 5 minutes of 1 second data against a baseline of 20
    for method in [
        Method::Value,
        Method::AnomalyRate,
        Method::Volume,
        Method::Ks2,
    ] {
        for threads in [1, 4, 16] {
            let mut request = Request::new(method, BASE + 2400, BASE + 2700, 1_798_571_000);
            request.limit = 100;
            let control = Control {
                threads,
                ..Control::default()
            };
            let weights = run(&request, &metrics, &control, None).unwrap();
            println!(
                "{:>12} threads {threads:>2}: {:>8.1} ms, {} results, {} points read, peak {} MiB",
                method.name(),
                weights.duration.as_secs_f64() * 1000.0,
                weights.results.len(),
                weights.statistics.db_points,
                peak(),
            );
        }
    }
}
