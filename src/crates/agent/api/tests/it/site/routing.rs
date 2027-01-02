// SPDX-License-Identifier: GPL-3.0-or-later
//! Who gets to a handler, on which threads, and what a request brings with it.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_api::endpoints::*;
use nd_api::*;
use nd_http::route::ApiVersion;
use nd_http::{Acl, CloudScope, Lane, Request, Response, Transport};
use serde_json::Value;

use super::{CHILD, Fixture, cloud_user};
use crate::support::{self, Nodes, anonymous};

#[test]
fn access_is_checked_before_the_handler() {
    let site = Fixture::new();
    let mut req = anonymous("/api/v1/manage/health");
    req.acl = Acl::DASHBOARD;
    assert_eq!(site.send(&req).0, 451);
    // the lists do not matter to the open ones
    req.path = "/api/v3/me".into();
    req.acl = Acl::NONE;
    assert_eq!(site.send(&req).0, 200);

    let mut req = anonymous("/api/v3/weights");
    req.auth.access = access::NONE;
    // who is not signed in is told to, who is may not
    assert_eq!(site.send(&req).0, 412);
    req.auth.access = access::SIGNED_ID;
    assert_eq!(site.send(&req).0, 403);
}

#[test]
fn unserved_and_unknown_paths_are_not_found() {
    let site = Fixture::new();
    assert!(site.site.router.missing().any(|e| e == Endpoint::Info));
    let (code, body) = site.get("/api/v3/info");
    assert_eq!(
        (code, body.as_str()),
        (404, "Unsupported API command: info")
    );
    let (code, body) = site.get("/api/v3/<script>");
    assert_eq!(
        (code, body.as_str()),
        (404, "Unsupported API command: &lt;script&gt;")
    );
    assert_eq!(site.get("/api/v3/me/../../etc/passwd").0, 400);
    assert_eq!(site.get("/host/..%2f..%2fetc/api/v3/me").0, 404);
}

#[test]
fn cloud_brings_its_own_deadline_and_cancellation() {
    let site = Fixture::new();
    let mut req = anonymous("/host/child/api/v3/weights");
    req.client.transport = Transport::Cloud;
    let ask = |control: Control<'_>| {
        let mut resp = Response::default();
        site.site.serve_cloud(&req, control, &mut resp);
        resp.code
    };
    let deadline = Some(Instant::now() + Duration::from_millis(5));
    assert_eq!(
        ask(Control {
            deadline,
            gone: None
        }),
        504
    );
    let calls = Mutex::new(0);
    let gone = || {
        *calls.lock().unwrap() += 1;
        *calls.lock().unwrap() > 3
    };
    assert_eq!(
        ask(Control {
            deadline: None,
            gone: Some(&gone)
        }),
        499
    );
}

/// What MCP does: a typed request, without a URL.
#[test]
fn a_typed_request_needs_no_http() {
    let site = Fixture::new();
    let auth = cloud_user();
    let http = Request::default();
    let mut caller = Caller::new(
        ApiVersion::V3,
        site.nodes.localhost(),
        &http,
        Control::default(),
        1,
    );
    caller.auth = &auth;
    let rule = &of(ApiVersion::V3, Endpoint::StreamInfo).unwrap().rule;
    authorize(rule, caller.acl, caller.auth).unwrap();
    let endpoint = StreamInfo {
        hosts: site.nodes.clone(),
        streams: site.world.clone(),
    };
    let reply = endpoint.run(&caller, &Some(CHILD.to_string())).unwrap();
    let json: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(json["ingest_status"], "archived");
}

#[test]
fn a_parameter_has_a_limited_number_of_words() {
    let site = Fixture::new();
    let words = |n: usize, separator: &str| {
        let list = vec!["a"; n].join(separator);
        site.get(&format!("/api/v3/settings?file=default&x={list}"))
            .0
    };
    for separator in ["|", ",", " "] {
        assert_eq!(words(10_000, separator), 200);
        assert_eq!(words(10_001, separator), 400);
    }
}

#[test]
fn requests_that_wait_or_grow_are_heavy() {
    let site = Fixture::new();
    let lane = |path: &str| site.site.lane(&anonymous(path));
    for light in [
        "/api/v3/me",
        "/api/v1/info",
        "/host/child/api/v3/info",
        "/v3/api/v1/function",
        "/api/v3/nonexistent",
        "/index.html",
        "/netdata.conf",
    ] {
        assert_eq!(lane(light), Lane::Light, "{light}");
    }
    for heavy in [
        "/api/v3/data",
        "/api/v3/q",
        "/node/x/api/v1/allmetrics",
        "/api/v1/label/x/values",
        "/api/v2/claim",
        "/mcp",
        "/host/child/sse",
    ] {
        assert_eq!(lane(heavy), Lane::Heavy, "{heavy}");
    }
}

/// Answers every endpoint, so that only the access lists can refuse.
struct Allowed;

impl Handler for Allowed {
    fn handle(&self, _: &Call<'_>) -> Result<Reply, ApiError> {
        Ok(Reply::json("{}"))
    }
}

/// What the connection to Cloud does with a request: a signed in user, on a port with the features of the scope.
struct Cloud(Arc<Site>);

impl nd_http::Handler for Cloud {
    fn handle(&self, req: &Request, resp: &mut Response) {
        let mut req = req.clone();
        req.auth = cloud_user();
        req.auth.access = nd_http::access::ALL;
        self.0.serve_cloud(&req, Control::default(), resp);
    }
}

#[test]
fn cloud_with_a_license_manager_gets_nodes_and_nothing_else() {
    let router = Endpoint::ALL
        .into_iter()
        .fold(Router::new(), |router, endpoint| {
            router.on(endpoint, Allowed)
        });
    let site = Arc::new(support::site(Nodes(vec![Arc::default()]), router));
    let code = |path: &str, scope| {
        let raw = format!("GET {path} HTTP/1.1\r\n\r\n");
        let cloud = Cloud(site.clone());
        nd_http::execute_cloud(raw.as_bytes(), &cloud, &Default::default(), None, scope).code
    };
    for path in [
        "/api/v3/data",
        "/api/v1/data?chart=system.cpu",
        "/api/v3/weights",
        "/api/v3/contexts",
        "/api/v1/allmetrics",
        "/api/v1/query?query=1",
        "/api/v3/function?function=fx-table",
        "/api/v3/functions",
        "/api/v3/config?action=tree",
        "/api/v3/alerts",
        "/api/v1/alarms",
        "/api/v3/alert_transitions",
    ] {
        assert_eq!(code(path, CloudScope::Full), 200, "{path}");
        assert_eq!(code(path, CloudScope::LicenseManager), 451, "{path}");
    }
    for path in ["/api/v3/nodes", "/api/v3/node_instances", "/api/v3/me"] {
        assert_eq!(code(path, CloudScope::LicenseManager), 200, "{path}");
    }
}
