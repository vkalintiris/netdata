// SPDX-License-Identifier: GPL-3.0-or-later
//! Which metrics are scored, and how, where the answers of C do not show it.

use std::{sync::atomic::AtomicBool, time::Instant};

use nd_query::{Control, QueryError, Role, TimeGrouping};
use nd_weights::{Error, Method, Request, run};

use crate::{fixture::fixture, request};

#[test]
fn a_stopped_run_says_why() {
    let metrics = fixture();
    let cancelled = AtomicBool::new(true);
    let control = Control {
        cancelled: Some(&cancelled),
        ..Control::default()
    };
    let error = run(&request(Method::Ks2), &metrics, &control, None).unwrap_err();
    assert_eq!(error, Error::Query(QueryError::Cancelled));
    assert_eq!(error.to_string(), "interrupted");

    let control = Control {
        deadline: Some(Instant::now()),
        ..Control::default()
    };
    let error = run(&request(Method::Value), &metrics, &control, None).unwrap_err();
    assert_eq!(error.to_string(), "timed out");
}

#[test]
fn a_wrong_condition_is_refused() {
    let mut request = request(Method::Value);
    request.grouping = TimeGrouping::from_name("countif").unwrap();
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

/// The MCP tools take the strongest of the scores as measured.
#[test]
fn the_strongest_are_found_by_their_measured_scores() {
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

/// The selection's roles hold for every caller.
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
