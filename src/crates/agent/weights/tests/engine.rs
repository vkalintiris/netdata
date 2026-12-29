// SPDX-License-Identifier: GPL-3.0-or-later
//! What the answers of C do not cover: relative times, stopping, threads, limits and missing data.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use common::{BASE, fixture};
use nd_query::{Control, MetricInput, Options, QueryError, Role};
use nd_weights::{Error, Method, Request, Weights, Windows, run};

const NOW: i64 = 1_798_571_000;

fn request(method: Method) -> Request {
    Request::new(method, BASE + 2400, BASE + 2700, NOW)
}

fn many(copies: usize) -> Vec<MetricInput> {
    let one = fixture();
    std::iter::repeat_n(&one, copies)
        .flatten()
        .cloned()
        .collect()
}

fn scores(weights: &Weights) -> Vec<(usize, f64)> {
    weights
        .results
        .iter()
        .map(|w| (w.metric, w.value))
        .collect()
}

// The windows C answered for these parameters, as distances from its clock.
#[test]
fn relative_windows() {
    let cases = [
        ((-60, -30, -500, 0, 100), (-90, -31, 100, -562, -90, 800)),
        ((0, 0, 0, 0, 0), (-600, -1, 500, -1199, -600, 500)),
        (
            (-600, -100, -200, -50, 0),
            (-700, -101, 500, -1349, -750, 500),
        ),
        ((100, -10, 0, 0, 0), (-110, -11, 500, -902, -110, 4000)),
    ];
    for ((after, before, baseline_after, baseline_before, points), c) in cases {
        let mut request = Request::new(Method::Ks2, after, before, NOW);
        request.baseline_after = baseline_after;
        request.baseline_before = baseline_before;
        request.points = points;
        let w = Windows::new(&request).unwrap();
        let b = w.baseline.unwrap();
        let ours = (
            w.highlight.after - NOW,
            w.highlight.before - NOW,
            w.points,
            b.span.after - NOW,
            b.span.before - NOW,
            w.points << b.shifts,
        );
        assert_eq!(ours, c);
        assert!(w.relative);
    }
}

#[test]
fn methods_without_a_baseline_keep_the_points_asked() {
    let w = Windows::new(&request(Method::Value)).unwrap();
    assert_eq!((w.points, w.baseline, w.relative), (0, None, false));
}

#[test]
fn a_context_needs_data_in_every_window() {
    let w = Windows::new(&request(Method::Volume)).unwrap();
    // highlight 2400..2700, baseline 1200..2400
    assert!(w.covered_by(BASE, BASE + 3000, false));
    assert!(!w.covered_by(BASE + 2500, BASE + 3000, false));
    assert!(!w.covered_by(BASE, BASE + 2000, false));
    assert!(w.covered_by(BASE, BASE + 2000, true));
}

#[test]
fn threads_do_not_change_the_answer() {
    let metrics = many(30);
    for method in [Method::Ks2, Method::Volume, Method::AnomalyRate] {
        let mut control = Control {
            threads: 1,
            ..Control::default()
        };
        let one = run(&request(method), &metrics, &control, None).unwrap();
        control.threads = 8;
        let progress = AtomicUsize::new(0);
        let eight = run(&request(method), &metrics, &control, Some(&progress)).unwrap();
        assert_eq!(scores(&one), scores(&eight), "{method:?}");
        assert_eq!(one.statistics, eight.statistics);
        assert!(!one.results.is_empty());
        assert_eq!(one.examined, metrics.len());
        assert_eq!(progress.load(Ordering::Relaxed), metrics.len());
    }
}

#[test]
fn stopping() {
    let metrics = many(4);
    let cancelled = AtomicBool::new(true);
    let control = Control {
        cancelled: Some(&cancelled),
        ..Control::default()
    };
    let error = run(&request(Method::Ks2), &metrics, &control, None).unwrap_err();
    assert_eq!(error, Error::Query(QueryError::Cancelled));
    assert_eq!(error.to_string(), "interrupted");

    let control = Control {
        deadline: Some(std::time::Instant::now()),
        ..Control::default()
    };
    let error = run(&request(Method::Value), &metrics, &control, None).unwrap_err();
    assert_eq!(error.to_string(), "timed out");
}

#[test]
fn a_wrong_condition_is_refused() {
    let mut request = request(Method::Value);
    request.grouping = nd_query::TimeGrouping::from_name("countif").unwrap();
    request.grouping_options = "nonsense".to_string();
    let error = run(&request, &fixture(), &Control::default(), None).unwrap_err();
    assert_eq!(error, Error::Query(QueryError::InvalidCondition));
}

#[test]
fn metrics_without_data_are_looked_at_and_not_scored() {
    let mut metrics = fixture();
    for metric in &mut metrics {
        metric.tiers.clear();
    }
    for method in [
        Method::Ks2,
        Method::Volume,
        Method::Value,
        Method::AnomalyRate,
    ] {
        let weights = run(&request(method), &metrics, &Control::default(), None).unwrap();
        assert!(weights.results.is_empty());
        assert_eq!(weights.examined, metrics.len());
    }
    let none = run(&request(Method::Ks2), &[], &Control::default(), None).unwrap();
    assert_eq!((none.examined, none.results.len()), (0, 0));
}

// The MCP tools take the strongest of the scores as measured.
#[test]
fn strongest_of_measured_scores() {
    let metrics = fixture();
    let mut request = request(Method::AnomalyRate);
    request.measured_scores = true;
    let weights = run(&request, &metrics, &Control::default(), None).unwrap();
    assert!(!weights.spread);
    let top = weights.strongest(&metrics, 2);
    let ids: Vec<&str> = top.iter().map(|w| &*metrics[w.metric].id).collect();
    assert_eq!(ids, ["a", "x"]);
    assert!(top[0].value > top[1].value);
    assert!(weights.strongest(&metrics, 0).is_empty());
    assert_eq!(
        weights.strongest(&metrics, 1000).len(),
        weights.results.len()
    );
}

// The selection's roles hold for every caller.
#[test]
fn excluded_metrics_are_ignored_and_hidden_ones_are_not_scored() {
    let mut metrics = fixture();
    metrics[0].role = Role::Excluded;
    metrics[1].role = Role::Hidden;
    for method in [Method::Value, Method::Ks2, Method::Volume] {
        let weights = run(&request(method), &metrics, &Control::default(), None).unwrap();
        assert!(!weights.results.is_empty());
        assert!(weights.results.iter().all(|w| w.metric > 1), "{method:?}");
        // a hidden one counts as looked at, except where one query leaves it out
        assert_eq!(weights.examined, metrics.len() - 1);
    }
    let mut together = request(Method::Value);
    together.as_one_query = true;
    let weights = run(&together, &metrics, &Control::default(), None).unwrap();
    assert_eq!(weights.examined, metrics.len() - 2);
}

#[test]
fn a_percentage_of_one_query_is_of_all_of_it_whatever_the_threads() {
    let metrics = many(30);
    let mut request = request(Method::Value);
    request.as_one_query = true;
    request.options |= Options::PERCENTAGE | Options::ABSOLUTE;
    let mut control = Control::default();
    let one = run(&request, &metrics, &control, None).unwrap();
    control.threads = 8;
    let eight = run(&request, &metrics, &control, None).unwrap();
    assert_eq!(scores(&one), scores(&eight));
    let total: f64 = one.results.iter().map(|w| w.value).sum();
    assert!((total - 100.0).abs() < 1e-9, "{total}");

    // each metric alone is all of itself
    request.as_one_query = false;
    let alone = run(&request, &metrics, &control, None).unwrap();
    assert!(alone.results.iter().all(|w| w.value == 100.0));
}

#[test]
fn a_slow_metric_of_one_query_has_the_rows_of_the_fast_ones() {
    let mut metrics = fixture();
    // every sample, not the buckets of a higher tier
    metrics.iter_mut().for_each(|m| m.tiers.truncate(1));
    let slow = metrics
        .iter()
        .position(|m| m.instance.update_every == 5)
        .unwrap();
    let mut request = request(Method::Value);
    let samples = |request: &Request| {
        let weights = run(request, &metrics, &Control::default(), None).unwrap();
        let slow = weights.results.iter().find(|w| w.metric == slow).unwrap();
        slow.highlighted.count
    };
    // 2400..2700: alone its rows are 5 seconds, and the sample that ends where the window begins is left out
    assert_eq!(samples(&request), 60);
    request.as_one_query = true;
    assert_eq!(samples(&request), 61);
}
