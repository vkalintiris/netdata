// SPDX-License-Identifier: GPL-3.0-or-later
//! What an answer says besides its values: whether it may be cached, which alerts it counts, what it says without
//! data, and that a metric which is replaced meanwhile is still in it.

use std::sync::Arc;

use nd_api::data::{AlertInfo, DataRequest};
use nd_api::endpoints::{Badge, BadgeRequest, Data, MetricWeights, WeightsRequest, WeightsShape};
use nd_api::selection::{AlertValue, Health};
use nd_api::{Control, Operation, Params, QueryCounter, QuerySource, Reply, Transactions};
use nd_base::Algorithm;
use nd_http::{Auth, Response};
use nd_model::{Chart, DimensionSpec};
use serde_json::{Value, json};

use super::recorded::{DB_FIRST, DB_LAST, answers_world};
use super::{World, ask};

/// What a data query of `answers_world` answers.
fn reply(world: &World, url: &str) -> Reply {
    let auth = Auth::default();
    let (caller, url) = world.caller(url, DB_LAST, &auth);
    let (_, query) = url.split_once('?').unwrap();
    let request = DataRequest::parse(caller.version, &Params::new(query), 1).unwrap();
    Data(world.data.clone()).run(&caller, &request).unwrap()
}

// C: `buffer_cacheable()` for a chart badge that is asked over fixed times and refreshes
#[test]
fn a_badge_over_fixed_times_may_be_cached() {
    let spec: Value =
        serde_json::from_str(include_str!("../../fixtures/data/badges.json")).unwrap();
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
fn answers_of_weights_are_not_cached() {
    let spec = json!({"now": 1_800_000_000, "agent": {"guid": "11111111-2222-3333-4444-555555555555",
        "hostname": "agent"}, "hosts": []});
    let world = World::new(&spec);
    let auth = Auth::default();
    let now = 1_800_000_000;
    let (caller, _) = world.caller("/api/v3/weights", now, &auth);
    let operation = MetricWeights {
        data: world.data.clone(),
        shape: WeightsShape::Multinode,
        transactions: Transactions::new(),
    };
    for query in [
        "method=value&after=1799999000&before=1799999600",
        "method=value",
    ] {
        let tiers = world.data.tier_count();
        let request =
            WeightsRequest::parse(WeightsShape::Multinode, &Params::new(query), tiers, now);
        let reply = operation.run(&caller, &request).unwrap();
        let mut response = Response::default();
        reply.write(&mut response);
        assert!(!response.cacheable, "{query}");
    }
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

/// One alert, raised, on every chart.
struct Alerted;

impl Health for Alerted {
    fn alerts(&self, _: &Arc<Chart>) -> Vec<AlertInfo> {
        vec![AlertInfo {
            name: "high".into(),
            status: "WARNING",
            value: 1.0,
            units: "%".into(),
        }]
    }
    fn alert(&self, _: &Arc<Chart>, _: &str) -> Option<AlertValue> {
        None
    }
    fn versions(&self) -> (u64, u64) {
        (0, 0)
    }
}

#[test]
fn alerts_are_counted_for_the_selected_instances_alone() {
    let mut world = answers_world();
    Arc::get_mut(&mut world.data).unwrap().health = Arc::new(Alerted);
    let base = "/api/v2/data?scope_contexts=test.ctx&after=-240&points=4";
    // of the two instances, and of the node and the context, in this order
    let counted = |filter: &str| {
        let auth = Default::default();
        let url = format!("{base}{filter}");
        let (caller, url) = world.caller(&url, DB_LAST, &auth);
        let (_, query) = url.split_once('?').unwrap();
        let request = DataRequest::parse(caller.version, &Params::new(query), 1).unwrap();
        let reply = Data(world.data.clone()).run(&caller, &request).unwrap();
        let mut response = Response::default();
        reply.write(&mut response);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        let summary = &body["summary"];
        let of = |list: &str, i: usize| summary[list][i]["al"]["wr"].as_u64().unwrap_or(0);
        assert_eq!(summary["alerts"][0]["wr"], 2, "{filter}");
        [
            of("instances", 0),
            of("instances", 1),
            of("nodes", 0),
            of("contexts", 0),
        ]
    };
    assert_eq!(counted(""), [1, 1, 2, 2]);
    assert_eq!(counted("&instances=test.a"), [1, 0, 1, 1]);
    assert_eq!(counted("&labels=k:two"), [0, 1, 1, 1]);
    // the instances are selected, whatever becomes of their dimensions
    assert_eq!(counted("&dimensions=none"), [1, 1, 2, 2]);
    assert_eq!(counted("&instances=test.a&dimensions=none"), [1, 0, 1, 1]);
}

#[test]
fn an_answer_without_data_has_the_units_asked_for_and_what_the_database_keeps() {
    let world = answers_world();
    let answer = |query: &str| {
        let url = format!("/api/v2/data?scope_contexts=test.ctx&points=4&{query}");
        let mut response = Response::default();
        reply(&world, &url).write(&mut response);
        serde_json::from_slice::<Value>(&response.body).unwrap()
    };
    let none = answer("after=-4&dimensions=none&time_group=cv");
    assert_eq!(none["view"]["units"], "%");
    let before = DB_FIRST - 1000;
    let past = answer(&format!("after={before}&before={}", before + 100));
    let tier = &past["db"]["per_tier"][0];
    assert_eq!(tier["first_entry"], DB_FIRST);
    assert_eq!(tier["last_entry"], DB_LAST);
    assert_eq!(tier["update_every"], 1);
    let future = answer(&format!(
        "after={}&before={}",
        DB_LAST + 1000,
        DB_LAST + 1100
    ));
    assert_eq!(future["db"]["per_tier"][0]["last_entry"], DB_LAST);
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
