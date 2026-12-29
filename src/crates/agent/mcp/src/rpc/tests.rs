// SPDX-License-Identifier: GPL-3.0-or-later
//! The batch cases of C's unit test (`mcp-jsonrpc.c`).

use serde_json::{Value, json};

use super::*;
use crate::error::Code;

/// Answers `ping` and `initialize`; counts what ran.
fn run(text: &str, most: usize, budget: usize) -> (Option<String>, usize) {
    let mut ran = 0;
    let message = parse(text.as_bytes()).unwrap();
    let responses = answer_within(&message, most, budget, &mut |request| {
        ran += 1;
        match request.method {
            "ping" => Ok(json!({})),
            "initialize" => Ok(json!({"protocolVersion": "2025-03-26"})),
            _ => Err(McpError::new(Code::NotFound, "no")),
        }
    });
    (responses.text(), ran)
}

fn ping(id: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#)
}

fn pong(id: u64) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)
}

fn batch(count: u64) -> String {
    let requests: Vec<_> = (0..count).map(ping).collect();
    format!("[{}]", requests.join(","))
}

#[test]
fn a_batch_at_the_limit_runs_and_a_longer_one_runs_nothing() {
    let (response, ran) = run(&batch(64), 64, MAX_RESPONSE);
    let list: Vec<Value> = serde_json::from_str(&response.unwrap()).unwrap();
    assert_eq!((list.len(), ran), (64, 64));

    let (response, ran) = run(&batch(65), 64, MAX_RESPONSE);
    let expected = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Batch has 65 requests, the limit is 64"}}"#;
    assert_eq!((response.unwrap().as_str(), ran), (expected, 0));
}

#[test]
fn an_empty_batch_is_one_error() {
    let expected =
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}}"#;
    assert_eq!(run("[]", 64, 1024), (Some(expected.into()), 0));
}

#[test]
fn past_the_budget_nothing_runs() {
    let too_large = |id| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32001,"message":"Batch response too large"}}}}"#
        )
    };
    let text = format!(
        r#"[{},{},{},{{"jsonrpc":"2.0","method":"ping"}},{{"id":5,"method":"ping"}},{{"jsonrpc":"2.0","id":6,"method":"initialize"}},7]"#,
        ping(1),
        ping(2),
        ping(3),
    );
    let budget = 2 * pong(1).len() + pong(1).len() / 2;
    let expected = format!(
        r#"[{},{},{},{{"jsonrpc":"2.0","id":5,"error":{{"code":-32600,"message":"Invalid or missing jsonrpc version"}}}},{},{{"jsonrpc":"2.0","id":null,"error":{{"code":-32600,"message":"Invalid request"}}}}]"#,
        pong(1),
        pong(2),
        too_large(3),
        too_large(6),
    );
    assert_eq!(run(&text, 64, budget), (Some(expected), 3));

    // responses exactly at the budget: the next request does not run
    let text = format!("[{},{},{}]", ping(1), ping(2), ping(3));
    let expected = format!("[{},{},{}]", pong(1), pong(2), too_large(3));
    assert_eq!(run(&text, 64, 2 * pong(1).len()), (Some(expected), 2));
}

#[test]
fn an_id_of_a_wrong_type_stops_the_request() {
    let expected =
        r#"[{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid id"}}]"#;
    let text = r#"[{"jsonrpc":"2.0","id":{},"method":"ping"}]"#;
    assert_eq!(run(text, 64, 1024), (Some(expected.into()), 0));
}

#[test]
fn notifications_run_and_nothing_is_answered() {
    let text = r#"[{"jsonrpc":"2.0","method":"ping"}]"#;
    assert_eq!(run(text, 64, 1024), (None, 1));
}

#[test]
fn only_the_first_value_is_read_and_deep_nesting_is_refused() {
    assert_eq!(parse(b"{} trailing"), Ok(json!({})));
    assert!(parse(b"").is_err());
    assert!(parse(b"{x").is_err());
    let deep = "[".repeat(100_000);
    assert!(parse(deep.as_bytes()).is_err());
}
