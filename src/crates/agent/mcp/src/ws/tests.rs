// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::tests::World;

/// A connection, and what it says.
fn connect(world: &World) -> (Connection, Receiver<String>, Say) {
    let (said, hears) = channel();
    let say: Say = Arc::new(move |text| {
        if let Some(text) = text {
            let _ = said.send(text);
        }
    });
    let connection = Connection::new((*world.server).clone(), world.anonymous());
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

fn hang(id: u64) -> String {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
        "name": "execute_function", "arguments": {"node": "agent", "function": "fx-hang"}}})
    .to_string()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_cancelled_call_ends_the_function_and_is_not_answered() {
    let world = World::new();
    let hanging = world.register_hanging("fx-hang");
    let (mut connection, hears, say) = connect(&world);
    connection.take(&hang(1), &say);
    until("the call", || hanging.calls() == 1);
    // the frames that follow are read and answered meanwhile
    connection.take(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &say);
    assert_eq!(next(&hears)["id"], 2);
    connection.take(
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#,
        &say,
    );
    until("the cancellation", || hanging.cancelled() == 1);
    connection.take(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#, &say);
    assert_eq!(next(&hears)["id"], 3);
}

#[test]
fn a_connection_with_enough_that_waits_takes_no_more() {
    let world = World::new();
    let hanging = world.register_hanging("fx-hang");
    let (mut connection, hears, say) = connect(&world);
    for id in 0..MOST_WAITING as u64 {
        assert!(!connection.full(), "{id}");
        connection.take(&hang(id), &say);
    }
    assert!(connection.full());
    until("the calls", || hanging.calls() == MOST_WAITING);
    // one that ends makes room
    connection.take(
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":0}}"#,
        &say,
    );
    until("room", || !connection.full());
    connection.on_disconnect();
    until("the cancellations", || hanging.cancelled() == MOST_WAITING);
    assert!(hears.try_recv().is_err());
}

#[test]
fn large_messages_that_wait_fill_a_connection_sooner() {
    let world = World::new();
    let hanging = world.register_hanging("fx-hang");
    let (mut connection, _hears, say) = connect(&world);
    let large = |id: u64| {
        let mut message: Value = serde_json::from_str(&hang(id)).unwrap();
        message["params"]["arguments"]["q"] = "x".repeat(MOST_WAITING_BYTES * 2 / 3).into();
        message.to_string()
    };
    connection.take(&large(1), &say);
    assert!(!connection.full());
    connection.take(&large(2), &say);
    assert!(connection.full());
    until("the calls", || hanging.calls() == 2);
}

/// Text of a few bytes a value takes many times as much memory once parsed.
#[test]
fn a_message_of_too_many_values_is_not_parsed() {
    let world = World::new();
    let (mut connection, hears, say) = connect(&world);
    let message = format!("[{}{{}}]", r#"{"":0},"#.repeat(140_000));
    assert!(message.len() > 900_000 && message.len() <= nd_http::MAX_REQUEST_SIZE);
    connection.take(&message, &say);
    assert_eq!(next(&hears)["error"]["code"], -32700);
}
