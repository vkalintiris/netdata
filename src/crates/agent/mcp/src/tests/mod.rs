// SPDX-License-Identifier: GPL-3.0-or-later
//! The server against recordings of C (`fixtures/`): the same requests, over the same nodes, samples and functions,
//! and answers that mean the same.

mod arguments;
mod functions;
mod server;
mod transports;
mod world;

pub(crate) use world::World;

use serde_json::{Value, json};

use crate::Hooks;

/// What changes from one daemon or moment to the next, or that the daemon of the tests does not have: its nodes are
/// not connected, have no health and stream nothing. `searches` counts the work of a search.
const MASKED: &[&str] = &[
    "info",
    "version",
    "age",
    "since",
    "timings",
    "last_entry",
    "connected",
    "searches",
    "capabilities",
    "health",
    "db",
    "os",
    "hw",
    "ingest",
    "state",
];

fn masked(path: &str) -> bool {
    let key = path.rsplit('/').next().unwrap_or_default();
    MASKED.contains(&key) || key.ends_with("_ms") || path.ends_with("/instances/0/functions")
}

/// C's daemon has functions of its own besides those of the plugin, and its clock moved on while it was recorded.
fn comparable(label: &str, answer: &mut Value) {
    let Some(text) = answer.pointer_mut("/result/content/0/text") else {
        return;
    };
    let Some(Ok(mut body)) = text.as_str().map(serde_json::from_str::<Value>) else {
        return;
    };
    if label.starts_with("list_functions")
        && let Some(functions) = body["functions"].as_array_mut()
    {
        functions.retain(|f| f["name"].as_str().is_some_and(|n| n.starts_with("fx-")));
        // C lists them as they were registered, the daemon by name
        functions.sort_by_key(|f| f["name"].as_str().map(str::to_string));
    }
    // a window before the retention is moved to ten years ago
    if label == "query_metrics: outside" {
        body["view"]["after"] = Value::Null;
        body["view"]["before"] = Value::Null;
    }
    // one sample more of a metric that is slower than the others, at the start of the window: `nd-weights`
    if label.starts_with("find_unstable_metrics")
        && let Some(rows) = body["results"].as_array_mut()
    {
        rows.retain(|row| row[7] != "app.slow");
    }
    *text = body.to_string().into();
}

/// C lists labels in the order they were set, the model by name.
fn by_id(key: &str, list: &[Value]) -> Vec<Value> {
    let mut list = list.to_vec();
    if key.ends_with("/labels") {
        list.sort_by_key(|label| label["id"].as_str().map(str::to_string));
    }
    list
}

/// Whether two values mean the same. A text that is JSON is compared as JSON.
fn differences(path: &str, ours: &Value, c: &Value, out: &mut Vec<String>) {
    if masked(path) {
        return;
    }
    match (ours, c) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let path = format!("{path}/{key}");
                match (a.get(key), b.get(key)) {
                    (Some(a), Some(b)) => differences(&path, a, b, out),
                    _ if masked(&path) => {}
                    (a, b) => out.push(format!("{path}: {} | {}", short(a), short(b))),
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            let (a, b) = (by_id(path, a), by_id(path, b));
            for (i, (a, b)) in a.iter().zip(&b).enumerate() {
                differences(&format!("{path}/{i}"), a, b, out);
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64().unwrap(), b.as_f64().unwrap());
            if (a - b).abs() > 2e-5 * a.abs().max(b.abs()).max(1.0) {
                out.push(format!("{path}: {a} | {b}"));
            }
        }
        (Value::String(a), Value::String(b)) if a != b => {
            match (serde_json::from_str(a), serde_json::from_str(b)) {
                (Ok(a @ Value::Object(_)), Ok(b @ Value::Object(_))) => {
                    differences(path, &a, &b, out)
                }
                _ => out.push(format!("{path}: {a:?} | {b:?}")),
            }
        }
        _ if ours == c => {}
        _ => out.push(format!(
            "{path}: {} | {}",
            short(Some(ours)),
            short(Some(c))
        )),
    }
}

fn short(value: Option<&Value>) -> String {
    let text = value.map_or("-".to_string(), Value::to_string);
    text.chars().take(200).collect()
}

fn cases(text: &str) -> Vec<Value> {
    serde_json::from_str(text).unwrap()
}

/// The message of a case, as it was sent.
fn request(case: &Value) -> String {
    match &case["request"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// C answers a tool that failed with an error of the protocol; here that is the result of the tool, and only what is
/// wrong with the request itself is an error, of invalid parameters.
fn as_result(c: &mut Value, request: &str) {
    let tool_call = request.contains("tools/call");
    let Some(message) = c["error"]["message"].as_str().map(str::to_string) else {
        return;
    };
    if !tool_call {
        return;
    }
    let id = c["id"].clone();
    *c = if message.starts_with("Unknown tool") || message.contains("'name'") {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": message,
            "data": {"status": "error", "code": "INVALID_PARAMS", "codeNumeric": 2, "message": message}}})
    } else {
        json!({"jsonrpc": "2.0", "id": id, "result": {
            "content": [{"type": "text", "text": message}], "isError": true}})
    };
}

/// The examples of C's help texts that the server does not accept, corrected here.
fn mend_examples(value: &mut Value) {
    match value {
        Value::String(text) => {
            *text = text
                .replace("*docker*\"],\n", "*docker*\"]\n")
                .replace("[\"_HOSTNAME\", \"=\", ", "[\"_HOSTNAME\", \"==\", ");
        }
        Value::Array(items) => items.iter_mut().for_each(mend_examples),
        Value::Object(members) => members.values_mut().for_each(mend_examples),
        _ => {}
    }
}

/// Where the answer is meant to differ, and why. Each is told to users.
fn differs_on_purpose(label: &str) -> bool {
    // C's parser words its own errors
    label == "parse error"
    // C reads `after` and `before` where the baseline is asked, so it never finds anything
    || label.starts_with("find_correlated_metrics")
    // a value of another type: C takes it for absent and answers another question, or words the error otherwise.
    // Here it is converted or refused; see `arguments`
    || [
        "list_metrics: metrics array",
        "list_metrics: nodes string",
        "list_metrics: limit string",
        "get_metrics_details: string",
        "list_nodes: nodes",
        "list_nodes: unknown",
        "list_nodes: pattern",
        "list_functions: string",
        "query_metrics: metric number",
        "query_metrics: percentile number",
        "query_metrics: points string",
        "query_metrics: group_by bad",
        "query_metrics: group_by string",
        "query_metrics: labels string",
        "query_metrics: labels array",
        "find_anomalous_metrics: metrics string",
        "find_unstable_metrics: metrics string",
        "list_alert_transitions: status string",
        "list_alert_transitions: cursor number",
        "execute_function: cond not array",
        "execute_function: selections string",
    ]
    .contains(&label)
    // C moves a `cardinality_limit` under the minimum of the schema up to it without saying so
    || (label.starts_with("find_") && label.contains(": limit"))
}

#[test]
fn answers_are_those_of_c() {
    let world = World::new();
    let client = world.anonymous();
    let mut failed = Vec::new();
    for case in cases(include_str!("fixtures/http.json")) {
        let label = case["label"].as_str().unwrap();
        let ours = world
            .server
            .message(&client, request(&case).as_bytes(), &Hooks::default());
        let c = case["body"].as_str().unwrap();
        let mut ours = ours.map_or(Value::Null, |t| serde_json::from_str(&t).unwrap());
        let mut c = if c.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(c).unwrap()
        };
        as_result(&mut c, &request(&case));
        mend_examples(&mut c);
        comparable(label, &mut ours);
        comparable(label, &mut c);
        if differs_on_purpose(label) {
            continue;
        }
        let mut out = Vec::new();
        differences("", &ours, &c, &mut out);
        if !out.is_empty() {
            out.truncate(4);
            failed.push(format!("{label}\n    {}", out.join("\n    ")));
        }
    }
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn the_tools_are_listed_as_c_lists_them() {
    let names: Vec<String> = crate::tools::list()
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names.len(), 13);
    let world = World::new();
    for name in names {
        let message =
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name}});
        let answer = world
            .server
            .message(
                &world.admin(),
                message.to_string().as_bytes(),
                &Hooks::default(),
            )
            .unwrap();
        assert!(!answer.contains("Unknown tool"), "{answer}");
    }
}

#[test]
fn nobody_may_do_more_than_over_the_api() {
    let world = World::new();
    let nobody = world.client(Default::default());
    for name in [
        "list_metrics",
        "list_nodes",
        "list_functions",
        "query_metrics",
        "find_anomalous_metrics",
        "list_raised_alerts",
        "execute_function",
    ] {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": name, "arguments": {"nodes": ["child-a"], "node": "agent", "function": "fx-table"}}});
        let answer = world
            .server
            .message(&nobody, message.to_string().as_bytes(), &Hooks::default())
            .unwrap();
        assert!(answer.contains("not allowed"), "{name}: {answer}");
    }
    assert!(world.alerts.list.lock().unwrap().is_empty());
    assert!(world.asked.lock().unwrap().is_empty());
}

#[test]
fn what_is_asked_of_alerts_is_what_c_asks() {
    let world = World::new();
    let call = |name: &str, arguments: Value| {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        world
            .server
            .message(
                &world.anonymous(),
                message.to_string().as_bytes(),
                &Hooks::default(),
            )
            .unwrap()
    };
    let answer = call(
        "list_raised_alerts",
        json!({"nodes": ["child-a", "child-b"], "metrics": ["disk.io"], "alerts": "disk*", "after": -5}),
    );
    assert!(answer.contains(r#"{\"alerts\":[]}"#), "{answer}");
    call("list_running_alerts", json!({"cardinality_limit": 7}));
    assert_eq!(
        *world.alerts.list.lock().unwrap(),
        [
            crate::AlertsQuestion {
                raised: true,
                nodes: Some("child-a|child-b".into()),
                contexts: Some("disk.io".into()),
                alerts: Some("disk*".into()),
                after: 0,
                before: 0,
                limit: 200,
            },
            crate::AlertsQuestion {
                after: -3600,
                limit: 7,
                ..Default::default()
            },
        ]
    );

    call(
        "list_alert_transitions",
        json!({"status": ["CRITICAL", "WARNING"], "roles": ["sysadmin"], "metrics": ["disk.io"],
            "cursor": "1700000000.1700000000000000.33333333-0000-4000-8000-000000000003", "timeout": 5}),
    );
    assert_eq!(
        *world.alerts.transitions.lock().unwrap(),
        [crate::TransitionsQuestion {
            status: Some("CRITICAL|WARNING".into()),
            roles: Some("sysadmin".into()),
            contexts: Some("disk.io".into()),
            after: -3600,
            before: 0,
            timeout_ms: 5000,
            last: 100,
            cursor: Some("1700000000.1700000000000000.33333333-0000-4000-8000-000000000003".into()),
            ..Default::default()
        }]
    );
}

#[test]
fn a_baseline_is_read_and_one_that_is_not_given_comes_before_the_window() {
    let world = World::new();
    let now = world.now.load(std::sync::atomic::Ordering::Relaxed);
    let find = |arguments: Value| {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "find_correlated_metrics", "arguments": arguments}});
        let answer = world
            .server
            .message(
                &world.anonymous(),
                message.to_string().as_bytes(),
                &Hooks::default(),
            )
            .unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let text = answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let window = json!({"after": now - 90, "before": now - 30, "nodes": ["child-b"]});
    let found = find(window.clone());
    assert!(!found["results"].as_array().unwrap().is_empty(), "{found}");

    // the window itself as its own baseline: nothing changed in volume
    let mut same = window;
    same["baseline_after"] = (now - 90).into();
    same["baseline_before"] = (now - 30).into();
    assert_ne!(find(same)["results"], found["results"]);
}
