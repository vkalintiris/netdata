// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls of functions: what a plugin gets, what is refused, what ends them, and what lists them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_api::*;
use nd_http::{ContentType, Request, Response, StaticFiles};
use serde_json::{Value, json};

use super::{Fixture, SIGN_IN, refusal};
use crate::support::{AGENT, anonymous};

#[test]
fn a_function_gets_the_command_the_payload_and_who_asks() {
    let site = Fixture::new();
    // the requests of the skills: a POST with the parameters in the body, and arguments in the name
    let (code, body) = site.admin("/api/v3/function?function=fx-table", r#"{"info":true}"#);
    assert_eq!(code, 200);
    assert_eq!(body["command"], "fx-table");
    assert_eq!(body["payload"], r#"{"info":true}"#);
    assert_eq!(
        body["source"],
        "method=api-bearer,role=admin,permissions=0x7ff,user=tester,\
         account=00000000000000000000000000000009,ip=127.0.0.1"
    );
    let (code, body) =
        site.get("/api/v1/function?function=fx-table info after:-600&timeout=120000&last=200");
    assert_eq!(code, 200);
    assert_eq!(body["command"], "fx-table info after:-600");
    assert_eq!(body["payload"], Value::Null);
    assert_eq!(body["source"], "method=none,role=any,permissions=0x8");
    // a node can be named in the path
    let url = format!("/host/{AGENT}/api/v3/function?function=fx-table");
    assert_eq!(site.get(&url).0, 200);
}

#[test]
fn refusals_of_functions_are_those_of_c() {
    let site = Fixture::new();
    let none = "No function given to execute.";
    assert_eq!(site.get("/api/v3/function"), refusal(400, none));
    assert_eq!(site.get("/api/v3/function?function="), refusal(400, none));
    assert_eq!(
        site.get("/api/v1/function?function=nope"),
        refusal(
            404,
            "This feature is not available on this host at this time."
        )
    );
    assert_eq!(
        site.get("/api/v3/function?function=fx-admin"),
        refusal(412, SIGN_IN)
    );
    let hidden = "This feature is not available via this API.";
    assert_eq!(
        site.get("/api/v3/function?function=__fx-hidden"),
        refusal(412, hidden)
    );
    assert_eq!(
        site.admin("/api/v3/function?function=__fx-hidden", ""),
        refusal(403, hidden)
    );
    // the second would end the message to a plugin early; the text of the parser is another than in C
    for payload in ["not json", "{\"a\":1}\nFUNCTION_PAYLOAD_END"] {
        let (code, body) = site.admin("/api/v3/function?function=fx-table", payload);
        assert_eq!(code, 400, "{payload}");
        assert!(
            body["errorMessage"]
                .as_str()
                .unwrap()
                .starts_with("invalid JSON: ")
        );
    }
    let resp = site.send(&anonymous("/api/v3/function?function=nope"));
    assert!(!resp.cacheable);
}

#[test]
fn a_call_ends_with_its_timeout_or_when_the_client_goes() {
    let site = Fixture::new();
    let url = "/api/v3/function?function=fx-slow&timeout=1";
    let started = Instant::now();
    assert_eq!(
        site.get(url),
        refusal(
            504,
            "Timeout while waiting for a response from the plugin that serves this features"
        )
    );
    assert!(started.elapsed() >= Duration::from_secs(1));

    let req = anonymous("/api/v3/function?function=fx-slow");
    let id = req.transaction;
    let started = Instant::now();
    let gone = move || Instant::now() > started + Duration::from_millis(100);
    let control = Control {
        deadline: None,
        gone: Some(&gone),
    };
    let mut resp = Response::default();
    site.site.serve_cloud(&req, control, &mut resp);
    assert_eq!(resp.code, 499);
    assert_eq!(site.functions.running(), 0);
    // the progress of the plugin is that of the request
    let seen = site.transactions.get(id).unwrap();
    assert_eq!((seen.done, seen.all), (3, 4));
    assert!(site.silent.cancelled.get().is_some());

    // a deadline of Cloud is not a client that left
    let control = Control {
        deadline: Some(Instant::now() + Duration::from_millis(30)),
        gone: None,
    };
    let mut resp = Response::default();
    let req = anonymous("/api/v3/function?function=fx-slow");
    site.site.serve_cloud(&req, control, &mut resp);
    assert_eq!(resp.code, 504);
}

#[test]
fn a_page_of_a_plugin_is_kept_apart() {
    let site = Fixture::new();
    let resp = site.send(&anonymous("/api/v3/function?function=fx-page"));
    assert_eq!((resp.code, resp.content_type), (200, ContentType::Html));
    assert!(resp.headers.contains("Content-Security-Policy: sandbox"));
}

#[test]
fn functions_v1_lists_what_users_may_see() {
    let site = Fixture::new();
    let (code, body) = site.get("/api/v1/functions");
    assert_eq!(code, 200);
    let names: Vec<&String> = body["functions"].as_object().unwrap().keys().collect();
    assert_eq!(
        names,
        [
            "fx-admin",
            "fx-page",
            "fx-slow",
            "fx-table",
            "netdata-api-calls"
        ]
    );
    let calls = &body["functions"]["netdata-api-calls"];
    assert_eq!(calls["priority"], 101);
    assert_eq!(
        calls["access"],
        json!(["signed-in", "same-space", "sensitive-data"])
    );
    assert_eq!(calls["options"], json!(["GLOBAL"]));
}

#[test]
fn the_api_calls_are_a_table() {
    let site = Fixture::new();
    site.get("/api/v3/function?function=nope");
    let (code, body) = site.admin("/api/v3/function?function=netdata-api-calls", "");
    assert_eq!(code, 200);
    for (member, value) in [
        ("hostname", json!("fxhost")),
        ("status", json!(200)),
        ("type", json!("table")),
        ("update_every", json!(1)),
        ("has_history", json!(false)),
        ("default_sort_column", json!("Started")),
    ] {
        assert_eq!(body[member], value, "{member}");
    }
    let rows = body["data"].as_array().unwrap();
    let of = |url: &str| rows.iter().find(|row| row[3] == url).unwrap();
    let done = of("/api/v3/function?function=nope");
    assert_eq!(done[5], "finished");
    assert_eq!(done[6], "100.00 %");
    assert_eq!(done[8], 404);
    assert_eq!(done[11], json!({"severity": "warning"}));
    let running = of("/api/v3/function?function=netdata-api-calls");
    assert_eq!(
        (&running[5], &running[8]),
        (&json!("in-progress"), &Value::Null)
    );
    // the columns, as C writes them
    let columns = body["columns"].as_object().unwrap();
    assert_eq!(columns.len(), 12);
    assert_eq!(columns["Transaction"]["unique_key"], true);
    assert_eq!(columns["Duration"]["units"], "ms");
    assert_eq!(columns["Size"]["visible"], false);
    assert_eq!(columns["rowOptions"]["visualization"], "rowOptions");
    assert_eq!(columns["rowOptions"]["dummy"], true);
}

struct Web(Arc<Site>);

impl nd_http::Handler for Web {
    fn lane(&self, req: &Request) -> nd_http::Lane {
        self.0.lane(req)
    }

    fn handle(&self, req: &Request, resp: &mut Response) {
        self.0.serve(&StaticFiles::new("/nonexistent"), req, resp);
    }
}

/// Behind the web server a function that hangs takes neither a thread nor, once the client leaves, anything else.
#[test]
fn functions_that_hang_hold_no_thread() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let site = Fixture::new();
    let config = nd_http::Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        ..nd_http::Config::default()
    };
    let guard = site.runtime.enter();
    let server = nd_http::Server::bind(config, Arc::new(Web(site.site.clone()))).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = site.runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(guard);

    let ask = |function: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(nd_test::LIMIT)).unwrap();
        // the plugin would have a lifetime
        let query = format!("function={function}&timeout=4000000000");
        write!(stream, "GET /api/v3/function?{query} HTTP/1.1\r\n\r\n").unwrap();
        stream
    };
    let running = |n: usize| {
        nd_test::wait_until("the calls", || site.functions.running() == n);
    };
    let hanging: Vec<_> = (0..50).map(|_| ask("fx-slow")).collect();
    running(50);
    let mut reply = String::new();
    ask("fx-table").read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert!(reply.contains("fx-table"));

    let slow = |t: &Transaction| t.query.contains("fx-slow");
    assert!(
        site.transactions
            .list()
            .iter()
            .filter(|t| slow(t))
            .all(|t| t.finished.is_none())
    );
    drop(hanging);
    running(0);
    let ended = site.transactions.list();
    let codes = ended
        .iter()
        .filter(|t| slow(t))
        .map(|t| t.finished.unwrap().code);
    assert!(codes.eq([499; 50]));
    stop.send(()).unwrap();
    site.runtime.block_on(served).unwrap();
}

/// Who runs a function asks for more time than any plugin may have.
#[test]
fn a_timeout_has_an_upper_limit() {
    let site = Fixture::new();
    let seen = site.silent.clone();
    let req = anonymous("/api/v3/function?function=fx-slow&timeout=4000000000");
    let started = Instant::now();
    let gone = || started.elapsed() > Duration::from_millis(50);
    let control = Control {
        deadline: None,
        gone: Some(&gone),
    };
    site.site
        .serve_cloud(&req, control, &mut Response::default());
    assert_eq!(seen.timeout_s.get(), Some(&3600));
}
