// SPDX-License-Identifier: GPL-3.0-or-later
//! Where our answers are meant to differ from those of the C daemon, all of them for this crate, and what is done to
//! both before they are compared. The comparisons are in `recorded.rs`, `functions.rs` and `transports.rs`.

use serde_json::{Value, json};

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

pub fn masked(path: &str) -> bool {
    let key = path.rsplit('/').next().unwrap_or_default();
    MASKED.contains(&key) || key.ends_with("_ms") || path.ends_with("/instances/0/functions")
}

/// C's daemon has functions of its own besides those of the plugin, and its clock moved on while it was recorded.
pub fn comparable(label: &str, answer: &mut Value) {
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

/// C answers a tool that failed with an error of the protocol; here that is the result of the tool, and only what is
/// wrong with the request itself is an error, of invalid parameters.
pub fn as_result(c: &mut Value, request: &str) {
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
pub fn mend_examples(value: &mut Value) {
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
pub fn differs_on_purpose(label: &str) -> bool {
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

/// Recorded requests of `/mcp` and `/sse` that are not compared: the recordings of the web server's part of them (the
/// key, the host, compression), and a `GET` of `/sse`, which C never answered with a body.
pub fn transport_is_compared(label: &str, status: u16) -> bool {
    !(status == 0 || label.starts_with("key") || label.starts_with("host") || label == "gzip")
}
