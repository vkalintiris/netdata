// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls, with tokio's paused clock. The statuses and the order of events are those of netdata
//! v2.13.0-2773-g5e09cda807, asked through its HTTP API and, as a fake parent, over streaming, with a probe
//! plugin behind it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_functions::*;
use tokio::task::yield_now;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

use crate::fixture::*;

const TX: &str = "00000000000000000000000000000001";

/// Starts `slow` as a task and waits until the plugin has the call.
async fn start(s: &Setup, request: Request<'static>) -> tokio::task::JoinHandle<Reply> {
    let (functions, host) = (s.functions.clone(), s.host.clone());
    let task = tokio::spawn(async move { functions.call(&host, request, &()).await });
    yield_now().await;
    task
}

/// Without a deadline of its own the call would hang; the paused clock is at this limit at once.
async fn ends<T>(call: impl Future<Output = T>) -> T {
    let ended = tokio::time::timeout(nd_test::LIMIT, call).await;
    ended.expect("the call has no deadline")
}

#[tokio::test(start_paused = true)]
async fn the_plugin_gets_the_call_and_its_result_is_the_reply() {
    let s = setup();
    let task = start(&s, request("slow a b", 1)).await;
    // C sent: FUNCTION <tx> 2 "slow a b" "0x7ff" "test"
    assert_eq!(
        s.wire.take(),
        [format!("FUNCTION {TX} 2 \"slow a b\" \"0x7ff\" \"test\"\n")]
    );
    assert!(s.remote.result(Uuid::from_u128(1), text("done")));
    assert_eq!(task.await.unwrap(), text("done"));
    assert_eq!(s.functions.running(), 0);
    assert!(s.wire.take().is_empty());
}

#[tokio::test(start_paused = true)]
async fn payload_goes_as_json() {
    let s = setup();
    let payload = b"{\"a\": 1,\n\"b\":[]}";
    let request = Request {
        payload: Some(payload.to_vec()),
        ..request("slow", 1)
    };
    let task = start(&s, request).await;
    assert_eq!(
        s.wire.take(),
        [format!(
            "FUNCTION_PAYLOAD {TX} 2 \"slow\" \"0x7ff\" \"test\" \"application/json\"\n{{\"a\": 1,\n\"b\":[]}}\n\
             FUNCTION_PAYLOAD_END\n"
        )]
    );
    s.remote.result(Uuid::from_u128(1), text("ok"));
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn bad_payloads_do_not_reach_the_plugin() {
    let s = setup();
    for payload in [
        "nojson",
        "{}\nFUNCTION_PAYLOAD_END",
        "{\"a\":\n\"FUNCTION_CANCEL\"}",
        "{\"a\":\"FUNCTION_PAYLOAD_END\"}",
        &"[".repeat(300),
    ] {
        let request = Request {
            payload: Some(payload.into()),
            ..request("slow", 1)
        };
        let reply = s.functions.call(&s.host, request, &()).await;
        assert_eq!(reply.status, 400, "{payload}");
        error(&reply);
    }
    assert!(s.wire.take().is_empty());
    assert!(validate_payload(b"").is_ok());
    assert!(validate_payload(br#"{"a":"[[[\"{"}"#).is_ok());
}

#[tokio::test(start_paused = true)]
async fn times_out_after_the_deadline_and_a_second() {
    let s = setup();
    let begin = Instant::now();
    let task = start(&s, request("slow", 1)).await;
    let reply = ends(task).await.unwrap();
    assert_eq!(reply.status, 504);
    error(&reply);
    assert_eq!(begin.elapsed(), Duration::from_secs(3));
    assert_eq!(s.wire.take()[1], format!("FUNCTION_CANCEL {TX}\n"));
    // the late answer is nobody's
    assert!(!s.remote.result(Uuid::from_u128(1), text("late")));
    assert_eq!(s.functions.running(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_timeout_of_the_request_wins() {
    let s = setup();
    let begin = Instant::now();
    let request = Request {
        timeout_s: 7,
        ..request("slow", 1)
    };
    let reply = ends(s.functions.call(&s.host, request, &())).await;
    assert_eq!((reply.status, begin.elapsed().as_secs()), (504, 8));
    assert!(s.wire.take()[0].starts_with(&format!("FUNCTION {TX} 7 ")));
}

/// C: a call of 2 seconds, asked for progress after 1, still got the result that came 8 seconds after its start.
#[tokio::test(start_paused = true)]
async fn asking_for_progress_extends_the_deadline() {
    let s = setup();
    let begin = Instant::now();
    let task = start(&s, request("slow", 1)).await;
    sleep(Duration::from_secs(1)).await;
    assert!(s.functions.request_progress(Uuid::from_u128(1)));
    assert_eq!(s.wire.take()[1], format!("FUNCTION_PROGRESS {TX}\n"));
    assert_eq!(ends(task).await.unwrap().status, 504);
    // 1 + 10 seconds, and the grace second
    assert_eq!(begin.elapsed(), Duration::from_secs(12));
    assert!(!s.functions.request_progress(Uuid::from_u128(1)));
}

#[derive(Default)]
struct Seen(Mutex<Vec<(u64, u64)>>);

impl Caller for Seen {
    fn progress(&self, done: u64, all: u64) {
        self.0.lock().unwrap().push((done, all));
    }
}

#[tokio::test(start_paused = true)]
async fn progress_reports_reach_the_caller_once() {
    let s = setup();
    let seen = Arc::new(Seen::default());
    let (functions, host, caller) = (s.functions.clone(), s.host.clone(), seen.clone());
    let task =
        tokio::spawn(async move { functions.call(&host, request("slow", 1), &*caller).await });
    yield_now().await;
    let tx = Uuid::from_u128(1);
    assert!(s.remote.progress_report(tx, 1, 5));
    yield_now().await;
    // a zero keeps the earlier number; a report that arrives with the result is not lost
    assert!(s.remote.progress_report(tx, 2, 0));
    s.remote.result(tx, text("done"));
    task.await.unwrap();
    assert_eq!(*seen.0.lock().unwrap(), [(1, 5), (2, 5)]);
    assert!(!s.remote.progress_report(tx, 3, 5));
}

#[tokio::test(start_paused = true)]
async fn a_call_is_cancelled_by_transaction_by_its_caller_and_by_dropping_it() {
    let s = setup();
    let tx = Uuid::from_u128(1);

    let task = start(&s, request("slow", 1)).await;
    assert!(s.functions.cancel(tx));
    let reply = task.await.unwrap();
    assert_eq!(reply.status, 499);
    error(&reply);
    assert_eq!(s.wire.take()[1], format!("FUNCTION_CANCEL {TX}\n"));
    assert!(!s.functions.cancel(tx));

    let token = CancellationToken::new();
    let (functions, host, caller) = (s.functions.clone(), s.host.clone(), token.clone());
    let task =
        tokio::spawn(async move { functions.call(&host, request("slow", 1), &caller).await });
    yield_now().await;
    token.cancel();
    assert_eq!(task.await.unwrap().status, 499);
    assert_eq!(s.wire.take()[1], format!("FUNCTION_CANCEL {TX}\n"));

    let task = start(&s, request("slow", 1)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(s.wire.take()[1], format!("FUNCTION_CANCEL {TX}\n"));
    assert_eq!(s.functions.running(), 0);
}

struct ClosedConnection;

impl Caller for ClosedConnection {
    async fn gone(&self) {
        let start = Instant::now();
        gone_when(move || start.elapsed() > Duration::from_millis(50)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_polled_caller_that_leaves_ends_its_call() {
    let s = setup();
    let reply = s
        .functions
        .call(&s.host, request("slow", 1), &ClosedConnection)
        .await;
    assert_eq!(reply.status, 499);
}

#[tokio::test(start_paused = true)]
async fn a_call_ends_with_the_connection_of_its_plugin() {
    let s = setup();
    let task = start(&s, request("slow", 1)).await;
    s.remote.close();
    // C: 503 "...exited before responding."
    let reply = task.await.unwrap();
    assert_eq!(reply.status, 503);
    error(&reply);
    assert_eq!(s.wire.take().len(), 1, "nothing is sent to a closed peer");

    // C: 503 "...is not currently running.", and the function is not listed
    let reply = s.functions.call(&s.host, request("slow", 2), &()).await;
    assert_eq!(reply.status, 503);
    assert!(s.host.user_functions().is_empty());
    assert!(!s.host.available("slow"));

    // the next connection registers again
    let (remote, _wire) = plugin();
    s.host
        .register(Origin::Plugin, definition("slow", 2), remote);
    assert!(s.host.available("slow"));
}

#[tokio::test(start_paused = true)]
async fn the_functions_of_a_lost_host_come_back_but_not_those_of_a_destroyed_one() {
    let s = setup();
    s.host.retire_all();
    let reply = s.functions.call(&s.host, request("slow", 1), &()).await;
    assert_eq!(reply.status, 503);
    s.host
        .register(Origin::Plugin, definition("slow", 2), s.remote.clone());
    assert!(s.host.available("slow"));
    let task = start(&s, request("slow", 1)).await;
    s.host.close();
    s.remote.result(Uuid::from_u128(1), text("done"));
    assert_eq!(task.await.unwrap(), text("done"));
    let reply = s.functions.call(&s.host, request("slow", 1), &()).await;
    assert_eq!(reply.status, 404);
    assert!(
        !s.host
            .register(Origin::Plugin, definition("slow", 2), s.remote.clone())
    );
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_ends_the_calls_and_refuses_new_ones() {
    let s = setup();
    let task = start(&s, request("slow", 1)).await;
    s.functions.shutdown();
    assert_eq!(task.await.unwrap().status, 503);
    assert_eq!(s.wire.take()[1], format!("FUNCTION_CANCEL {TX}\n"));
    let reply = s.functions.call(&s.host, request("slow", 1), &()).await;
    assert_eq!(reply.status, 503);
    assert!(s.wire.take().is_empty());
}

/// C: 400 "Duplicate transaction." while the first call runs.
#[tokio::test(start_paused = true)]
async fn a_second_call_of_a_running_transaction_is_refused() {
    let s = setup();
    let task = start(&s, request("slow", 1)).await;
    let reply = s.functions.call(&s.host, request("slow", 1), &()).await;
    assert_eq!(reply.status, 400);
    assert_eq!(s.functions.running(), 1);
    assert_eq!(s.wire.take().len(), 1);
    s.remote.result(Uuid::from_u128(1), text("first"));
    assert_eq!(task.await.unwrap(), text("first"));
}

#[tokio::test(start_paused = true)]
async fn what_exceeds_a_limit_is_refused() {
    let functions = Arc::new(Functions::new(Limits {
        calls: 1,
        functions_per_host: 1,
        payload: 4,
        result: 4,
    }));
    let host = functions.host(());
    let (remote, wire) = plugin();
    assert!(host.register(Origin::Plugin, definition("slow", 2), remote.clone()));
    assert!(!host.register(Origin::Plugin, definition("more", 2), remote.clone()));
    assert!(host.register(Origin::Plugin, definition("slow", 3), remote.clone()));

    let too_big = Request {
        payload: Some(b"[1234]".to_vec()),
        ..request("slow", 1)
    };
    assert_eq!(functions.call(&host, too_big, &()).await.status, 413);

    let s = Setup {
        functions,
        host,
        remote,
        wire,
    };
    let task = start(&s, request("slow", 1)).await;
    let reply = s.functions.call(&s.host, request("slow", 2), &()).await;
    assert_eq!(reply.status, 503);
    s.remote.result(Uuid::from_u128(1), text("12345"));
    assert_eq!(task.await.unwrap().status, 413);
}

struct Deaf;

impl Link for Deaf {
    fn send(&self, _message: Vec<u8>) -> bool {
        false
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_that_cannot_be_sent_is_answered_with_an_error() {
    let functions = Functions::default();
    let host = functions.host(());
    host.register(
        Origin::Plugin,
        definition("f", 2),
        Arc::new(Remote::new(Deaf)),
    );
    let reply = functions.call(&host, request("f", 1), &()).await;
    assert_eq!(reply.status, 503);
}

#[tokio::test(start_paused = true)]
async fn a_function_of_the_daemon_has_no_deadline() {
    let functions = Arc::new(Functions::default());
    let host = functions.host(());
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let provider = local(move |call: &Invocation| {
        let _ = held.lock().unwrap().recv();
        text(&call.command)
    });
    host.register(Origin::Daemon, definition("cardinality", 0), provider);
    let call = {
        let (functions, host) = (functions.clone(), host.clone());
        let request = request("cardinality group:by-node", 1);
        tokio::spawn(async move { functions.call(&host, request, &()).await })
    };
    yield_now().await;
    // far past the timeout it was registered with
    tokio::time::advance(Duration::from_secs(3600)).await;
    yield_now().await;
    release.send(()).unwrap();
    assert_eq!(call.await.unwrap(), text("cardinality group:by-node"));
}

#[test]
fn a_truncated_result_is_not_a_success() {
    assert_eq!(text("half").truncated().status, 503);
    assert_eq!(Reply::json(404, "{}").truncated().status, 404);
}

#[tokio::test(start_paused = true)]
async fn the_longest_call_fits_a_protocol_line() {
    let s = setup();
    for filler in [
        &b"\xf5\x80\x80\x80"[..],
        b"\xed\xa0\x80",
        b"x",
        "\u{20ac}".as_bytes(),
    ] {
        let command = [b"slow ", &filler.repeat(8000)[..]].concat();
        let source = filler.repeat(8000);
        let request = Request {
            command: &command,
            source: &source,
            ..request("slow", 1)
        };
        ends(s.functions.call(&s.host, request, &())).await;
    }
    let lines = s.wire.0.lock().unwrap();
    let longest = lines.iter().map(String::len).max().unwrap();
    assert!(
        (8000..nd_plugin_proto::LINE_MAX).contains(&longest),
        "{longest}"
    );
}
