// SPDX-License-Identifier: GPL-3.0-or-later
//! AI clients ask the running daemon.

use serde_json::{Value, json};

use super::*;

/// Sends one message. The head and the body of the answer.
fn post(agent: &Agent, path: &str, headers: &str, message: &Value) -> (String, String) {
    let body = message.to_string();
    let mut stream = UnixStream::connect(agent.at("run/web.sock")).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (head.to_owned(), body.to_owned())
}

/// The answer of a tool, which is JSON in a text.
fn call(agent: &Agent, tool: &str, arguments: Value) -> Value {
    let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                         "params": {"name": tool, "arguments": arguments}});
    let (head, body) = post(agent, "/mcp", "", &message);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|_| panic!("{answer}"))
}

#[test]
fn a_client_asks_for_metrics_alerts_and_functions() {
    let agent = alerts::with_rules();
    let running = agent.start();
    let key = fs::metadata(agent.at("lib/mcp_dev_preview_api_key")).unwrap();
    assert_eq!((key.mode() & 0o777, key.len()), (0o600, 37));

    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}});
    let (_, body) = post(&agent, "/mcp", "", &hello);
    let hello: Value = serde_json::from_str(&body).unwrap();
    assert!(hello["result"]["serverInfo"]["name"].is_string(), "{hello}");
    wait_for("the alert", || alerts::raised(&agent, "promql_high"));
    let alerts = call(&agent, "list_raised_alerts", json!({}));
    assert!(alerts.to_string().contains("promql_high"), "{alerts}");
    let metrics = call(&agent, "list_metrics", json!({"metrics": "test.*"}));
    assert!(metrics.to_string().contains("test.context"), "{metrics}");
    let functions = call(&agent, "list_functions", json!({"nodes": ["tester"]}));
    assert!(functions.to_string().contains("test-function"));

    // events, for older clients
    let ping = json!({"jsonrpc": "2.0", "id": 5, "method": "ping"});
    let (head, body) = post(&agent, "/sse", "", &ping);
    assert!(head.contains("text/event-stream"), "{head}");
    assert!(body.starts_with("event: message\ndata: {"), "{body}");
    assert!(running.stop(Signal::SIGTERM).success());

    // the key stays, and opens nothing while the agent is not claimed
    let before = agent.text("lib/mcp_dev_preview_api_key");
    agent.configure("[web]\n bearer token protection = yes\n");
    let running = agent.start();
    let key = agent.text("lib/mcp_dev_preview_api_key");
    assert_eq!(key, before);
    let header = format!("Authorization: Bearer {}\r\n", key.trim());
    let (head, _) = post(&agent, "/mcp", &header, &ping);
    assert!(!head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn a_websocket_carries_the_protocol() {
    let agent = Agent::new();
    let running = agent.start();
    let mut stream = UnixStream::connect(agent.at("run/web.sock")).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    write!(
        stream,
        "GET /mcp HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: mcp\r\n\r\n"
    )
    .unwrap();
    let read_until = |stream: &mut UnixStream, wanted: &str| {
        let mut got = Vec::new();
        wait_for(wanted, || {
            let mut some = [0; 1024];
            let n = stream.read(&mut some).unwrap();
            assert!(n > 0, "{}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&some[..n]);
            let text = String::from_utf8_lossy(&got).into_owned();
            text.contains(wanted).then_some(text)
        })
    };
    let head = read_until(&mut stream, "\r\n\r\n");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    let message = json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}).to_string();
    // a text frame, with the mask that changes nothing
    let mut frame = vec![
        0x81,
        0x80 | u8::try_from(message.len()).unwrap(),
        0,
        0,
        0,
        0,
    ];
    frame.extend_from_slice(message.as_bytes());
    stream.write_all(&frame).unwrap();
    read_until(&mut stream, "\"result\":{}");
    assert!(running.stop(Signal::SIGTERM).success());
}
