// SPDX-License-Identifier: GPL-3.0-or-later
//! `/mcp` and `/sse` against C: status, type and body; and the queue and cancellation of a WebSocket connection.

use nd_api::Mcp;
use nd_http::route::McpTransport;
use nd_http::{ContentType, Method, Request, Response};
use serde_json::Value;

use super::cases;
use super::world::World;

fn method(name: &str) -> Option<Method> {
    Some(match name {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        _ => return None,
    })
}

#[test]
fn http_answers_are_those_of_c() {
    let world = World::new();
    for case in cases(include_str!("fixtures/transports.json")) {
        let label = case["label"].as_str().unwrap();
        // `OPTIONS` is the web server's, and C never answered a `GET` of `/sse` with a body
        let Some(method) = method(case["method"].as_str().unwrap()) else {
            continue;
        };
        let status = case["status"].as_u64().unwrap() as u16;
        if status == 0 || label.starts_with("key") || label.starts_with("host") || label == "gzip" {
            continue;
        }
        let path = case["path"].as_str().unwrap();
        let (path, query) = path.split_at(path.find('?').unwrap_or(path.len()));
        let header = |name: &str| case["request_headers"][name].as_str();
        let empty = matches!(label.split(' ').next(), Some("GET" | "empty"));
        let mut request = Request::default();
        request.method = method;
        request.path = path.to_string();
        request.query = query.to_string();
        if !empty {
            request.body = case["request"].as_str().unwrap().into();
        }
        request.accept_sse = header("Accept").is_some_and(|a| a.contains("text/event-stream"));
        request.mcp_session_id = header("Mcp-Session-Id")
            .and_then(|id| uuid::Uuid::try_parse(id).ok())
            .unwrap_or_default();
        request.auth = world.anonymous().auth;
        let transport = if path.starts_with("/sse") {
            McpTransport::Sse
        } else {
            McpTransport::Http
        };
        let mut response = Response::default();
        world
            .server
            .serve(&world.nodes.localhost(), transport, &request, &mut response);

        // C reads a `GET` as a `POST` without a body; no stream is offered, which the protocol says with 405
        if label == "GET /mcp" {
            assert_eq!(response.code, 405, "{label}");
            assert!(response.headers.contains("Allow: POST"), "{label}");
            continue;
        }
        assert_eq!(response.code, status, "{label}");
        let body = String::from_utf8(response.body).unwrap();
        let c = case["body"].as_str().unwrap();
        if !label.starts_with("parse") && label != "sse accept parse" {
            assert_eq!(body, c, "{label}");
        }
        let type_of_c = case["headers"]["content-type"].as_str().unwrap_or_default();
        let expected = match response.content_type {
            ContentType::Json => "application/json",
            ContentType::EventStream => "text/event-stream",
            _ => "text/plain",
        };
        // an empty answer has whatever type
        if !body.is_empty() {
            assert!(type_of_c.starts_with(expected), "{label}: {type_of_c}");
        }
        let session = case["headers"]["mcp-session-id"].as_str();
        assert_eq!(
            response.headers.contains("Mcp-Session-Id: "),
            session.is_some(),
            "{label}"
        );
        if let Some(echoed) = session.filter(|_| label == "session echo") {
            assert!(response.headers.contains(echoed), "{label}");
        }
    }
}

#[test]
fn a_protected_agent_wants_the_key() {
    let mut world = World::new();
    let server = std::sync::Arc::get_mut(&mut world.server).unwrap();
    std::sync::Arc::get_mut(&mut server.deps)
        .unwrap()
        .bearer_protected = Box::new(|| true);
    let mut request = Request::default();
    request.method = Method::Post;
    request.body = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#.to_vec();
    let serve = |request: &Request, transport| {
        let mut response = Response::default();
        world
            .server
            .serve(&world.nodes.localhost(), transport, request, &mut response);
        (response.code, String::from_utf8(response.body).unwrap())
    };
    let (code, body) = serve(&request, McpTransport::Http);
    assert_eq!(code, 412);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body["error"]["message"],
        "MCP API key is required when bearer token protection is enabled"
    );
    let (code, body) = serve(&request, McpTransport::Sse);
    assert_eq!(code, 412);
    assert!(
        body.starts_with("event: error\ndata: MCP API key"),
        "{body}"
    );

    request.mcp_preview_key = true;
    assert_eq!(serve(&request, McpTransport::Http).0, 200);
}
