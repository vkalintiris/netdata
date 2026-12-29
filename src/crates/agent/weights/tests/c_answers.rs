// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of the C daemon over the samples of `common::fixture`. Each entry of `fixtures/c_answers.json` is a
//! request to `/api/v2/weights`, or to the v1 `weights` or `metric_correlations` of one host, with the parts of the
//! answer that the engine decides, numbers to 9 digits.
//!
//! The entries are turned into the same shapes here, which is also an example of what a writer does with the result.

mod common;

use common::fixture;
use nd_query::{Aggregation, Control, GroupBy, MetricInput, Options, Stats, TimeGrouping};
use nd_weights::{Aggregate, Method, Request, Weight, Weights, Windows, run};
use serde_json::{Map, Value, json};

/// The clock of the C daemon when it was asked.
const NOW: i64 = 1_798_571_000;

fn options(names: &str) -> Options {
    names.split('|').fold(Options::empty(), |all, name| {
        all | match name {
            "minify" => Options::empty(),
            "unaligned" => Options::UNALIGNED,
            "null2zero" => Options::NULL2ZERO,
            "nonzero" => Options::NONZERO,
            "raw" => Options::RAW,
            "absolute" => Options::ABSOLUTE,
            "anomaly-bit" => Options::ANOMALY_BIT,
            other => panic!("option {other}"),
        }
    })
}

fn request(case: &Value) -> Request {
    let params = &case["params"];
    let int = |key: &str| params[key].as_i64().unwrap_or(0);
    let text = |key: &str| params[key].as_str().unwrap_or("");
    let method = match (case["api"] == 1, text("path"), text("method")) {
        (_, _, "") if case["api"] == 2 => Method::Value,
        (_, _, name) => Method::parse(name),
    };
    let mut request = Request::new(method, int("after"), int("before"), NOW);
    request.baseline_after = int("baseline_after");
    request.baseline_before = int("baseline_before");
    request.points = int("points") as usize;
    request.options = options(text("options"));
    if !text("time_group").is_empty() {
        request.grouping = TimeGrouping::from_name(text("time_group")).unwrap();
    }
    request.grouping_options = text("time_group_options").to_string();
    request.tier = params["tier"].as_u64().map(|t| t as usize);
    request.limit = int("cardinality_limit").max(int("limit")) as usize;
    request
}

/// A number as JSON has it: `null` for NaN.
fn number(v: f64) -> Value {
    serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
}

fn totals(s: &Stats) -> Value {
    json!([
        number(s.min),
        s.average(),
        number(s.max),
        s.sum,
        s.count,
        s.anomaly_count
    ])
}

fn window(after: i64, before: i64, points: usize) -> Value {
    json!({"after": after, "before": before, "duration": before - after, "points": points})
}

fn statistics(weights: &Weights) -> Value {
    let s = &weights.statistics;
    json!({"db_queries": s.db_queries, "query_result_points": s.result_points, "db_points_read": s.db_points,
           "db_points_per_tier": &s.db_points_per_tier[..3]})
}

fn result_limit(limit: usize, total: usize, returned: usize, unit: &str) -> Value {
    json!({"limit": limit, "total": total, "returned": returned, "unit": unit, "truncated": total > returned,
           "summary_scope": "all"})
}

/// Rows of dimensions, instances, contexts and nodes, keyed as the generator of the fixtures keys them.
fn per_dimension(weights: &Weights, metrics: &[MetricInput]) -> (Value, usize) {
    let baseline = weights.windows.baseline.is_some();
    let row = |key: String, value: f64, high: &Stats, base: &Stats| {
        let mut row = vec![json!(key), number(value), totals(high)];
        if baseline {
            row.push(totals(base));
        }
        (key, Value::Array(row))
    };
    let mut rows = Vec::new();
    let mut parents: Vec<(String, bool, Aggregate)> = Vec::new();
    let mut returned = 0;
    for w in &weights.results {
        let m = &metrics[w.metric];
        let (node, context, instance) = (
            &m.instance.node.hostname,
            &m.instance.context.id,
            &m.instance.id,
        );
        if w.selected {
            let key = format!("0 {node} {context} {instance} {}", m.id);
            rows.push(row(key, w.value, &w.highlighted, &w.baseline));
            returned += 1;
        }
        for (key, selected) in [
            (
                format!("1 {node} {context} {instance} -"),
                w.instance_selected,
            ),
            (format!("2 {node} {context} - -"), w.context_selected),
            (format!("3 {node} - - -"), w.node_selected),
        ] {
            let place = parents.iter().position(|p| p.0 == key).unwrap_or_else(|| {
                parents.push((key, selected, Aggregate::default()));
                parents.len() - 1
            });
            parents[place].2.add(w);
        }
    }
    for (key, selected, a) in parents {
        if selected {
            rows.push(row(key, a.average(), &a.highlighted, &a.baseline));
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    (rows.into_iter().map(|r| r.1).collect(), returned)
}

fn v2(case: &Value, request: &Request, weights: &Weights, metrics: &[MetricInput]) -> Value {
    let w = weights.windows;
    let mut out = Map::new();
    out.insert(
        "window".into(),
        window(w.highlight.after, w.highlight.before, w.points),
    );
    out.insert(
        "baseline".into(),
        w.baseline.map_or(Value::Null, |b| {
            window(b.span.after, b.span.before, w.points << b.shifts)
        }),
    );
    out.insert("stats".into(), statistics(weights));
    out.insert("correlated_dimensions".into(), json!(weights.results.len()));
    out.insert("total_dimensions_count".into(), json!(weights.examined));

    let text = |key: &str| case["params"][key].as_str().unwrap_or("");
    let aggregation = Aggregation::parse(text("aggregation"));
    let groups = weights.group(metrics, GroupBy::parse(text("group_by")), aggregation);
    let limit = match groups {
        Some(groups) => {
            let list = groups.groups.iter().map(|g| {
                let a = &g.weight;
                let mut row = vec![
                    json!(g.id),
                    json!(g.name),
                    json!([
                        number(a.min),
                        a.average(),
                        number(a.max),
                        number(a.sum),
                        a.count
                    ]),
                    totals(&a.highlighted),
                ];
                if w.baseline.is_some() {
                    row.push(totals(&a.baseline));
                }
                Value::Array(row)
            });
            out.insert("groups".into(), list.collect());
            result_limit(request.limit, groups.total, groups.groups.len(), "groups")
        }
        None => {
            let (rows, returned) = per_dimension(weights, metrics);
            out.insert("rows".into(), rows);
            result_limit(request.limit, weights.results.len(), returned, "dimensions")
        }
    };
    out.insert(
        "result_limit".into(),
        if request.limit > 0 {
            limit
        } else {
            Value::Null
        },
    );
    Value::Object(out)
}

fn v1(case: &Value, request: &Request, weights: &Weights, metrics: &[MetricInput]) -> Value {
    let w = weights.windows;
    let mut out = Map::new();
    out.insert("after".into(), json!(w.highlight.after));
    out.insert("before".into(), json!(w.highlight.before));
    out.insert("points".into(), json!(w.points));
    if let Some(b) = w.baseline {
        out.insert("baseline_after".into(), json!(b.span.after));
        out.insert("baseline_before".into(), json!(b.span.before));
        out.insert("baseline_points".into(), json!(w.points << b.shifts));
    }
    out.insert("stats".into(), statistics(weights));

    let mut returned = 0;
    let dimension = |w: &Weight| (metrics[w.metric].name.to_string(), w.value);
    if case["params"]["path"] == "metric_correlations" {
        let mut charts = Map::new();
        for w in weights.results.iter().filter(|w| w.selected) {
            let m = &metrics[w.metric];
            let chart = charts
                .entry(m.instance.id.clone())
                .or_insert_with(|| json!({"context": m.instance.context.id, "dimensions": {}}));
            let (name, value) = dimension(w);
            chart["dimensions"][name] = number(value);
            returned += 1;
        }
        out.insert("correlated_charts".into(), Value::Object(charts));
    } else {
        let mut contexts = Map::new();
        let average = |keep: &dyn Fn(&MetricInput) -> bool| {
            let mut all = Aggregate::default();
            weights
                .results
                .iter()
                .filter(|w| keep(&metrics[w.metric]))
                .for_each(|w| all.add(w));
            number(all.average())
        };
        for w in weights.results.iter().filter(|w| w.context_selected) {
            let m = &metrics[w.metric];
            let (context, instance) = (&m.instance.context.id, &m.instance.id);
            let entry = contexts.entry(context.clone()).or_insert_with(
                || json!({"charts": {}, "weight": average(&|o| o.instance.context.id == *context)}),
            );
            if !w.instance_selected {
                continue;
            }
            if entry["charts"][instance].is_null() {
                let weight =
                    average(&|o| o.instance.context.id == *context && o.instance.id == *instance);
                entry["charts"][instance] = json!({"dimensions": {}, "weight": weight});
            }
            if w.selected {
                let (name, value) = dimension(w);
                entry["charts"][instance]["dimensions"][name] = number(value);
                returned += 1;
            }
        }
        out.insert("contexts".into(), Value::Object(contexts));
    }
    out.insert("correlated_dimensions".into(), json!(weights.results.len()));
    out.insert("total_dimensions_count".into(), json!(weights.examined));
    if request.limit > 0 {
        let limit = result_limit(request.limit, weights.results.len(), returned, "dimensions");
        out.insert("result_limit".into(), limit);
    }
    Value::Object(out)
}

fn compare(path: &str, c: &Value, ours: &Value, failures: &mut Vec<String>) {
    match (c, ours) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            // C prints 7 decimals
            if (a - b).abs() > 2e-6 + 2e-8 * a.abs().max(b.abs()) {
                failures.push(format!("{path}: C {a}, ours {b}"));
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                let name = a
                    .get(0)
                    .and_then(Value::as_str)
                    .map_or_else(|| i.to_string(), String::from);
                compare(&format!("{path}[{name}]"), a, b, failures);
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().chain(b.keys().filter(|k| !a.contains_key(*k))) {
                let missing = Value::String("missing".into());
                compare(
                    &format!("{path}.{key}"),
                    a.get(key).unwrap_or(&missing),
                    b.get(key).unwrap_or(&missing),
                    failures,
                );
            }
        }
        _ if c == ours => {}
        _ => failures.push(format!("{path}: C {c}, ours {ours}")),
    }
}

#[test]
fn answers_of_c() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("fixtures/c_answers.json")).unwrap();
    let all = fixture();
    let mut failed = Vec::new();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let request = request(case);
        // the windows are checked first, as the APIs do before they select
        if let Err(error) = Windows::new(&request) {
            assert_eq!(
                (case["status"].as_i64(), case["answer"]["error"].as_str()),
                (Some(400), Some(error.to_string().as_str())),
                "{name}"
            );
            continue;
        }
        let node = case["node"].as_str();
        let metrics: Vec<MetricInput> = all
            .iter()
            .filter(|m| node.is_none_or(|n| m.instance.node.hostname == n))
            .cloned()
            .collect();
        let weights = run(&request, &metrics, &Control::default(), None).unwrap();
        let mut ours = if case["api"] == 1 {
            v1(case, &request, &weights, &metrics)
        } else {
            v2(case, &request, &weights, &metrics)
        };
        let mut c = case["answer"].clone();
        // C answers these from one query of all metrics. It counts the work differently, and gives the chart that is
        // collected every 5 seconds the rows of the 1 second ones, so that a tier adds a bucket before the window.
        // C answers the same requests without a contexts filter as we do (the `value*` and `anomalyrate*` cases).
        if case["params"]["stats"] == "no" {
            for answer in [&mut c, &mut ours] {
                answer.as_object_mut().unwrap().remove("stats");
                answer["rows"].as_array_mut().unwrap().retain(|row| {
                    let key = row[0].as_str().unwrap();
                    !key.contains("cw.slow") && key != "3 node0 - - -"
                });
            }
        }
        let mut failures = Vec::new();
        compare("", &c, &ours, &mut failures);
        if !failures.is_empty() {
            let count = failures.len();
            failures.truncate(6);
            failed.push(format!("{name} ({count}):\n  {}", failures.join("\n  ")));
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {} cases:\n{}",
        failed.len(),
        cases.len(),
        failed.join("\n")
    );
}
