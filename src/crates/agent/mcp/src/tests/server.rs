// SPDX-License-Identifier: GPL-3.0-or-later
//! Behind the web server: functions that are waited for hold none of its threads, a client that leaves ends them, and
//! large answers ask for memory.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use nd_api::{Host, Mcp};
use nd_http::route::McpTransport;
use nd_http::{Config, Handler, Limits, Load, Request, Response, Server as Web, access};
use nd_http::{Protocol, Session};
use serde_json::{Value, json};

use super::World;
use crate::Server;

const MIB: usize = 1024 * 1024;

struct Front {
    server: Arc<Server>,
    host: Arc<Host>,
}

impl Handler for Front {
    fn handle(&self, req: &Request, resp: &mut Response) {
        // an answer of somebody else, to take the memory with
        if req.path == "/big" {
            resp.code = 200;
            resp.body = vec![b'x'; 4 * MIB];
            return;
        }
        let transport = if req.path.starts_with("/sse") {
            McpTransport::Sse
        } else {
            McpTransport::Http
        };
        self.server.serve(&self.host, transport, req, resp);
    }

    fn websocket(&self, req: &Request, _protocol: Protocol) -> Option<Box<dyn Session>> {
        Some(self.server.websocket(req))
    }
}

struct Fixture {
    address: SocketAddr,
    load: Load,
    runtime: tokio::runtime::Runtime,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Fixture {
    fn new(world: &World, limits: Limits) -> Self {
        Self::on(world, limits, "127.0.0.1:0=dashboard|mcp")
    }

    fn on(world: &World, limits: Limits, bind_to: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let config = Config {
            bind_to: bind_to.into(),
            max_sockets: 256,
            ..Config::default()
        };
        let front = Arc::new(Front {
            server: world.server.clone(),
            host: world.nodes.localhost(),
        });
        let guard = runtime.enter();
        let web = Web::bind(config, front).unwrap().with_limits(limits);
        let (address, load) = (web.listeners()[0].address.unwrap(), web.load());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        runtime.spawn(web.run(async {
            let _ = stopped.await;
        }));
        drop(guard);
        Self {
            address,
            load,
            runtime,
            stop: Some(stop),
        }
    }

    fn send(&self, head: &str, body: &str) -> TcpStream {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(
            stream,
            "{head} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        stream
    }

    /// A WebSocket of MCP on which `messages` were sent.
    fn websocket(&self, messages: &[Value]) -> TcpStream {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        write!(
            stream,
            "GET /mcp HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Protocol: mcp\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 101"));
        for message in messages {
            let text = message.to_string();
            // a text frame, with the mask that changes nothing
            let mut frame = vec![0x81, 0x80 | 126];
            frame.extend((text.len() as u16).to_be_bytes());
            frame.extend([0; 4]);
            frame.extend(text.as_bytes());
            stream.write_all(&frame).unwrap();
        }
        stream
    }

    fn post(&self, path: &str, message: &Value) -> TcpStream {
        self.send(&format!("POST {path}"), &message.to_string())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // the connections that are left have nothing to finish
        self.runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(20)).await });
    }
}

fn read(mut stream: TcpStream) -> String {
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).unwrap();
    String::from_utf8(reply).unwrap()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}})
}

fn run_function(id: u64, function: &str) -> Value {
    call(
        id,
        "execute_function",
        json!({"node": "agent", "function": function}),
    )
}

#[test]
fn a_websocket_is_read_no_further_than_it_may_wait_and_leaving_ends_it_all() {
    let world = World::new();
    let hanging = world.register_hanging("fx-hang");
    let fixture = Fixture::new(&world, Limits::default());
    let messages: Vec<Value> = (0..40).map(|id| run_function(id, "fx-hang")).collect();
    let client = fixture.websocket(&messages);
    until("the calls", || hanging.calls() >= 8);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(hanging.calls(), 8);
    drop(client);
    until("the cancellations", || hanging.cancelled() >= 8);
    // nothing that was still unread runs on
    until("the rest", || hanging.cancelled() == hanging.calls());
}

/// Who opens a port to MCP alone wants every tool there, as in C.
#[test]
fn a_port_of_mcp_alone_has_all_tools() {
    let world = World::new();
    let fixture = Fixture::on(&world, Limits::default(), "127.0.0.1:0=mcp");
    for (name, arguments) in [
        ("list_metrics", json!({})),
        ("list_nodes", json!({})),
        ("list_raised_alerts", json!({})),
        (
            "execute_function",
            json!({"node": "agent", "function": "fx-table"}),
        ),
        ("find_unstable_metrics", json!({})),
    ] {
        let answer = read(fixture.post("/mcp", &call(1, name, arguments)));
        assert!(
            answer.contains(r#""result""#) && !answer.contains(r#""isError""#),
            "{name}: {answer}"
        );
    }
}

#[test]
fn what_is_answered_with_what_the_specification_says() {
    let world = World::new();
    let fixture = Fixture::new(&world, Limits::default());
    // a client's response to a request of the server: nothing to say
    let response = json!({"jsonrpc": "2.0", "id": 1, "result": {}});
    assert!(read(fixture.post("/mcp", &response)).starts_with("HTTP/1.1 202"));
    assert!(read(fixture.send("GET /mcp", "")).starts_with("HTTP/1.1 405"));
    let unknown = read(fixture.post("/mcp", &call(1, "no_such_tool", json!({}))));
    assert!(unknown.contains("-32602"), "{unknown}");
}

#[test]
fn functions_that_hang_hold_no_thread_and_end_when_the_client_leaves() {
    let world = World::new();
    let hanging = world.register_hanging("fx-hang");
    let web = Fixture::new(
        &world,
        Limits {
            threads: 2,
            ..Limits::default()
        },
    );
    let mut waiting: Vec<TcpStream> = (0..63)
        .map(|id| web.post("/mcp", &run_function(id, "fx-hang")))
        .collect();
    // in a batch too, after and before requests that are answered at once
    let ping = json!({"jsonrpc": "2.0", "id": "p", "method": "ping"});
    let batch = json!([ping, run_function(63, "fx-hang"), ping]);
    waiting.push(web.post("/sse", &batch));
    until("the calls", || hanging.calls() == 64);

    let started = Instant::now();
    for message in [
        ping.clone(),
        call(1, "list_nodes", json!({})),
        call(2, "list_metrics", json!({})),
        run_function(3, "fx-table"),
    ] {
        let reply = read(web.post("/mcp", &message));
        assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
        assert!(reply.contains(r#""result""#), "{reply}");
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(hanging.cancelled(), 0);

    drop(waiting);
    until("the cancellations", || hanging.cancelled() == 64);
}

#[test]
fn a_function_that_answers_later_is_framed_as_any_answer() {
    let world = World::new();
    let hanging = world.register_hanging("fx-hang");
    let web = Fixture::new(&world, Limits::default());
    let stream = web.post("/sse", &run_function(7, "fx-hang"));
    until("the call", || hanging.calls() == 1);
    for responder in hanging.waiting.lock().unwrap().drain(..) {
        responder.respond(nd_functions::Reply::json(
            200,
            r#"{"status":200,"type":"text"}"#,
        ));
    }
    let reply = read(stream);
    assert!(reply.contains("text/event-stream"), "{reply}");
    assert!(
        reply.contains("event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":7,"),
        "{reply}"
    );
    assert!(reply.ends_with("event: complete\ndata: {}\n\n"), "{reply}");
}

#[test]
fn large_answers_are_refused_when_there_is_no_memory_for_them() {
    let world = World::new();
    let rows: Vec<Value> = (0..200_000)
        .map(|i| json!([i, "a row of a large table"]))
        .collect();
    let table = json!({"status": 200, "type": "table", "data": rows,
        "columns": {"a": {"index": 0}, "b": {"index": 1}}});
    assert!(table.to_string().len() > 5 * MIB);
    let info = json!({"v": 1, "status": 200, "type": "table", "accepted_params": [], "required_params": []});
    world.register_large("fx-huge", &info, &table.to_string());
    let web = Fixture::new(
        &world,
        Limits {
            answer_memory: MIB,
            ..Limits::default()
        },
    );
    let now = world.now.load(Relaxed);
    let asked = [
        run_function(1, "fx-huge"),
        call(
            2,
            "find_unstable_metrics",
            json!({"after": now - 90, "before": now - 30}),
        ),
        call(
            3,
            "get_nodes_details",
            json!({"nodes": ["agent", "child-a", "child-b"]}),
        ),
    ];
    // alone, an answer may be larger than the whole budget
    for message in &asked {
        let reply = read(web.post("/mcp", message));
        assert!(reply.starts_with("HTTP/1.1 200 "), "{:.300}", reply);
    }

    // who never reads takes the place of the one answer that may go beyond it
    let silent = web.send("GET /big", "");
    until("the other answer", || {
        web.load.figures().answer_bytes >= 4 * MIB
    });
    for message in &asked {
        let reply = read(web.post("/mcp", message));
        assert!(
            reply.starts_with("HTTP/1.1 503 "),
            "{message}: {:.900}",
            reply
        );
        assert!(reply.contains("\r\nRetry-After: "), "{:.300}", reply);
    }
    // what is small always goes
    let reply = read(web.post(
        "/mcp",
        &json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}),
    ));
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    drop(silent);
}

#[test]
fn lists_of_tools_that_nobody_reads_are_refused_when_the_memory_is_full() {
    let world = World::new();
    let web = Fixture::new(
        &world,
        Limits {
            answer_memory: MIB,
            ..Limits::default()
        },
    );
    let batch: Vec<Value> = (0..64)
        .map(|id| json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"}))
        .collect();
    let batch = Value::Array(batch);
    let size = read(web.post("/mcp", &batch)).len();
    assert!(size > 2 * MIB, "{size}");

    let silent = web.post("/mcp", &batch);
    until("the answer that may go beyond the limit", || {
        web.load.figures().answer_bytes > MIB
    });
    for _ in 0..3 {
        let reply = read(web.post("/mcp", &batch));
        assert!(reply.starts_with("HTTP/1.1 503 "), "{:.300}", reply);
    }
    assert!(web.load.figures().answer_bytes < 2 * size);
    drop(silent);
}

#[test]
fn a_thread_of_a_runtime_may_call() {
    let world = World::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let answer = runtime.block_on(async {
        world.server.message(
            &world.anonymous(),
            run_function(1, "fx-table").to_string().as_bytes(),
            &Default::default(),
        )
    });
    assert!(answer.unwrap().contains(r#""result""#));
}

/// Whether MCP and `/api/v3/function` let the same callers run the same functions.
#[test]
fn a_function_is_for_those_it_is_for_over_the_api() {
    use nd_api::endpoints::{FunctionEndpoint, FunctionRequest};
    use nd_api::{Endpoint, Operation, authorize, of};
    use nd_http::route::ApiVersion;
    use nd_http::{Acl, Auth, AuthMethod, Role};

    let world = World::new();
    world.register_needing("fx-signed", access::SIGNED_ID);

    let callers = [
        ("nobody", Auth::default()),
        ("anonymous", world.anonymous().auth),
        (
            "signed in",
            Auth {
                method: AuthMethod::Cloud,
                role: Role::Member,
                access: access::SIGNED_ID | access::ANONYMOUS_DATA,
                ..Auth::default()
            },
        ),
        ("admin", world.admin().auth),
    ];
    let route = of(ApiVersion::V3, Endpoint::Function).unwrap();
    let endpoint = FunctionEndpoint(world.server.deps.functions.clone());
    let mut allowed = Vec::new();
    for (who, auth) in callers {
        for function in ["fx-table", "fx-signed", "fx-secret"] {
            let client = world.client(auth.clone());
            let run = crate::Run {
                server: &world.server,
                client: &client,
                now: 0,
                gone: Arc::new(|| false),
                notify: Arc::new(|_| {}),
            };
            let by_api = authorize(&route.rule, Acl::ALL_FEATURES, &client.auth).is_ok()
                && endpoint
                    .run(
                        &run.caller(client.host.clone()),
                        &FunctionRequest {
                            function: function.into(),
                            ..Default::default()
                        },
                    )
                    .is_ok_and(|reply| reply.code == 200);
            let message = run_function(1, function).to_string();
            let answer = world
                .server
                .message(&client, message.as_bytes(), &Default::default())
                .unwrap();
            assert_eq!(
                answer.contains(r#""result""#) && !answer.contains(r#""isError""#),
                by_api,
                "{who} {function}: {answer}"
            );
            if by_api {
                allowed.push((who, function));
            }
        }
    }
    assert_eq!(
        allowed,
        [
            ("anonymous", "fx-table"),
            ("signed in", "fx-table"),
            ("signed in", "fx-signed"),
            ("admin", "fx-table"),
            ("admin", "fx-signed"),
            ("admin", "fx-secret"),
        ]
    );
}
