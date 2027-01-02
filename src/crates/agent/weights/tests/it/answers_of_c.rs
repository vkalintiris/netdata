// SPDX-License-Identifier: GPL-3.0-or-later
//! What the C daemon answered about the samples of `fixture`. Each entry of `fixtures/c_answers.json` is a request to
//! `/api/v2/weights`, or to the v1 `weights` or `metric_correlations` of one host, with the parts of the answer that the
//! engine decides, numbers to 9 digits.
//!
//! Our results are turned into the same shapes here, which is also an example of what a writer does with them.

use nd_model_test::{Cases, close, differences};
use nd_query::{Aggregation, Control, GroupBy, MetricInput, Options, Stats, TimeGrouping};
use nd_weights::{Aggregate, Method, Request, Weight, Weights, Windows, run};
use serde_json::{Map, Value, json};

use crate::{NOW, fixture::fixture};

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
    // C answers these from one query of all metrics
    request.as_one_query = !text("scope_contexts").is_empty();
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

/// C prints seven decimals.
fn is_close(_: &str, c: &Value, ours: &Value) -> bool {
    c.as_f64()
        .zip(ours.as_f64())
        .is_some_and(|(c, ours)| close(c, ours, 2e-6, 2e-8))
}

#[test]
fn answers_are_those_of_c() {
    let recorded: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/c_answers.json")).unwrap();
    let all = fixture();
    let mut cases = Cases::default();
    for case in &recorded {
        let name = case["name"].as_str().unwrap();
        let request = request(case);
        // the windows are checked first, as the APIs do before they select
        if let Err(error) = Windows::new(&request) {
            let ours = json!([400, {"error": error.to_string()}]);
            let c = json!([case["status"], case["answer"]]);
            cases.add(name, differences(&c, &ours, is_close));
            continue;
        }
        let node = case["node"].as_str();
        let metrics: Vec<MetricInput> = all
            .iter()
            .filter(|m| node.is_none_or(|n| m.instance.node.hostname == n))
            .cloned()
            .collect();
        let weights = run(&request, &metrics, &Control::default(), None).unwrap();
        let ours = if case["api"] == 1 {
            v1(case, &request, &weights, &metrics)
        } else {
            v2(case, &request, &weights, &metrics)
        };
        let is_known = |path: &str, c: &Value, ours: &Value| {
            // C does not count the points of each tier when one query serves all metrics
            let is_uncounted =
                request.as_one_query && path.starts_with("/stats/db_points_per_tier/") && *c == 0;
            is_uncounted || is_close(path, c, ours)
        };
        cases.add(name, differences(&case["answer"], &ours, is_known));
    }
    cases.end();
}
