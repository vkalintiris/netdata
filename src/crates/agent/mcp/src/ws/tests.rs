// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::tests::World;

/// A connection, and what it says.
fn connect(world: &World) -> (Connection, Receiver<String>, impl Fn(String) + Clone) {
    let (said, hears) = channel();
    let say = move |text| {
        let _ = said.send(text);
    };
    let mut connection = Connection::new(world.server.clone(), world.anonymous());
    connection.start(say.clone());
    (connection, hears, say)
}

fn next(hears: &Receiver<String>) -> Value {
    let text = hears.recv_timeout(Duration::from_secs(20)).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn frames_are_answered_as_c_answers_them() {
    let world = World::new();
    let (mut connection, hears, say) = connect(&world);
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../tests/fixtures/ws.json")).unwrap();
    // binary frames are the web server's messages of another kind
    for case in cases.iter().filter(|case| case["opcode"] == 1) {
        let message = case["message"].as_str().unwrap();
        connection.take(message, &say);
        for reply in case["replies"].as_array().unwrap() {
            let c: Value = serde_json::from_str(reply.as_str().unwrap()).unwrap();
            let ours = next(&hears);
            // results of the server and of the tools are compared elsewhere
            assert_eq!(ours["id"], c["id"], "{message}");
            assert_eq!(ours["error"]["code"], c["error"]["code"], "{message}");
            assert_eq!(ours.is_array(), c.is_array(), "{message}");
        }
    }
    // nothing is left over
    connection.take(r#"{"jsonrpc":"2.0","id":"last","method":"ping"}"#, &say);
    assert_eq!(next(&hears)["id"], "last");
}

fn slow(id: u64) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
        "name": "execute_function", "_meta": {"progressToken": "p"},
        "arguments": {"node": "agent", "function": "fx-slow", "timeout": 30}}})
    .to_string()
}

#[test]
fn a_cancelled_request_is_not_answered() {
    let world = World::new();
    let (mut connection, hears, say) = connect(&world);
    let started = std::time::Instant::now();
    connection.take(&slow(1), &say);
    connection.take(
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
        &say,
    );
    connection.take(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &say);
    let mut answer = next(&hears);
    while answer["method"] == "notifications/progress" {
        answer = next(&hears);
    }
    assert_eq!(answer["id"], 2, "{answer}");
    // the function takes four seconds, and is not waited for
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_full_queue_refuses() {
    let world = World::new();
    let (mut connection, hears, say) = connect(&world);
    for id in 0..QUEUE as u64 + 2 {
        connection.take(&slow(id), &say);
    }
    let mut answer = next(&hears);
    while answer["method"] == "notifications/progress" {
        answer = next(&hears);
    }
    assert_eq!(answer["error"]["code"], -32000, "{answer}");
    connection.on_disconnect();
}
