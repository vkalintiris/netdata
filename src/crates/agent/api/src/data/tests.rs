// SPDX-License-Identifier: GPL-3.0-or-later
//! `testdata/answers.json` has answers of the C daemon at `5e09cda807` to queries of two charts over four seconds, with
//! the timings set to 0. The tests collect the same data, run the queries and compare the answers.

use serde_json::{Value, json};

use super::*;
use crate::endpoints::Data;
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
