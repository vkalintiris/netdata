// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests that Netdata Cloud relays. The host selection table is that of `web_client-unittest.c`.

use std::sync::{Arc, Mutex};

use nd_http::{
    Acl, Bearer, CloudScope, Config, Handler, Request, Response, Server, StaticFiles, execute_cloud,
};

use crate::client::{exchange, get, split};
use crate::site::{App, start};

#[test]
fn host_selection() {
    let server = start(|_| {});
    let app = App {
        files: StaticFiles::new(server.dir.path()),
        protected: false,
        log: Arc::default(),
        records: Arc::default(),
    };
    // like the C unit test, which calls the API dispatch: the last component is no endpoint
    for (path, code) in [
        ("/host/localhost/x", 404),
        ("/node/localhost/x", 404),
        ("/host/localhost/host/localhost/x", 404),
        ("/node/localhost/node/localhost/x", 404),
        ("/host/localhost/node/localhost/x", 404),
        ("/host/localhost/host/localhost/host/localhost/x", 400),
        ("/node/localhost/node/localhost/node/localhost/x", 400),
        ("/host/localhost/node/localhost/host/localhost/x", 400),
        ("/host/child/host/localhost/x", 400),
    ] {
        let raw = format!("GET {path} HTTP/1.1\r\n\r\n");
        let reply = execute_cloud(
            raw.as_bytes(),
            &app,
            &Default::default(),
            None,
            CloudScope::Full,
        );
        assert_eq!(reply.code, code, "{path}");
        let body = split(&reply.data).1;
        assert_eq!(
            body == b"Nesting of hosts is not allowed.",
            code == 400,
            "{path}"
        );
    }
    let (header, _) = get(server.tcp, "/host/child");
    assert!(header.contains("Location: ./child/\r\n"));
}

#[test]
fn cloud_requests() {
    let server = start(|_| {});
    let records = Arc::new(Mutex::new(Vec::new()));
    let app = App {
        files: StaticFiles::new(server.dir.path()),
        protected: false,
        log: Arc::default(),
        records: records.clone(),
    };
    let run = |raw: &[u8]| {
        let gzip = Some(Default::default());
        execute_cloud(raw, &app, &Default::default(), gzip, CloudScope::Full)
    };
    let reply = run(b"GET /host/child/api/v2/data?a HTTP/1.1\r\n\r\n");
    assert_eq!(reply.code, 200);
    assert_eq!(split(&reply.data).1, b"child V2 Some(\"data\") ?a ");
    let reply = run(b"GET /index.html HTTP/1.1\r\n\r\n");
    assert_eq!(
        (reply.code, split(&reply.data).1),
        (404, &b"Unknown API endpoint."[..])
    );
    let reply = run(b"GET /api/v1/big HTTP/1.1\r\nAccept-Encoding: gzip\r\n\r\n");
    let (header, body) = split(&reply.data);
    assert!(header.contains(&format!(
        "Content-Encoding: gzip\r\nContent-Length: {}\r\n",
        body.len()
    )));
    // every request is reported, with the sizes C logs
    let sent = body.len();
    let wire = reply.data.len();
    let mut logged = records.lock().unwrap().clone();
    assert_eq!(logged.len(), 3);
    assert_eq!(
        logged.pop(),
        Some(("/api/v1/big".into(), 200, 200_000, sent, wire))
    );

    assert_eq!(run(b"BAD").code, 400);
    assert!(run(b"BAD").data.is_empty());
    // no target was seen in these
    assert_eq!(records.lock().unwrap().len(), 3);
    run(b"GET /%zz HTTP/1.1\r\n\r\n");
    assert_eq!(records.lock().unwrap()[3].1, 400);
}

#[test]
fn what_cloud_may_reach_depends_on_the_scope() {
    let seen = Arc::new(Mutex::new(Acl::NONE));
    let inside = seen.clone();
    let handler = move |req: &Request, resp: &mut Response| {
        *inside.lock().unwrap() = req.acl;
        resp.code = 200;
    };
    for (scope, acl) in [
        (CloudScope::Full, Acl::ACLK | Acl::ALL_FEATURES),
        (CloudScope::LicenseManager, Acl::ACLK | Acl::NODES),
    ] {
        let raw = b"GET /api/v3/data HTTP/1.1\r\n\r\n";
        execute_cloud(raw, &handler, &Default::default(), None, scope);
        assert_eq!(*seen.lock().unwrap(), acl, "{scope:?}");
    }
}

/// Accepts one token, and notes what each request says of it.
struct Tokens(Arc<Mutex<Option<String>>>);

impl Handler for Tokens {
    fn handle(&self, req: &Request, resp: &mut Response) {
        *self.0.lock().unwrap() = req.verified_bearer.clone();
        resp.code = 200;
    }
    fn bearer(&self, token: &str) -> Bearer {
        if token == "good" {
            Bearer::Identity(Default::default())
        } else {
            Bearer::Unknown
        }
    }
}

#[test]
fn only_an_accepted_bearer_token_is_shown() {
    let seen = Arc::new(Mutex::new(None));
    let handler = Tokens(seen.clone());
    let cases = [
        ("Authorization: Bearer good", Some("good")),
        ("X-Netdata-Auth: Bearer good", Some("good")),
        ("Authorization: Bearer bad", None),
        ("Authorization: Basic good", None),
        ("X-Auth-Token: good", None),
    ];
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let guard = runtime.enter();
    let config = Config {
        bind_to: "127.0.0.1:0".into(),
        ..Config::default()
    };
    let server = Server::bind(config, Arc::new(Tokens(seen.clone()))).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let serving = runtime.spawn(server.run(std::future::pending()));
    drop(guard);
    for (header, token) in cases {
        *seen.lock().unwrap() = None;
        let raw = format!("GET /api/v3/me HTTP/1.1\r\n{header}\r\n\r\n");
        // a request from Cloud identifies by its own headers only
        execute_cloud(
            raw.as_bytes(),
            &handler,
            &Default::default(),
            None,
            CloudScope::Full,
        );
        assert_eq!(*seen.lock().unwrap(), None, "{header}");
        exchange(address, raw.as_bytes());
        assert_eq!(seen.lock().unwrap().as_deref(), token, "{header}");
    }
    serving.abort();
}
