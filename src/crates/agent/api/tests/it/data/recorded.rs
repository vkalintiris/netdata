// SPDX-License-Identifier: GPL-3.0-or-later
//! The endpoints of metric data against the answers of C to the same charts and samples: `fixtures/data/`.
//! `metrics.json` and `badges.json` hold the charts and the answers; for `answers.json`, answers of the C daemon at
//! `5e09cda807` to queries of two charts over four seconds (timings set to 0), `answers_world` makes the charts.

use std::fmt::Display;

use chrono::{DateTime, Datelike, Local, TimeZone};
use nd_api::Control;
use nd_model_test::{Cases, close, differences};
use serde_json::{Value, json};

use super::{World, ask};
use crate::known_differences;

/// The rows of `metrics.json` and `badges.json` begin this long before their `now`.
const HISTORY: i64 = 600;

const FIRST_ROW: i64 = 1_798_571_463;
pub const DB_FIRST: i64 = 1_798_571_248;
pub const DB_LAST: i64 = 1_798_571_497;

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

pub fn answers_world() -> World {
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

/// Without layout, timings and the `sig` of the data source format.
fn squeezed(text: &str) -> String {
    let lines = text.lines().filter(|line| !line.contains("_ms\""));
    let text: String = lines.flat_map(str::split_whitespace).collect();
    match text.split_once("sig:'") {
        Some((before, after)) => {
            let rest = after.split_once('\'').map_or("", |(_, rest)| rest);
            format!("{before}{rest}")
        }
        None => text,
    }
}

/// What changes from one daemon or moment to the next.
fn masked(path: &str) -> bool {
    let key = path.rsplit('/').next().unwrap_or_default();
    key == "ms"
        || key.ends_with("_ms")
        || matches!(key, "now" | "timings")
        || path.starts_with("/versions/")
        || path == "/db/last_entry"
}

/// C lists labels in the order they were set, the model by name.
fn sort_labels(value: &mut Value) {
    match value {
        Value::Object(members) => {
            for (key, value) in members {
                if let (true, Some(list)) = (key == "labels", value.as_array_mut()) {
                    list.sort_by_key(|l| l["id"].as_str().map(str::to_string));
                }
                sort_labels(value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sort_labels),
        _ => {}
    }
}

/// `nd-query` keeps `nonzero` in the echo of the options when it hides nothing.
fn drop_nonzero_echo(c: &Value, ours: &mut Value) {
    let asks = |v: &Value| {
        v["options"]
            .as_array()
            .is_some_and(|o| o.contains(&json!("nonzero")))
    };
    if !asks(c)
        && let Some(options) = ours.get_mut("options").and_then(Value::as_array_mut)
    {
        options.retain(|o| o != "nonzero");
    }
}

/// Where the JSON of an answer differs. Times that C wrote are of a machine in UTC; `first_row` is where they begin.
fn values_differ(request: &str, c: &Value, ours: &Value, first_row: i64) -> Vec<String> {
    let (mut c, mut ours) = (c.clone(), ours.clone());
    drop_nonzero_echo(&c, &mut ours);
    sort_labels(&mut c);
    sort_labels(&mut ours);
    differences(&c, &ours, |path, c, ours| {
        let same = match (c, ours) {
            (Value::Number(c), Value::Number(ours)) => {
                close(c.as_f64().unwrap(), ours.as_f64().unwrap(), 2e-6, 2e-6)
            }
            (Value::String(c), Value::String(ours)) => {
                c == ours
                    || *ours == local(c, first_row)
                    // C cuts it
                    || path.ends_with("/id") && c.len() > 250 && ours.starts_with(c.as_str())
            }
            _ => false,
        };
        // a masked member must still be in both
        same || masked(path) && c.is_null() == ours.is_null()
            || known_differences::data(request, path, c, ours)
    })
}

/// Where a text differs: a part of each around the first byte that does.
fn text_differs(c: &str, ours: &str) -> Option<String> {
    // the layout of scripts does not matter, that of tables does
    let (c, ours) = match c.contains('{') {
        true => (squeezed(c), squeezed(ours)),
        false => (c.to_string(), ours.to_string()),
    };
    let same = ours
        .bytes()
        .zip(c.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let part = |t: &str| {
        let from = same.saturating_sub(40);
        String::from_utf8_lossy(&t.as_bytes()[from..t.len().min(same + 80)]).into_owned()
    };
    (ours != c).then(|| format!("text: C {}, ours {}", part(&c), part(&ours)))
}

/// One recorded answer beside ours.
fn compare(world: &World, cases: &mut Cases, case: &Value, now: i64, first_row: i64) {
    let request = case["request"].as_str().unwrap();
    let reply = ask(world, request, now, Control::default());
    let mut found = Vec::new();
    if let Some(status) = case["status"].as_i64()
        && status != i64::from(reply.status)
    {
        found.push(format!("status: C {status}, ours {}", reply.status));
    }
    let kind = case["type"].as_str().unwrap();
    if reply.content_type != kind {
        found.push(format!("type: {}, C {kind}", reply.content_type));
    }
    match (&case["body"], serde_json::from_str::<Value>(&reply.body)) {
        (Value::String(c), ours) if ours.is_err() || case["status"].is_i64() => {
            found.extend(text_differs(&local(c, first_row), &reply.body));
        }
        (c, Ok(ours)) => found.extend(values_differ(request, c, &ours, first_row)),
        (c, Err(error)) => found.push(format!("{error}: C {c}, ours {}", reply.body)),
    }
    found.retain(|line| !known_differences::data_line(request, line, &case["body"]));
    cases.add(request, found);
}

/// A recording with its charts.
fn recording(fixture: &str) {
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
    let mut cases = Cases::default();
    for case in spec["answers"].as_array().unwrap() {
        let now = case["now"].as_i64().unwrap();
        compare(&world, &mut cases, case, now, recorded - HISTORY);
    }
    cases.end();
}

#[test]
fn answers_of_metric_data_mean_what_those_of_c_mean() {
    recording(include_str!("../../fixtures/data/metrics.json"));
}

/// Apart, as a badge shows a value only while the data is no older than one collection.
#[test]
fn badges_show_what_those_of_c_show() {
    recording(include_str!("../../fixtures/data/badges.json"));
}

#[test]
fn answers_mean_what_those_of_c_mean() {
    let world = answers_world();
    let answers: Vec<Value> =
        serde_json::from_str(include_str!("../../fixtures/data/answers.json")).unwrap();
    let mut cases = Cases::default();
    for case in &answers {
        compare(&world, &mut cases, case, DB_LAST, FIRST_ROW);
    }
    cases.end();
}

/// Text of C with the times of the ten minutes from `first_row` on as this machine writes them.
pub(crate) fn local(text: &str, first_row: i64) -> String {
    (first_row..first_row + 601).fold(text.to_string(), |text, t| {
        let utc = DateTime::from_timestamp(t, 0).unwrap();
        let here = utc.with_timezone(&Local);
        text.replace(&date(&utc), &date(&here))
            .replace(&js_date(&utc), &js_date(&here))
    })
}

fn date<T: TimeZone<Offset: Display>>(time: &DateTime<T>) -> String {
    time.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// JavaScript counts months from 0.
fn js_date<T: TimeZone<Offset: Display>>(time: &DateTime<T>) -> String {
    let month = time.month0();
    let format = format!("Date(%Y,{month},%-d,%-H,%-M,%-S)");
    time.format(&format).to_string()
}
