// SPDX-License-Identifier: GPL-3.0-or-later
// Cases of netdata-promql/src/tests/entry.rs at 5e09cda807, for the interface that replaces its C call.
//! The API from a plain request to a status and a body.
use super::query::StoredMetric;
use crate::{Api, Endpoint, Method, Request, Response, Settings, fake::Fake};
use nd_config::Config;
use std::{sync::atomic::Ordering, time::Duration};

fn fake() -> Fake {
    let fake = Fake::start();
    for host in ["guid-1", "guid-2"] {
        let chart = fake.host(host).context("m").instance("i");
        chart.stored_metric("d");
    }
    fake
}

fn api(fake: &Fake) -> Api<crate::fake::FakeAgent, crate::fake::FakeAgent> {
    let settings = Settings::from_config(&Config::new(), false);
    Api::new(fake.agent(), fake.agent(), settings)
}

const COUNT: Request<'static> = Request {
    endpoint: Endpoint::Query,
    method: Method::Get,
    url: b"/api/v1/query?query=count(m)&time=5",
    content_type: b"",
    body: b"",
    host: None,
    tiers: 3,
    timeout: None,
};

fn body(response: &Response) -> &str {
    std::str::from_utf8(&response.body).unwrap()
}

fn assert_count(response: &Response, count: usize) {
    assert_eq!(response.status, 200, "{}", body(response));
    assert_eq!(response.content_type, "application/json");
    let value = format!(r#""value":[5,"{count}"]"#);
    assert!(body(response).contains(&value), "{}", body(response));
}

#[test]
fn a_request_reads_all_hosts_or_one() {
    let fake = fake();
    let api = api(&fake);
    assert_count(&api.handle(&COUNT, None), 2);
    let one = Request {
        host: Some(b"guid-2"),
        ..COUNT
    };
    assert_count(&api.handle(&one, None), 1);
}

#[test]
fn a_post_takes_the_parameters_of_its_form() {
    let fake = fake();
    let request = Request {
        method: Method::Post,
        url: b"/api/v1/query",
        content_type: b"application/x-www-form-urlencoded",
        body: b"query=count(m)&time=5",
        ..COUNT
    };
    assert_count(&api(&fake).handle(&request, None), 2);
}

#[test]
fn a_request_without_time_left_times_out() {
    let fake = fake();
    let request = Request {
        timeout: Some(Duration::ZERO),
        ..COUNT
    };
    let response = api(&fake).handle(&request, None);
    assert_eq!(response.status, 503, "{}", body(&response));
}

#[test]
fn a_cancelled_request_and_one_whose_client_is_gone_answer_499() {
    let fake = fake();
    let api = api(&fake);
    let operation = api.operations().begin(None).unwrap();
    api.operations().cancel(operation.id());
    assert_eq!(api.respond(&operation, &COUNT).status, 499);

    let gone = api.operations().begin(Some(Box::new(|| true))).unwrap();
    let there = api.operations().begin(Some(Box::new(|| false))).unwrap();
    api.operations().tick();
    assert_eq!(api.respond(&gone, &COUNT).status, 499);
    assert_count(&api.respond(&there, &COUNT), 2);
}

#[test]
fn shutdown_ends_the_running_requests_and_refuses_new_ones() {
    let fake = fake();
    let api = api(&fake);
    let operation = api.operations().begin(None).unwrap();
    assert!(!api.operations().shutdown(Duration::from_millis(1)));
    assert_eq!(api.respond(&operation, &COUNT).status, 499);
    drop(operation);
    assert!(api.operations().shutdown(Duration::ZERO));
    let response = api.handle(&COUNT, None);
    assert_eq!(response.status, 499);
    assert!(body(&response).contains("query cancelled"));
}

/// A panic of the engine or of the data becomes an error answer.
#[test]
fn a_panic_is_an_internal_error() {
    let fake = fake();
    let api = api(&fake);
    let hit = std::rc::Rc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = hit.clone();
    fake.before("nd_agent_instance_next", 1, move || {
        seen.store(true, Ordering::Relaxed);
        panic!("a fault in the data");
    });
    let response = api.handle(&COUNT, None);
    assert!(hit.load(Ordering::Relaxed));
    assert_eq!(response.status, 500, "{}", body(&response));
    assert_count(&api.handle(&COUNT, None), 2);
}
