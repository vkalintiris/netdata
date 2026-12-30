// SPDX-License-Identifier: GPL-3.0-or-later
//! `testdata/answers.json` has answers of the C daemon at `5e09cda807` to queries of two charts over four seconds, with
//! the timings set to 0. The tests collect the same data, run the queries and compare the answers.

use serde_json::{Value, json};

use std::sync::Arc;

use nd_model::Chart;

use super::*;
use crate::endpoints::Data;
use crate::selection::{AlertValue, Health};
use crate::testing::{World, differences, local};
use crate::{Operation, Params, Reply};

const FIRST_ROW: i64 = 1_798_571_463;
const DB_FIRST: i64 = 1_798_571_248;
const DB_LAST: i64 = 1_798_571_497;

/// A chart of the fixture: the values of the rows of the answers, and the last one.
fn chart(id: &str, label: &str, dimensions: [(&str, &str, [Option<f64>; 4], f64); 2]) -> Value {
    let rows: Vec<Value> = (DB_FIRST + 1..=DB_LAST)
        .map(|t| {
            let value = |(_, _, values, last): &(&str, &str, [Option<f64>; 4], f64)| match t {
                DB_LAST => Some(*last),
                _ => usize::try_from(t - FIRST_ROW)
                    .ok()
                    .and_then(|row| values.get(row).copied())
                    .unwrap_or(Some(0.0)),
            };
            json!([value(&dimensions[0]), value(&dimensions[1])])
        })
        .collect();
    json!({
        "id": id, "name": id, "context": "test.ctx", "units": "units/s", "title": "A title", "family": "test",
        "priority": 1000, "update_every": 1, "type": "line", "labels": [["k", label]], "first": DB_FIRST + 1, "plugin": "fixture.plugin", "module": "[none]", "rows": rows,
        "dimensions": dimensions.map(|(id, name, ..)| json!({"id": id, "name": name})),
    })
}

fn world() -> World {
    let x = ("x", "X", [Some(3.9), Some(5.2), Some(6.5), Some(7.8)], 2.6);
    let y = ("y", "y", [Some(7.0), Some(8.0), None, Some(10.0)], 8.0);
    let second = ("x", "X", [Some(0.0), Some(2.5), Some(5.0), Some(0.0)], 2.5);
    let z = (
        "z",
        "z",
        [Some(-3.0), Some(0.0), Some(-1.0), Some(-2.0)],
        -1.0,
    );
    let guid = "4471bbcc-8981-4a77-837e-c48a5f2abaa4";
    World::new(&json!({
        "now": DB_LAST,
        "agent": {"hostname": "refhost", "guid": guid},
        "hosts": [{"hostname": "refhost", "guid": guid, "local": true,
                   "charts": [chart("test.a", "one", [x, y]), chart("test.b", "two", [second, z])]}],
    }))
}

fn ask(world: &World, url: &str) -> Reply {
    let auth = Default::default();
    let (caller, url) = world.caller(url, DB_LAST, &auth);
    let (_, query) = url.split_once('?').unwrap();
    let data = Data(world.data.clone());
    let request = DataRequest::parse(caller.version, &Params::new(query), 1).unwrap();
    data.run(&caller, &request).unwrap()
}

#[test]
fn the_writing_of_an_answer_ends_with_the_client() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    let world = world();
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
        assert_eq!(left, Err(crate::ApiError::Cancelled), "{format}");
    }
}

#[test]
fn queries_are_counted() {
    use crate::{QueryCounter, QuerySource};

    #[derive(Default)]
    struct Seen(std::sync::Mutex<Vec<(QuerySource, u64, u64, u64)>>);
    impl QueryCounter for Seen {
        fn queried(&self, source: QuerySource, metrics: u64, read: u64, made: u64) {
            self.0.lock().unwrap().push((source, metrics, read, made));
        }
    }

    let world = world();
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

/// Without layout and timings.
fn squeezed(text: &str) -> String {
    text.lines()
        .filter(|line| !line.contains("_ms\""))
        .flat_map(str::split_whitespace)
        .collect()
}

#[test]
fn answers_mean_what_those_of_c_mean() {
    let world = world();
    let answers: Vec<Value> = serde_json::from_str(include_str!("testdata/answers.json")).unwrap();
    let mut failed = Vec::new();
    for c in &answers {
        let request = c["request"].as_str().unwrap();
        let reply = ask(&world, request);
        let mut out = Vec::new();
        // C says that a script is JSON when it has the wrapper, and browsers refuse to run that
        let script = c["body"].as_str().is_some_and(|b| b.starts_with("h({"));
        if !script && reply.content_type.header_value() != c["type"].as_str().unwrap() {
            out.push(format!(
                "type: {} | {}",
                reply.content_type.header_value(),
                c["type"]
            ));
        }
        let text = String::from_utf8(reply.body).unwrap();
        match (&c["body"], serde_json::from_str::<Value>(&text)) {
            // the lines of tables matter, the layout of scripts does not
            (Value::String(c), Err(_)) => {
                let c = local(c, FIRST_ROW);
                let sig = |t: &str| match t.split_once("sig:'") {
                    Some((a, b)) => format!("{a}{}", b.split_once('\'').unwrap().1),
                    None => t.to_string(),
                };
                let same = if c.contains('{') {
                    squeezed(&sig(&text)) == squeezed(&sig(&c))
                } else {
                    text == c
                };
                if !same {
                    out.push(format!("{text}\n--- C\n{c}"));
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
                    ours["options"]
                        .as_array_mut()
                        .unwrap()
                        .retain(|o| o != "nonzero");
                }
                differences("", &ours, c, FIRST_ROW, &mut out);
            }
            (c, Err(e)) => out.push(format!("{e}: {text} | {c}")),
        }
        if !out.is_empty() {
            failed.push(format!("{request}\n  {}", out.join("\n  ")));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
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
    let mut world = world();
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
        let mut response = nd_http::Response::default();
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
    let world = world();
    let answer = |query: &str| {
        let url = format!("/api/v2/data?scope_contexts=test.ctx&points=4&{query}");
        let mut response = nd_http::Response::default();
        ask(&world, &url).write(&mut response);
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
