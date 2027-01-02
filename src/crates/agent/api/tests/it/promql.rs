// SPDX-License-Identifier: GPL-3.0-or-later
//! The Prometheus API over a fake database.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_api::endpoints::*;
use nd_api::*;
use nd_http::route::ApiVersion;
use nd_http::{ContentType, Method, Request};
use nd_promql::fake::{Fake, FakeAgent};
use serde_json::{Value, json};

use crate::support::{AGENT, agent, anonymous};

type Api = nd_promql::Api<FakeAgent, FakeAgent>;

/// The fake belongs to its thread, so the handlers are asked directly, and not through a site. The endpoint takes an
/// `Arc`, as the daemon shares one.
#[allow(clippy::arc_with_non_send_sync)]
fn promql() -> (Fake, Arc<Api>) {
    let fake = Fake::start();
    let chart = fake
        .host(&AGENT.to_string())
        .context("system.cpu")
        .instance("cpu0");
    chart
        .metric("user")
        .set_samples(&[(100, Some(1.0)), (101, Some(2.0))]);
    let settings = nd_promql::Settings {
        lookback_ms: 300_000,
        subquery_step_ms: 60_000,
        experimental_functions: false,
        binary_fill_modifiers: false,
        extended_range_selectors: false,
        start_timestamps: false,
        delayed_name_removal: false,
        pin_window_pages: false,
    };
    let api = Arc::new(nd_promql::Api::new(fake.agent(), fake.agent(), settings));
    (fake, api)
}

fn prometheus(api: &Arc<Api>, req: &Request, control: Control<'_>) -> Result<Reply, ApiError> {
    let path = req.path.strip_prefix("/api/v1/").unwrap();
    let (route, subpath) = find(ApiVersion::V1, path).unwrap();
    authorize(&route.rule, req.acl, &req.auth)?;
    let command = path.split('/').next().unwrap();
    let (_, command) = nd_promql::ROUTES
        .into_iter()
        .find(|(name, _)| *name == command)
        .unwrap();
    let call = Call {
        caller: Caller::new(ApiVersion::V1, agent(), req, control, 1000),
        params: Params::new(&req.query),
        subpath: subpath.unwrap_or_default(),
        request: req,
    };
    Promql::new(command, api.clone(), 1).answer(&call)
}

#[test]
fn every_command_of_prometheus_answers_a_get_and_a_form() {
    let (_fake, api) = promql();
    let ask = |req: &Request| {
        let reply = prometheus(&api, req, Control::default()).unwrap();
        assert_eq!(reply.content_type, ContentType::Json);
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        (reply.code, body)
    };
    for url in [
        "/api/v1/query?query=1&time=100",
        "/api/v1/query_range?query=1&start=100&end=101&step=1",
        "/api/v1/labels",
        "/api/v1/label/__name__/values",
        "/api/v1/series?match[]=up",
        "/api/v1/metadata",
    ] {
        let (code, body) = ask(&anonymous(url));
        assert_eq!(
            (code, &body["status"]),
            (200, &json!("success")),
            "{url}: {body}"
        );
    }
    // a form, which is what Grafana sends
    let mut req = anonymous("/api/v1/query");
    req.method = Method::Post;
    req.content_type = b"application/x-www-form-urlencoded".to_vec();
    req.body = b"query=1%2B1&time=100".to_vec();
    let (code, body) = ask(&req);
    assert_eq!(
        (code, &body["data"]["result"][1]),
        (200, &json!("2")),
        "{body}"
    );

    let (code, body) = ask(&anonymous("/api/v1/query?query=("));
    assert_eq!((code, &body["errorType"]), (400, &json!("bad_data")));

    // without the permission for anonymous data
    let mut req = anonymous("/api/v1/labels");
    req.auth.access = access::NONE;
    assert!(matches!(
        prometheus(&api, &req, Control::default()),
        Err(ApiError::NotPermitted { .. })
    ));
}

#[test]
fn a_prometheus_query_stops_for_a_client_that_left() {
    let (_fake, api) = promql();
    // work of many seconds, as no shortcut is known for a quantile: the client is looked for while it runs, not within
    // the first moments
    let req = anonymous(
        "/api/v1/query_range?query=quantile_over_time(0.5,vector(1)[6h:1s])&start=1&end=10000&step=1",
    );
    let gone = || true;
    let control = Control {
        deadline: Some(Instant::now() + Duration::from_secs(30)),
        gone: Some(&gone),
    };
    let reply = prometheus(&api, &req, control).unwrap();
    assert_eq!(reply.code, 499);
}
