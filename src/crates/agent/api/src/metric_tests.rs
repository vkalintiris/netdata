// SPDX-License-Identifier: GPL-3.0-or-later
//! The endpoints of metric data against the answers of C to the same charts and samples: `testdata/metrics.json`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_base::Algorithm;
use nd_http::{Auth, Response};
use nd_model::{Chart, DimensionSpec};
use serde_json::{Value, json};

use crate::data::{AlertInfo, DataRequest};
use crate::endpoints::{Badge, BadgeRequest, Data, MetricWeights, WeightsRequest, WeightsShape};
use crate::selection::{AlertValue, Health};
use crate::testing::{World, differences, local};
use crate::{ApiError, Caller, Control, Operation, Params, Transactions};

/// The rows of the fixture begin this long before its `now`.
const HISTORY: i64 = 600;

struct Answer {
    status: u16,
    content_type: String,
    body: String,
}

fn refused(error: ApiError) -> Answer {
    let mut response = Response::default();
    error.write(&mut response);
    Answer {
        status: response.code,
        content_type: response.content_type.header_value().to_string(),
        body: String::from_utf8_lossy(&response.body).into_owned(),
    }
}

/// What a request answers, without the router.
fn operate<O: Operation>(
    operation: &O,
    caller: &Caller<'_>,
    request: Result<O::Request, ApiError>,
) -> Answer {
    match request.and_then(|request| operation.run(caller, &request)) {
        Ok(reply) => {
            let mut response = Response::default();
            reply.write(&mut response);
            Answer {
                status: response.code,
                content_type: response.content_type.header_value().to_string(),
                body: String::from_utf8_lossy(&response.body).into_owned(),
            }
        }
        Err(error) => refused(error),
    }
}

fn ask(world: &World, url: &str, now: i64, control: Control<'_>) -> Answer {
    let auth = Auth::default();
    let (mut caller, rest) = world.caller(url, now, &auth);
    caller.control = control;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    // the router decodes the query before it is parsed
    let query = query.replace("%20", " ");
    let params = Params::new(&query);
    let tiers = world.data.tier_count();
    let weights = |shape| {
        let operation = MetricWeights {
            data: world.data.clone(),
            shape,
            transactions: Transactions::new(),
        };
        let request = WeightsRequest::parse(shape, &params, tiers, now);
        operate(&operation, &caller, Ok(request))
    };
    if path.ends_with("/data") {
        let request = DataRequest::parse(caller.version, &params, tiers);
        operate(&Data(world.data.clone()), &caller, request)
    } else if path.ends_with("/badge.svg") {
        let request = BadgeRequest::parse(&params);
        operate(&Badge(world.data.clone()), &caller, request)
    } else if path.ends_with("/metric_correlations") {
        weights(WeightsShape::Correlations)
    } else if path.ends_with("/v1/weights") {
        weights(WeightsShape::Contexts)
    } else {
        weights(WeightsShape::Multinode)
    }
}

/// Without layout and the `sig` of the data source format.
fn squeezed(text: &str) -> String {
    let text: String = text.split_whitespace().collect();
    match text.split_once("sig:'") {
        Some((before, after)) => {
            let rest = after.split_once('\'').map_or("", |(_, rest)| rest);
            format!("{before}{rest}")
        }
        None => text,
    }
}

/// The differences from C that are meant, by a part of the request and a part of the line that names the difference.
const KNOWN: &[(&str, &str, &str)] = &[
    // the model keeps labels by name, C in the order they came
    ("options=all-dimensions,jsonwrap", "/full_chart_labels/", ""),
    ("minimal", "text: ", "_collect_"),
    // C calls a script JSON when it has the wrapper, and browsers refuse to run that
    ("format=jsonp", "type: application/javascript", ""),
    // C loses the wildcard of a label value when patterns name two labels, and finds nothing
    ("labels=dev:sd*,k:one", "/", ""),
    // one dimension without data makes every share of C zero
    ("scope_contexts=fx.*", "/db/dimensions/sts/con/", ""),
    // C writes null for the share of the rest
    ("cardinality-limit-all", "/summary/dimensions/2/con", ""),
    // C does not count the points of a tier when one query serves a whole context
    ("/weights?", "/db/db_points_per_tier/", "| 0"),
    // and that one query reads a slower chart at the rate of the fastest, which moves its figures
    ("/api/v2/weights?contexts=", "/db/db_points_read", ""),
    ("/api/v3/weights?contexts=", "/db/db_points_read", ""),
    ("/api/v2/weights?contexts=", "/db/query_result_points", ""),
    ("/api/v3/weights?contexts=", "/db/query_result_points", ""),
    ("/api/v3/weights?scope_contexts=", "/db/db_points_read", ""),
    ("/weights?", "/result/", "~"),
    // A metric that C asks alone is all of its percentage. C computes `v * 100 / v`, which is not always 100, and
    // ranks by the rounding; here all of them are equal.
    (
        "/v1/weights?after=1798572572&before=1798572652&points=80&method=anomaly-rate&options=percentage",
        "/contexts/fx.ctx/",
        "",
    ),
    (
        "/v1/weights?after=1798572572&before=1798572652&points=80&options=percentage",
        "/contexts/fx.ctx/",
        "",
    ),
    (
        "/v3/weights?after=1798572572&before=1798572652&points=80&method=anomaly-rate&options=percentage",
        "/result/",
        "/5:",
    ),
];

/// Whether two numbers of a line `path: ours | c` are within 5 % of each other.
fn near(difference: &str) -> bool {
    let number = |t: &str| t.trim().parse::<f64>().ok();
    let values = difference
        .split_once(": ")
        .and_then(|(_, v)| v.split_once(" | "))
        .and_then(|(a, b)| Some((number(a)?, number(b)?)));
    values.is_some_and(|(a, b)| (a - b).abs() <= 0.05 * a.abs().max(b.abs()))
}

fn known(request: &str, difference: &str) -> bool {
    KNOWN.iter().any(|(asked, starts, has)| {
        request.contains(asked)
            && difference.starts_with(starts)
            && match *has {
                "~" => near(difference),
                has => difference.contains(has),
            }
    })
}

/// The requests of a fixture whose answers differ.
fn compare(fixture: &str) -> Vec<String> {
    let mut spec: Value = serde_json::from_str(fixture).unwrap();
    // the agent of C made its own id
    let agent = spec["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|a| a["body"]["agents"][0]["mg"].as_str())
        .map(str::to_string);
    if let Some(agent) = agent {
        spec["agent"]["guid"] = agent.into();
    }
    let world = World::new(&spec);
    let recorded = spec["now"].as_i64().unwrap();
    let mut failed = Vec::new();
    for c in spec["answers"].as_array().unwrap() {
        let request = c["request"].as_str().unwrap();
        let now = c["now"].as_i64().unwrap();
        let reply = ask(&world, request, now, Control::default());
        let mut out = Vec::new();
        if i64::from(reply.status) != c["status"].as_i64().unwrap() {
            out.push(format!("status: {} | {}", reply.status, c["status"]));
        }
        let kind = c["type"].as_str().unwrap();
        if reply.content_type != kind {
            out.push(format!("type: {} | {kind}", reply.content_type));
        }
        match (&c["body"], serde_json::from_str::<Value>(&reply.body)) {
            (Value::String(c), _) => {
                // the layout of scripts does not matter, and their signature is the time of the answer
                let c = local(c, recorded - HISTORY);
                let (ours, c) = (squeezed(&reply.body), squeezed(&c));
                if ours != c {
                    let same = ours
                        .bytes()
                        .zip(c.bytes())
                        .take_while(|(a, b)| a == b)
                        .count();
                    let part = |t: &str| {
                        let from = same.saturating_sub(40);
                        String::from_utf8_lossy(&t.as_bytes()[from..t.len().min(same + 80)])
                            .into_owned()
                    };
                    out.push(format!("text: {} | {}", part(&ours), part(&c)));
                }
            }
            (c, Ok(mut ours)) => {
                // `nd-query` keeps `nonzero` in the echo when it hides nothing
                let asks = |v: &Value| {
                    v["options"]
                        .as_array()
                        .is_some_and(|o| o.contains(&json!("nonzero")))
                };
                if asks(&ours) && !asks(c) {
                    if let Some(options) = ours["options"].as_array_mut() {
                        options.retain(|o| o != "nonzero");
                    }
                }
                differences("", &ours, c, recorded - HISTORY, &mut out);
            }
            (c, Err(e)) => out.push(format!("{e}: {} | {c}", reply.body)),
        }
        out.retain(|difference| !known(request, difference));
        if !out.is_empty() {
            out.truncate(6);
            failed.push(format!("{request}\n  {}", out.join("\n  ")));
        }
    }
    failed
}

#[test]
fn answers_of_metric_data_mean_what_those_of_c_mean() {
    let failed = compare(include_str!("testdata/metrics.json"));
    assert!(
        failed.is_empty(),
        "{} differ\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Apart, as a badge shows a value only while the data is no older than one collection.
#[test]
fn badges_show_what_those_of_c_show() {
    let failed = compare(include_str!("testdata/badges.json"));
    assert!(
        failed.is_empty(),
        "{} differ\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// One request of each kind, over everything in the first fixture.
const KINDS: [(&str, &str); 3] = [
    ("data", "/api/v3/data?scope_contexts=fx.*&after=-600"),
    ("weights", "/api/v3/weights?method=value&after=-600"),
    ("badge", "/host/child-a/api/v1/badge.svg?chart=fx.a"),
];

// C: `buffer_cacheable()` for a chart badge that is asked over fixed times and refreshes
#[test]
fn a_badge_over_fixed_times_may_be_cached() {
    let spec: Value = serde_json::from_str(include_str!("testdata/badges.json")).unwrap();
    let world = World::new(&spec);
    let now = spec["now"].as_i64().unwrap();
    let cacheable = |window: &str| {
        let auth = Auth::default();
        let url = format!("/host/child-a/api/v1/badge.svg?chart=fx.a&{window}");
        let (caller, rest) = world.caller(&url, now, &auth);
        let query = rest.split_once('?').unwrap().1;
        let request = BadgeRequest::parse(&Params::new(query));
        let reply = Badge(world.data.clone()).run(&caller, &request.unwrap());
        let mut response = Response::default();
        reply.unwrap().write(&mut response);
        response.cacheable
    };
    let fixed = format!("after={}&before={}", now - 120, now - 60);
    assert!(cacheable(&format!("{fixed}&refresh=10")));
    assert!(!cacheable(&fixed));
    assert!(!cacheable("after=-60&refresh=10"));
}

#[test]
fn a_time_limit_a_client_that_left_and_a_query_too_large_are_answers() {
    let spec: Value = serde_json::from_str(include_str!("testdata/badges.json")).unwrap();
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
    let spec: Value = serde_json::from_str(include_str!("testdata/badges.json")).unwrap();
    let world = World::new(&spec);
    let now = spec["now"].as_i64().unwrap() + 1;
    let mut request = nd_http::Request::default();
    request.transaction = uuid::Uuid::from_u128(7);
    let _running = world.data.transactions.start(&request);

    let auth = Auth::default();
    let (mut caller, _) = world.caller("/api/v3/data", now, &auth);
    caller.transaction = request.transaction;
    let params = Params::new("scope_contexts=fx.*&after=-600");
    let tiers = world.data.tier_count();
    let query = DataRequest::parse(caller.version, &params, tiers);
    assert_eq!(
        operate(&Data(world.data.clone()), &caller, query).status,
        200
    );

    let told = world.data.transactions.get(request.transaction).unwrap();
    assert!(told.all > 1, "{}", told.all);
    assert_eq!(told.done, told.all);
}

/// Health that renames a dimension of the chart it is asked about: between the selection and the use of it, where a
/// child that reconnects replaces a metric.
struct Renaming(i64);

impl Health for Renaming {
    fn alerts(&self, chart: &Arc<Chart>) -> Vec<AlertInfo> {
        let spec = DimensionSpec {
            id: "b",
            name: "renamed",
            algorithm: Algorithm::Absolute,
            ..DimensionSpec::default()
        };
        chart.define_dimension(&spec, self.0).unwrap();
        Vec::new()
    }
    fn alert(&self, _: &Arc<Chart>, _: &str) -> Option<AlertValue> {
        None
    }
    fn versions(&self) -> (u64, u64) {
        (0, 0)
    }
}

#[test]
fn a_metric_that_is_replaced_during_a_query_is_not_missing_from_it() {
    let now = 1_800_000_000_i64;
    let dimensions: Vec<Value> = ["a", "b", "c"]
        .iter()
        .map(|d| json!({"id": d, "name": d}))
        .collect();
    let rows: Vec<Value> = (0..60).map(|_| json!([1, 2, 3])).collect();
    let chart = json!({"id": "fx.a", "name": "fx.a", "context": "fx.a", "title": "t", "units": "u", "family": "f",
        "update_every": 1, "first": now - 59, "dimensions": dimensions, "rows": rows});
    let spec = json!({"now": now, "agent": {"guid": "00000000-0000-0000-0000-000000000001", "hostname": "h"},
        "hosts": [{"local": true, "guid": "00000000-0000-0000-0000-000000000001", "hostname": "h", "charts": [chart]}]});
    let mut world = World::new(&spec);
    Arc::get_mut(&mut world.data).unwrap().health = Arc::new(Renaming(now));

    let answer = ask(
        &world,
        "/api/v1/data?chart=fx.a&after=-30&points=1",
        now + 1,
        Control::default(),
    );
    let body: Value = serde_json::from_str(&answer.body).unwrap();
    assert_eq!(body["labels"], json!(["time", "a", "b", "c"]), "{body}");
}

/// Run with `--ignored --nocapture`: the time from the parameters to the bytes over 10,000 metrics, 600 samples each.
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
