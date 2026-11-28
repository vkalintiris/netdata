//! Calls through the manager, tests 58 to 64: repeats, one outcome per node,
//! and what a handler is given. Engines in one process over loopback TCP, as
//! in the relay tests. Every `Echo` and `Fail` handler that starts leaves its
//! request id in the lab service, so a test counts the runs of a handler and
//! compares the ids it saw; every refusal, error or call that is not
//! repeated is checked against a call in the same test that is served.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tonic::codegen::http;

use super::link::{LabClient, pair};
use super::manager::until;
use super::relay::{A_GUID, B_GUID, C_GUID, Engine, chain, reaches, strangers};
use super::services::{NOT_A_CHILD, NOT_THE_PARENT, lab_for};
use super::*;
use crate::lab::pb;

const E1_GUID: &str = "00000000-0000-4000-8000-0000000000e1";
const E2_GUID: &str = "00000000-0000-4000-8000-0000000000e2";
const E3_GUID: &str = "00000000-0000-4000-8000-0000000000e3";
const E4_GUID: &str = "00000000-0000-4000-8000-0000000000e4";
const UNKNOWN_GUID: &str = "00000000-0000-4000-8000-000000000098";

const MISSING_METHOD: &str = "/netdata.engine.lab.v1.Lab/Missing";

/// An echo on `channel`, whose handler waits `delay_ms` before it answers.
async fn echo(channel: LinkChannel, delay_ms: u32) -> Result<pb::EchoReply, tonic::Status> {
    let request = pb::EchoRequest {
        payload: b"x".to_vec().into(),
        delay_ms,
    };
    let reply = LabClient::new(channel).echo(request).await?;
    Ok(reply.into_inner())
}

/// A `Fail` on `channel`: the handler answers `INVALID_ARGUMENT`.
async fn fail(channel: LinkChannel) -> Result<pb::FailReply, tonic::Status> {
    let request = pb::FailRequest {
        code: tonic::Code::InvalidArgument as u32,
        message: "asked to fail".into(),
    };
    let reply = LabClient::new(channel).fail(request).await?;
    Ok(reply.into_inner())
}

/// An echo to a method the lab service does not have.
async fn missing(channel: LinkChannel) -> Result<pb::EchoReply, tonic::Status> {
    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.unwrap();

    let request = tonic::Request::new(pb::EchoRequest {
        payload: b"x".to_vec().into(),
        delay_ms: 1,
    });
    let path = http::uri::PathAndQuery::from_static(MISSING_METHOD);
    let reply = grpc
        .unary(request, path, tonic_prost::ProstCodec::default())
        .await?;
    Ok(reply.into_inner())
}

/// The ids of a lab's handlers, as text, to compare with a reply's.
fn ids(lab: &crate::lab::LabService) -> Vec<String> {
    let mut ids = Vec::new();
    for id in lab.request_ids() {
        ids.push(id.to_string());
    }
    ids
}

// Test 58. A has no route to C when its call starts; the route appears 300 ms
// later and the call is served, long before its time is used, and C's
// handler runs once. A call to a node whose route never appears ends
// `Unreachable` when its time is used.
#[tokio::test]
async fn a_call_waits_for_a_route_while_its_time_lasts() {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&a).await;
    c.dial(&b).await;
    b.route(C_GUID, C_GUID);

    let started = Instant::now();
    let call = {
        let manager = a.manager.clone();
        tokio::spawn(async move {
            let within = Duration::from_secs(3);
            manager
                .call(C_GUID, within, Repeat::NotDelivered, |channel| {
                    echo(channel, 1)
                })
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ids(&c.lab).is_empty(), "C was reached without a route");
    a.route(C_GUID, B_GUID);

    let reply = call.await.unwrap().unwrap();
    let elapsed = started.elapsed();
    assert!(reply.caller.unwrap().passed);
    assert_eq!(ids(&c.lab), vec![reply.request_id]);
    assert!(
        elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(2),
        "{elapsed:?}"
    );

    let started = Instant::now();
    let within = Duration::from_millis(500);
    let outcome = a
        .manager
        .call(UNKNOWN_GUID, within, Repeat::NotDelivered, |channel| {
            echo(channel, 1)
        })
        .await;
    let elapsed = started.elapsed();
    assert!(
        matches!(outcome, Err(CallError::Unreachable)),
        "{outcome:?}"
    );
    assert!(
        elapsed >= within && elapsed < within + Duration::from_millis(400),
        "{elapsed:?}"
    );

    for engine in [a, b, c] {
        engine.stop().await;
    }
}

/// A, the parent, calls its child B with `repeat`; B's handler takes 400 ms.
/// While it runs B closes the link it dialled to A, then dials A again. The
/// outcome of the call, and both engines.
async fn a_call_cut_under_its_handler(
    repeat: Repeat,
) -> (Result<pb::EchoReply, CallError>, Engine, Engine) {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;
    b.dial(&a).await;

    let mut running = b.lab.delayed_echoes();
    let call = {
        let manager = a.manager.clone();
        tokio::spawn(async move {
            let within = Duration::from_secs(5);
            manager
                .call(B_GUID, within, repeat, |channel| echo(channel, 400))
                .await
        })
    };
    reaches(&mut running, 1, Duration::from_secs(1)).await;
    b.undial();
    b.dial(&a).await;

    let outcome = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .expect("the call did not end")
        .unwrap();
    (outcome, a, b)
}

// Test 59, marked safe: the link is cut under the handler, the call is sent
// again, the handler runs twice with the same request id, and the caller
// gets the second run's answer.
#[tokio::test]
async fn a_safe_call_is_repeated_after_its_link_was_lost() {
    let (outcome, a, b) = a_call_cut_under_its_handler(Repeat::Safe).await;

    let reply = outcome.unwrap();
    let seen = ids(&b.lab);
    assert_eq!(seen.len(), 2, "the handler ran {} times", seen.len());
    assert_eq!(seen[0], seen[1]);
    assert_eq!(reply.request_id, seen[0]);

    for engine in [a, b] {
        engine.stop().await;
    }
}

// Test 59, not marked safe: the same cut ends the call with `LinkLost`, and
// the handler ran once. A call made then is served, with an id of its own.
#[tokio::test]
async fn a_call_not_marked_safe_is_not_repeated_after_its_link_was_lost() {
    let (outcome, a, b) = a_call_cut_under_its_handler(Repeat::NotDelivered).await;

    assert!(matches!(outcome, Err(CallError::LinkLost)), "{outcome:?}");
    assert_eq!(ids(&b.lab).len(), 1);

    let within = Duration::from_secs(2);
    let reply = a
        .manager
        .call(B_GUID, within, Repeat::NotDelivered, |channel| {
            echo(channel, 1)
        })
        .await
        .unwrap();
    let seen = ids(&b.lab);
    assert_eq!(seen.len(), 2);
    assert_ne!(seen[0], seen[1]);
    assert_eq!(reply.request_id, seen[1]);

    for engine in [a, b] {
        engine.stop().await;
    }
}

/// A call marked safe from `from` to `to`, counting its attempts: the
/// outcome, the attempts and how long it took.
async fn counted<T, F, Fut>(
    from: &Engine,
    to: &str,
    within: Duration,
    attempt: F,
) -> (Result<T, CallError>, usize, Duration)
where
    F: Fn(LinkChannel) -> Fut,
    Fut: Future<Output = Result<T, tonic::Status>>,
{
    let mut attempts = 0;
    let started = Instant::now();
    let outcome = from
        .manager
        .call(to, within, Repeat::Safe, |channel| {
            attempts += 1;
            attempt(channel)
        })
        .await;

    (outcome, attempts, started.elapsed())
}

// Test 60. B serves its parent A only, and C is B's child. Each call is
// marked safe and has the time to be repeated, and none is: C is refused
// (no handler runs); A's `Fail` is the service's error (one run); A's call
// to a missing method is unimplemented (no handler runs); A's echo that
// outlives its time is ended at the deadline (one run). Then A's echo is
// served.
#[tokio::test]
async fn refusals_errors_and_deadlines_are_not_repeated() {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::serving(B_GUID, lab_for(Callers::Above)).await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&a).await;
    c.dial(&b).await;
    let within = Duration::from_secs(2);

    let (outcome, attempts, _) = counted(&c, B_GUID, within, |ch| echo(ch, 1)).await;
    assert!(
        matches!(&outcome, Err(CallError::Refused(m)) if m == NOT_A_CHILD),
        "{outcome:?}"
    );
    assert_eq!((attempts, ids(&b.lab).len()), (1, 0));

    let (outcome, attempts, _) = counted(&a, B_GUID, within, fail).await;
    assert!(
        matches!(&outcome, Err(CallError::Service(s)) if s.code() == tonic::Code::InvalidArgument),
        "{outcome:?}"
    );
    assert_eq!((attempts, ids(&b.lab).len()), (1, 1));

    let (outcome, attempts, _) = counted(&a, B_GUID, within, missing).await;
    assert!(
        matches!(outcome, Err(CallError::Unimplemented)),
        "{outcome:?}"
    );
    assert_eq!((attempts, ids(&b.lab).len()), (1, 1));

    let short = Duration::from_millis(300);
    let (outcome, attempts, elapsed) = counted(&a, B_GUID, short, |ch| echo(ch, 3000)).await;
    assert!(
        matches!(outcome, Err(CallError::DeadlineExceeded)),
        "{outcome:?}"
    );
    assert_eq!((attempts, ids(&b.lab).len()), (1, 2));
    assert!(
        elapsed >= short && elapsed < short + Duration::from_millis(400),
        "{elapsed:?}"
    );

    let (outcome, attempts, _) = counted(&a, B_GUID, within, |ch| echo(ch, 1)).await;
    let reply = outcome.unwrap();
    let seen = ids(&b.lab);
    assert_eq!((attempts, seen.len()), (1, 3));
    assert_eq!(reply.request_id, seen[2]);

    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 61. A asks five nodes in one `each`: a child that answers, a node with
// no route, a child that serves only its children (refused), a child too
// slow for the time, and a child that answers. Five outcomes in order, each
// the right one, when the time is used and not much later; each child that
// answered saw an id of its own.
#[tokio::test]
async fn each_gives_one_outcome_per_node_in_order() {
    let a = Engine::new(A_GUID).await;
    let mut e1 = Engine::new(E1_GUID).await;
    let mut e2 = Engine::serving(E2_GUID, lab_for(Callers::Below)).await;
    let mut e3 = Engine::new(E3_GUID).await;
    let mut e4 = Engine::new(E4_GUID).await;
    for child in [&mut e1, &mut e2, &mut e3, &mut e4] {
        child.dial(&a).await;
    }

    let nodes: Vec<String> = [E1_GUID, UNKNOWN_GUID, E2_GUID, E3_GUID, E4_GUID]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let within = Duration::from_millis(600);
    let started = Instant::now();
    let outcomes = a
        .manager
        .each(
            &nodes,
            within,
            Repeat::NotDelivered,
            |node: &str, channel| {
                let delay = if node == E3_GUID { 5000 } else { 1 };
                echo(channel, delay)
            },
        )
        .await;
    let elapsed = started.elapsed();

    assert_eq!(outcomes.len(), 5);
    let mut answered = Vec::new();
    for (i, outcome) in outcomes.into_iter().enumerate() {
        match (i, outcome) {
            (0 | 4, Ok(reply)) => answered.push(reply.request_id),
            (1, Err(CallError::Unreachable)) => {}
            (2, Err(CallError::Refused(m))) if m == NOT_THE_PARENT => {}
            (3, Err(CallError::DeadlineExceeded)) => {}
            (i, outcome) => panic!("{}: {outcome:?}", nodes[i]),
        }
    }
    assert!(
        elapsed >= within && elapsed < within + Duration::from_millis(400),
        "{elapsed:?}"
    );

    assert_eq!(ids(&e1.lab), vec![answered[0].clone()]);
    assert_eq!(ids(&e4.lab), vec![answered[1].clone()]);
    assert_ne!(answered[0], answered[1]);
    assert!(ids(&e2.lab).is_empty());
    assert_eq!(ids(&e3.lab).len(), 1);

    for engine in [a, e1, e2, e3, e4] {
        engine.stop().await;
    }
}

// Test 62. `each` over 300 nodes behind A's child B. Every attempt counts
// itself in flight and waits to be released: the count reaches 128 and,
// while 172 nodes still wait, goes no higher. Once released, all 300 end, in
// order.
#[tokio::test]
async fn each_keeps_at_most_128_calls_in_flight() {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;
    b.dial(&a).await;
    let nodes = strangers(300);
    for node in &nodes {
        a.route(node, B_GUID);
    }

    let in_flight = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let (release, released) = tokio::sync::watch::channel(false);

    let calls = a.manager.each(
        &nodes,
        Duration::from_secs(10),
        Repeat::NotDelivered,
        |node: &str, _channel| {
            let node = node.to_owned();
            let (in_flight, most) = (in_flight.clone(), most.clone());
            let mut released = released.clone();
            async move {
                let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                let _ = released.wait_for(|released| *released).await;
                in_flight.fetch_sub(1, Ordering::SeqCst);
                Ok::<_, tonic::Status>(node)
            }
        },
    );
    let watch = async {
        let deadline = Instant::now() + Duration::from_secs(3);
        while in_flight.load(Ordering::SeqCst) < 128 {
            assert!(Instant::now() < deadline, "fewer than 128 calls in flight");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(most.load(Ordering::SeqCst), 128);
        release.send(true).unwrap();
    };
    let (outcomes, ()) = tokio::join!(calls, watch);

    assert_eq!(most.load(Ordering::SeqCst), 128);
    assert_eq!(outcomes.len(), nodes.len());
    for (outcome, node) in outcomes.into_iter().zip(&nodes) {
        assert_eq!(&outcome.unwrap(), node);
    }

    for engine in [a, b] {
        engine.stop().await;
    }
}

// Test 62, the other half. `each` over 200 nodes of which the first never
// answers: it holds one of the 128 places until the time is used, and the
// nodes behind the first 128 are still called while there is time.
#[tokio::test]
async fn a_slow_call_of_each_does_not_hold_back_the_calls_behind_it() {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;
    b.dial(&a).await;
    let nodes = strangers(200);
    for node in &nodes {
        a.route(node, B_GUID);
    }
    let slow = nodes[0].clone();

    let within = Duration::from_millis(800);
    let started = Instant::now();
    let outcomes = a
        .manager
        .each(
            &nodes,
            within,
            Repeat::NotDelivered,
            |node: &str, _channel| {
                let never = node == slow;
                let node = node.to_owned();
                async move {
                    if never {
                        std::future::pending::<()>().await;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok::<_, tonic::Status>(node)
                }
            },
        )
        .await;
    let elapsed = started.elapsed();

    assert_eq!(outcomes.len(), nodes.len());
    for (i, (outcome, node)) in outcomes.into_iter().zip(&nodes).enumerate() {
        match (i, outcome) {
            (0, Err(CallError::DeadlineExceeded)) => {}
            (0, outcome) => panic!("the node that never answers: {outcome:?}"),
            (i, Ok(answered)) => assert_eq!(&answered, node, "node {i}"),
            (i, Err(err)) => panic!("node {i} was held back: {err:?}"),
        }
    }
    assert!(
        elapsed >= within && elapsed < within + Duration::from_millis(400),
        "{elapsed:?}"
    );

    for engine in [a, b] {
        engine.stop().await;
    }
}

/// Waits until the lab's `Ask` tasks have made `n` calls; their outcomes.
async fn asked(lab: &crate::lab::LabService, n: usize, within: Duration) -> Vec<pb::Asked> {
    let mut asked = lab.asked();
    let reached = tokio::time::timeout(within, asked.wait_for(|all| all.len() >= n)).await;
    reached
        .unwrap_or_else(|_| panic!("the ask task did not make {n} calls"))
        .unwrap()
        .clone()
}

/// No link between `engine` and the node `peer` any more.
fn unlinked_from(peer: &'static str) -> impl Fn(&[PeerLink]) -> bool {
    move |links| !links.iter().any(|link| link.peer.machine_guid == peer)
}

// Test 63. A asks B's lab to ask C. B's handler finds the manager in its
// request and, from a task it starts, calls C through it: C answers. Then B
// drops its own manager while that task still holds the request's copy and
// waits to call again: the links of B close all the same, and the task's
// next call is `Unreachable` at once. A link made without a manager gives
// its handlers none. Last, A shuts its manager down while it still holds it:
// every way of calling answers at once.
#[tokio::test]
async fn the_manager_in_a_request_does_not_keep_the_links_up() {
    let (a, b, c) = chain().await;
    let b_lab = b.lab.clone();

    let call = {
        let manager = a.manager.clone();
        tokio::spawn(async move {
            let within = Duration::from_secs(5);
            manager
                .call(B_GUID, within, Repeat::NotDelivered, |channel| async move {
                    let request = pb::AskRequest {
                        target: C_GUID.into(),
                        within_ms: 2000,
                        again_after_ms: 500,
                    };
                    let reply = LabClient::new(channel).ask(request).await?;
                    Ok(reply.into_inner())
                })
                .await
        })
    };

    let first = asked(&b_lab, 1, Duration::from_secs(2)).await;
    assert_eq!(first[0].outcome, "ok");
    assert_eq!(&first[0].payload[..], b"asked");
    assert_eq!(ids(&c.lab).len(), 1);

    // The engine's own copies: its own and its listener's.
    b.stop().await;
    let within = Duration::from_secs(2);
    until(&a.manager, within, unlinked_from(B_GUID)).await;
    until(&c.manager, within, unlinked_from(B_GUID)).await;
    assert_eq!(
        b_lab.asked().borrow().len(),
        1,
        "the task made its second call before the links were seen closed"
    );

    let both = asked(&b_lab, 2, Duration::from_secs(2)).await;
    assert_eq!(both[1].outcome, "unreachable");
    assert!(both[1].elapsed_ms < 100, "{} ms", both[1].elapsed_ms);
    assert_eq!(ids(&c.lab).len(), 1);

    let outcome = call.await.unwrap();
    assert!(matches!(outcome, Err(CallError::LinkLost)), "{outcome:?}");

    let bare = pair(false, &LinkConfig::default()).await;
    let request = pb::AskRequest {
        target: C_GUID.into(),
        within_ms: 100,
        again_after_ms: 0,
    };
    let status = bare.to_parent().ask(request).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    assert!(bare.parent_lab.asked().borrow().is_empty());

    // Shut down while the engine still holds its manager: `channel`, `call`
    // and `each` answer at once, not after their time.
    a.manager.shutdown();
    let started = Instant::now();
    let channel = a.manager.channel(C_GUID, within).await;
    let called = a
        .manager
        .call(C_GUID, within, Repeat::Safe, |channel| echo(channel, 1))
        .await;
    let nodes = vec![C_GUID.to_owned(), B_GUID.to_owned()];
    let each = a
        .manager
        .each(&nodes, within, Repeat::Safe, |_: &str, channel| {
            echo(channel, 1)
        })
        .await;
    let elapsed = started.elapsed();
    assert!(
        matches!(channel, Err(CallError::Unreachable)),
        "{channel:?}"
    );
    assert!(matches!(called, Err(CallError::Unreachable)), "{called:?}");
    assert_eq!(each.len(), 2);
    for outcome in each {
        assert!(
            matches!(outcome, Err(CallError::Unreachable)),
            "{outcome:?}"
        );
    }
    assert!(elapsed < Duration::from_millis(100), "{elapsed:?}");

    for engine in [a, c] {
        engine.stop().await;
    }
}

// Test 64. A handler finds the deadline of its call: the time of
// `Manager::call`, or the caller's own timeout (with its own request id),
// which the channel keeps; and none when the caller set none.
#[tokio::test]
async fn a_handler_reads_the_deadline_of_its_call() {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;
    b.dial(&a).await;
    let within = Duration::from_secs(2);

    let reply = a
        .manager
        .call(B_GUID, within, Repeat::NotDelivered, |channel| {
            echo(channel, 1)
        })
        .await
        .unwrap();
    let left = reply
        .deadline_left_ms
        .expect("the handler found no deadline");
    assert!(left > 1000 && left <= 2000, "{left} ms");

    let own_id = RequestId::new().to_string();
    let reply = a
        .manager
        .call(B_GUID, within, Repeat::NotDelivered, |channel| {
            let own_id = own_id.clone();
            async move {
                let mut request = tonic::Request::new(pb::EchoRequest {
                    payload: b"x".to_vec().into(),
                    delay_ms: 1,
                });
                request.set_timeout(Duration::from_millis(500));
                request
                    .metadata_mut()
                    .insert(REQUEST_ID_KEY, own_id.parse().unwrap());
                let reply = LabClient::new(channel).echo(request).await?;
                Ok(reply.into_inner())
            }
        })
        .await
        .unwrap();
    let left = reply
        .deadline_left_ms
        .expect("the handler found no deadline");
    assert!(left > 0 && left <= 500, "{left} ms");
    assert_eq!(reply.request_id, own_id);

    let channel = a.manager.channel(B_GUID, within).await.unwrap();
    let reply = echo(channel, 1).await.unwrap();
    assert_eq!(reply.deadline_left_ms, None);
    assert_eq!(ids(&b.lab).len(), 3);

    for engine in [a, b] {
        engine.stop().await;
    }
}
