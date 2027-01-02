// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a description stops: at its time limit, when the client leaves, at too many words.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::{Algorithm, ChartType};
use nd_http::{Request, Response, StaticFiles};
use nd_model::{ChartSpec, DimensionSpec};

use super::recorded::like_c;
use super::{Fixture, add_host, fixture, guid, model, request, seconds_now, store};

#[test]
fn a_request_stops_at_its_time_limit_and_when_the_client_leaves() {
    let f = like_c();
    let host = Arc::new(Host {
        machine_guid: guid("agent"),
        node_id: None,
        hostname: "agent".into(),
        local: true,
    });
    let describe = Describe {
        what: What::Contexts,
        view: f.view.clone(),
    };
    let request = DescribeRequest::new(What::Contexts);
    let req = Request::default();
    let late = Control {
        deadline: Some(Instant::now()),
        gone: None,
    };
    let gone = || true;
    let left = Control {
        deadline: None,
        gone: Some(&gone),
    };
    for (control, code, text) in [
        (late, 504, "query timeout"),
        (left, 499, "query interrupted"),
    ] {
        let caller = Caller::new(
            nd_http::route::ApiVersion::V3,
            host.clone(),
            &req,
            control,
            seconds_now(),
        );
        let error = describe.run(&caller, &request).unwrap_err();
        assert_eq!(error, ApiError::new(code, text));
    }
}

/// A context with many instances is long work too.
#[test]
fn a_single_context_ends_when_the_client_leaves() {
    let (hosts, contexts) = model();
    let agent = add_host(&hosts, "agent", guid("agent"), 8);
    let now = seconds_now();
    for n in 0..300 {
        let id = format!("c{n}");
        let spec = ChartSpec {
            type_id: "many",
            id: &id,
            name: &id,
            title: "t",
            units: "u",
            family: "f",
            context: "many.ctx",
            plugin: "fix.plugin",
            module: "m",
            priority: 1,
            update_every: 1,
            chart_type: ChartType::Line,
            obsolete: false,
            hidden: false,
            store_first: false,
        };
        let chart = agent.define_chart(&spec, now).unwrap();
        let spec = DimensionSpec {
            id: "d",
            name: "d",
            algorithm: Algorithm::Absolute,
            multiplier: 1,
            divisor: 1,
            hidden: false,
            ignore_resets: false,
            float: false,
            obsolete: false,
        };
        let dimension = chart.define_dimension(&spec, now).unwrap();
        store(&chart, &[dimension], now, 2, 0);
    }
    contexts.tick(now, nd_contexts::Cloud::Unclaimed);
    while contexts.work() {}
    let f = fixture(hosts, contexts);
    for (url, at_least) in [
        ("/api/v1/context?context=many.ctx&options=instances", 5),
        ("/api/v1/charts", 5),
    ] {
        let run = |last: usize| {
            let looks = AtomicUsize::new(0);
            let gone = || looks.fetch_add(1, Ordering::Relaxed) + 1 >= last;
            let control = Control {
                deadline: None,
                gone: Some(&gone),
            };
            let mut resp = Response::default();
            f.site.serve_cloud(&request(url), control, &mut resp);
            (resp.code, looks.into_inner())
        };
        let (_, looks) = run(usize::MAX);
        assert!(looks >= at_least, "{url}: {looks}");
        // the last time it is looked at, too
        assert_eq!(run(looks), (499, looks), "{url}");
    }
}

#[test]
fn a_search_has_a_limited_number_of_words() {
    let f = fixture_of_one();
    let ask = |words: usize| {
        let url = format!("/api/v3/q?q={}", vec!["zz"; words].join("|"));
        f.get(&url).0
    };
    assert_eq!((ask(256), ask(257)), (200, 400));
}

fn fixture_of_one() -> Fixture {
    let (hosts, contexts) = model();
    add_host(&hosts, "agent", guid("agent"), 8);
    fixture(hosts, contexts)
}

#[test]
fn a_timeout_counts_from_the_arrival() {
    use std::io::{Read, Write};
    use std::time::Duration;

    /// Lets every request wait, as others in the queue do.
    struct Queue(Fixture);

    impl nd_http::Handler for Queue {
        fn handle(&self, req: &Request, resp: &mut Response) {
            std::thread::sleep(Duration::from_millis(1100));
            let files = StaticFiles::new("/nonexistent");
            self.0.site.serve(&files, req, resp);
        }
    }

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = nd_http::Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        ..nd_http::Config::default()
    };
    let guard = runtime.enter();
    let server = nd_http::Server::bind(config, Arc::new(Queue(like_c()))).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(guard);
    for (path, code) in [
        ("/api/v3/contexts?timeout=1000", 504),
        ("/api/v3/contexts?timeout=60000", 200),
        ("/api/v3/contexts", 200),
    ] {
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {code} ")),
            "{path}: {reply}"
        );
    }
    stop.send(()).unwrap();
    runtime.block_on(served).unwrap();
}
