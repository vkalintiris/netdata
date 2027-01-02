// SPDX-License-Identifier: GPL-3.0-or-later
//! A data query that takes long, is too large, or loses its client.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use nd_api::data::DataRequest;
use nd_api::endpoints::Data;
use nd_api::{
    ApiError, Control, Endpoint, Operation, Params, QueryCounter, QuerySource, Router, Site,
    Transactions,
};
use serde_json::{Value, json};

use super::recorded::{DB_LAST, answers_world};
use super::{World, ask};
use crate::support::{self, Nodes, anonymous};

/// One request of each kind, over everything in the first fixture.
const KINDS: [(&str, &str); 3] = [
    ("data", "/api/v3/data?scope_contexts=fx.*&after=-600"),
    ("weights", "/api/v3/weights?method=value&after=-600"),
    ("badge", "/host/child-a/api/v1/badge.svg?chart=fx.a"),
];

#[test]
fn a_time_limit_a_client_that_left_and_a_query_too_large_are_answers() {
    let spec: Value =
        serde_json::from_str(include_str!("../../fixtures/data/badges.json")).unwrap();
    let mut world = World::new(&spec);
    let now = spec["now"].as_i64().unwrap() + 1;
    let gone = || true;
    let expired = || Control {
        deadline: Some(Instant::now() - Duration::from_secs(1)),
        gone: None,
    };
    let left = || Control {
        deadline: None,
        gone: Some(&gone),
    };
    for (kind, url) in KINDS {
        assert_eq!(
            ask(&world, url, now, Control::default()).status,
            200,
            "{kind}"
        );
        let late = ask(&world, url, now, expired());
        assert_eq!(late.status, 504, "{kind}: {}", late.body);
        let abandoned = ask(&world, url, now, left());
        assert_eq!(abandoned.status, 499, "{kind}: {}", abandoned.body);
    }
    // weights say why as their other errors do
    let late = ask(&world, KINDS[1].1, now, expired());
    assert_eq!(late.body, r#"{"error":"timed out"}"#);

    Arc::get_mut(&mut world.data).unwrap().max_cells = 1;
    for (kind, url) in &KINDS[..1] {
        let large = ask(&world, url, now, Control::default());
        assert_eq!(large.status, 400, "{kind}: {}", large.body);
        assert!(large.body.contains("too large"), "{kind}: {}", large.body);
    }
}

#[test]
fn a_data_query_tells_its_progress() {
    let spec: Value =
        serde_json::from_str(include_str!("../../fixtures/data/badges.json")).unwrap();
    let mut world = World::new(&spec);
    let progress = Transactions::new();
    // the queries and the web server write to one list of requests
    Arc::get_mut(&mut world.data).unwrap().transactions = progress.clone();
    let router = Router::new().on(Endpoint::Data, Data(world.data.clone()));
    let site = Site {
        transactions: progress.clone(),
        ..support::site(Nodes(vec![Default::default()]), router)
    };

    // the web server takes the time of the day, which is not that of the recording
    let now = spec["now"].as_i64().unwrap();
    let url = format!(
        "/api/v3/data?scope_contexts=fx.*&after={}&before={now}",
        now - 600
    );
    let request = anonymous(&url);
    assert_eq!(support::send(&site, &request).code, 200);

    let told = progress.get(request.transaction).unwrap();
    assert!(told.all > 1, "{}", told.all);
    assert_eq!(told.done, told.all);
}

#[test]
fn the_writing_of_an_answer_ends_with_the_client() {
    let world = answers_world();
    let auth = Default::default();
    let data = Data(world.data.clone());
    // the client leaves when it is looked at for the `last` time
    let run = |url: &str, last: usize| {
        let looks = AtomicUsize::new(0);
        let gone = || looks.fetch_add(1, Relaxed) + 1 >= last;
        let (mut caller, url) = world.caller(url, DB_LAST, &auth);
        caller.control.gone = Some(&gone);
        let (_, query) = url.split_once('?').unwrap();
        let request = DataRequest::parse(caller.version, &Params::new(query), 1).unwrap();
        let answer = data.run(&caller, &request);
        (answer.map(|_| ()), looks.load(Relaxed))
    };
    for format in [
        "json",
        "json2",
        "datatable",
        "csv",
        "html",
        "ssv",
        "array",
        "csvjsonarray",
    ] {
        let url =
            |rows| format!("/api/v1/data?chart=test.a&after=-240&points={rows}&format={format}");
        let (few, many) = (run(&url(2), usize::MAX).1, run(&url(240), usize::MAX).1);
        assert!(many >= few + 2, "{format}: {few} looks, then {many}");
        let left = run(&url(240), few + 2).0;
        assert_eq!(left, Err(ApiError::Cancelled), "{format}");
    }
}

#[test]
fn queries_are_counted() {
    #[derive(Default)]
    struct Seen(std::sync::Mutex<Vec<(QuerySource, u64, u64, u64)>>);
    impl QueryCounter for Seen {
        fn queried(&self, source: QuerySource, metrics: u64, read: u64, made: u64) {
            self.0.lock().unwrap().push((source, metrics, read, made));
        }
    }

    let world = answers_world();
    let (auth, seen) = (Default::default(), Seen::default());
    let url = "/api/v1/data?chart=test.a&after=-240&points=240";
    let (mut caller, url) = world.caller(url, DB_LAST, &auth);
    caller.counter = Some(&seen);
    let (_, query) = url.split_once('?').unwrap();
    let request = DataRequest::parse(caller.version, &Params::new(query), 1).unwrap();
    Data(world.data.clone()).run(&caller, &request).unwrap();
    let seen = seen.0.into_inner().unwrap();
    let [(QuerySource::Data, 2, read, made)] = seen[..] else {
        panic!("{seen:?}");
    };
    // two dimensions, of which one has a gap
    assert!(read >= 479 && made >= 480, "{read} read, {made} made");
}

/// `cargo test --release -p nd-api --test it ten_thousand_metrics -- --ignored --nocapture`: the time from the
/// parameters to the bytes over 10,000 metrics, 600 samples each.
#[test]
#[ignore = "a measurement, not a check"]
fn ten_thousand_metrics() {
    let now = 1_800_000_000_i64;
    let dimensions: Vec<Value> = (0..10)
        .map(|d| json!({"id": format!("d{d}"), "name": format!("d{d}")}))
        .collect();
    let rows: Vec<Value> = (0..600)
        .map(|row| json!((0..10).map(|d| (row * (d + 3)) % 97).collect::<Vec<i64>>()))
        .collect();
    let charts: Vec<Value> = (0..1000)
        .map(|c| {
            json!({"id": format!("m.c{c}"), "name": format!("m.c{c}"), "context": format!("m.ctx{}", c % 10),
                   "units": "u", "title": "t", "family": "f", "priority": 1000, "update_every": 1,
                   "first": now - 599, "labels": [["k", format!("v{}", c % 7)]], "dimensions": dimensions,
                   "rows": rows})
        })
        .collect();
    let spec = json!({"now": now, "agent": {"hostname": "agent", "guid": "aaaaaaaa-0000-4000-8000-000000000001"},
                      "hosts": [{"local": true, "hostname": "agent",
                                 "guid": "aaaaaaaa-0000-4000-8000-000000000001", "charts": charts}]});
    let world = World::new(&spec);
    for url in [
        "/api/v3/data?scope_contexts=m.*&after=-600&points=60",
        "/api/v3/data?scope_contexts=m.*&after=-600&points=60&group_by=context",
        "/api/v1/data?context=m.ctx1&after=-600&points=60",
        "/api/v3/weights?method=value&after=-600",
        "/api/v3/weights?method=anomaly-rate&after=-600",
        "/api/v1/weights?method=ks2&after=-60&baseline_after=-300&points=60",
        "/api/v1/metric_correlations?method=volume&after=-60&baseline_after=-300",
    ] {
        let started = Instant::now();
        let answer = ask(&world, url, now, Control::default());
        println!(
            "{:>8.1} ms {:>9} bytes {} {url}",
            started.elapsed().as_secs_f64() * 1000.0,
            answer.body.len(),
            answer.status
        );
    }
}
