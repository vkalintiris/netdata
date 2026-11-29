//! Calls on a link, tests 20 to 28: the error model, request ids and
//! deadlines. Two engines in one process over loopback TCP, each serving the
//! lab service to the other.

use std::convert::Infallible;
use std::error::Error;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio_stream::StreamExt;
use tonic::codegen::{Service, http};

use super::link::{LabClient, Pair, echo, pair, pair_over, pair_serving, relay};
use super::*;
use crate::lab::LabService;
use crate::lab::pb;

/// A short keepalive, so a silent peer is noticed within a second.
fn quick_keepalive() -> LinkConfig {
    LinkConfig {
        keepalive_interval: Duration::from_millis(300),
        keepalive_timeout: Duration::from_millis(300),
        ..LinkConfig::default()
    }
}

/// Two relay tasks between the ends of a link.
struct Relay {
    forward: Arc<AtomicBool>,
    up: tokio::task::JoinHandle<()>,
    down: tokio::task::JoinHandle<()>,
}

impl Relay {
    /// Stops forwarding; the connections stay open.
    fn silence(&self) {
        self.forward.store(false, Ordering::Relaxed);
    }

    /// Drops both connections.
    fn cut(&self) {
        self.up.abort();
        self.down.abort();
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.cut();
    }
}

/// A link whose bytes pass through a relay.
async fn relayed_pair(tls: bool, config: &LinkConfig) -> (Pair, Relay) {
    let (d, relay_child) = tcp_pair().await;
    let (relay_parent, a) = tcp_pair().await;
    let forward = Arc::new(AtomicBool::new(true));
    let (child_read, child_write) = relay_child.into_split();
    let (parent_read, parent_write) = relay_parent.into_split();
    let relay = Relay {
        forward: forward.clone(),
        up: tokio::spawn(relay(child_read, parent_write, forward.clone())),
        down: tokio::spawn(relay(parent_read, child_write, forward)),
    };

    (pair_over(d, a, tls, config).await, relay)
}

/// A `Hold` call served by the parent, after its first message.
async fn hold(client: &mut LabClient, timeout: Option<&str>) -> tonic::Streaming<pb::HoldChunk> {
    let mut request = tonic::Request::new(pb::HoldRequest {});
    if let Some(timeout) = timeout {
        request
            .metadata_mut()
            .insert("grpc-timeout", timeout.parse().unwrap());
    }

    let mut call = client.hold(request).await.unwrap().into_inner();
    call.message().await.unwrap().unwrap();
    call
}

/// The status that ends a call already in flight, within `within`.
async fn next_status(
    call: &mut tonic::Streaming<pb::HoldChunk>,
    within: Duration,
) -> tonic::Status {
    let next = tokio::time::timeout(within, call.message()).await;
    match next.expect("the call did not end") {
        Ok(message) => panic!("expected an error, got {message:?}"),
        Err(status) => status,
    }
}

/// Waits until a lab counter reads zero.
async fn stops(mut running: tokio::sync::watch::Receiver<usize>, within: Duration) {
    let stopped = tokio::time::timeout(within, running.wait_for(|n| *n == 0)).await;
    stopped.expect("the handler still runs").unwrap();
}

async fn fail(client: &mut LabClient, code: tonic::Code, message: &str) -> tonic::Status {
    let request = pb::FailRequest {
        code: code as u32,
        message: message.into(),
    };
    client.fail(request).await.unwrap_err()
}

fn delayed_echo(delay: Duration, timeout: Option<Duration>) -> tonic::Request<pb::EchoRequest> {
    let mut request = tonic::Request::new(pb::EchoRequest {
        payload: b"late".to_vec().into(),
        delay_ms: delay.as_millis() as u32,
    });
    if let Some(timeout) = timeout {
        request.set_timeout(timeout);
    }

    request
}

// Test 20.
#[tokio::test]
async fn request_ids_reach_the_handler() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut to_parent = pair.to_parent();

    let set = RequestId::new();
    let mut request = tonic::Request::new(pb::EchoRequest::default());
    request
        .metadata_mut()
        .insert(REQUEST_ID_KEY, set.to_string().parse().unwrap());
    let reply = to_parent.echo(request).await.unwrap().into_inner();
    assert_eq!(reply.request_id, set.to_string());

    let first = echo(&mut to_parent, b"").await.unwrap().request_id;
    let second = echo(&mut to_parent, b"").await.unwrap().request_id;
    assert!(RequestId::parse(&first).is_some(), "{first}");
    assert!(RequestId::parse(&second).is_some(), "{second}");
    assert_ne!(first, second);

    // What is not a UUID is replaced.
    let forged = "../../etc/passwd or any other text";
    let mut request = tonic::Request::new(pb::EchoRequest::default());
    request
        .metadata_mut()
        .insert(REQUEST_ID_KEY, forged.parse().unwrap());
    let reply = to_parent.echo(request).await.unwrap().into_inner();
    assert!(RequestId::parse(&reply.request_id).is_some());
}

// Test 21: the far side closes the link while a stream runs.
#[tokio::test]
async fn far_side_closing_mid_stream_is_link_lost() {
    for tls in [false, true] {
        let pair = pair(tls, &LinkConfig::default()).await;
        let mut call = hold(&mut pair.to_parent(), None).await;

        pair.parent.close();
        let status = next_status(&mut call, Duration::from_secs(1)).await;
        let err = CallError::from(status);
        assert!(matches!(err, CallError::LinkLost), "tls {tls}: {err:?}");
    }
}

// Test 21, a unary call: the far side closes the link while the handler
// still works on the call. The status differs from a stream's (a transport
// error instead of a body error), so it has its own check.
#[tokio::test]
async fn far_side_closing_during_a_unary_call_is_link_lost() {
    for tls in [false, true] {
        let status = unary_call_cut_by_far_side_close(tls).await;
        let err = CallError::from(status);
        assert!(matches!(err, CallError::LinkLost), "tls {tls}: {err:?}");
    }
}

// Test 21: a relay between the ends drops both connections while a stream
// runs.
#[tokio::test]
async fn relay_dropping_both_connections_mid_stream_is_link_lost() {
    for tls in [false, true] {
        let (pair, relay) = relayed_pair(tls, &LinkConfig::default()).await;
        let mut call = hold(&mut pair.to_parent(), None).await;

        relay.cut();
        let status = next_status(&mut call, Duration::from_secs(1)).await;
        let err = CallError::from(status);
        assert!(matches!(err, CallError::LinkLost), "tls {tls}: {err:?}");
    }
}

// Test 22: only the keepalive notices; the stream in flight is lost with
// the link.
#[tokio::test]
async fn silent_peer_mid_stream_is_link_lost() {
    let (pair, relay) = relayed_pair(false, &quick_keepalive()).await;
    let mut call = hold(&mut pair.to_parent(), None).await;

    relay.silence();
    let status = next_status(&mut call, Duration::from_secs(2)).await;
    let err = CallError::from(status);
    assert!(matches!(err, CallError::LinkLost), "{err:?}");
}

// Test 23.
#[tokio::test]
async fn call_on_a_closed_link_is_unreachable() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut before = pair.to_parent();
    echo(&mut before, b"").await.unwrap();

    pair.parent.close();
    pair.child.closed().await;

    for client in [&mut before, &mut pair.to_parent()] {
        let err = CallError::from(echo(client, b"").await.unwrap_err());
        assert!(matches!(err, CallError::Unreachable), "{err:?}");
    }
}

// Test 24.
#[tokio::test]
async fn far_side_statuses_by_code_and_the_link_stays_up() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut to_parent = pair.to_parent();

    let err = CallError::from(fail(&mut to_parent, tonic::Code::InvalidArgument, "bad").await);
    let CallError::Service(status) = err else {
        panic!("expected a service error, got {err:?}");
    };
    assert_eq!(
        (status.code(), status.message()),
        (tonic::Code::InvalidArgument, "bad")
    );
    echo(&mut to_parent, b"").await.unwrap();

    for code in [tonic::Code::PermissionDenied, tonic::Code::Unauthenticated] {
        let err = CallError::from(fail(&mut to_parent, code, "not you").await);
        assert!(
            matches!(&err, CallError::Refused(m) if m == "not you"),
            "{err:?}"
        );
        echo(&mut to_parent, b"").await.unwrap();
    }

    let err = CallError::from(fail(&mut to_parent, tonic::Code::Cancelled, "").await);
    assert!(matches!(err, CallError::Cancelled), "{err:?}");
    echo(&mut to_parent, b"").await.unwrap();

    let err = CallError::from(fail(&mut to_parent, tonic::Code::DeadlineExceeded, "").await);
    assert!(matches!(err, CallError::DeadlineExceeded), "{err:?}");
    echo(&mut to_parent, b"").await.unwrap();
}

// Test 25.
#[tokio::test]
async fn unary_call_past_its_deadline() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut running = pair.parent_lab.delayed_echoes();

    let mut to_parent = pair.to_parent();
    let started = Instant::now();
    let call = tokio::spawn(async move {
        let request = delayed_echo(Duration::from_secs(5), Some(Duration::from_millis(200)));
        to_parent.echo(request).await
    });
    running.wait_for(|n| *n == 1).await.unwrap();

    let status = call.await.unwrap().unwrap_err();
    let elapsed = started.elapsed();
    let err = CallError::from(status);
    assert!(matches!(err, CallError::DeadlineExceeded), "{err:?}");
    assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");

    stops(running, Duration::from_millis(300)).await;
}

// Test 26. The caller only sends `grpc-timeout` and keeps its end of the call
// open; the status arrives in the far side's trailers (no source error), and
// the handler stops while the caller still holds the call.
#[tokio::test]
async fn serving_side_ends_a_stream_past_its_deadline() {
    let pair = pair(false, &LinkConfig::default()).await;
    let running = pair.parent_lab.holds();

    let started = Instant::now();
    let mut call = hold(&mut pair.to_parent(), Some("200m")).await;

    let status = next_status(&mut call, Duration::from_secs(1)).await;
    let elapsed = started.elapsed();
    assert_eq!(status.code(), tonic::Code::DeadlineExceeded, "{status:?}");
    assert!(
        status.source().is_none(),
        "made on the caller's side: {status:?}"
    );
    assert!(elapsed >= Duration::from_millis(200), "{elapsed:?}");

    stops(running, Duration::from_millis(100)).await;
    let err = CallError::from(status);
    assert!(matches!(err, CallError::DeadlineExceeded), "{err:?}");
    drop(call);
}

// Test 27.
#[tokio::test]
async fn with_deadline_ends_a_stream_and_its_handler() {
    let pair = pair(false, &LinkConfig::default()).await;
    let running = pair.parent_lab.holds();

    let call = pair
        .to_parent()
        .hold(pb::HoldRequest {})
        .await
        .unwrap()
        .into_inner();
    let started = tokio::time::Instant::now();
    let mut bounded = with_deadline(call, started + Duration::from_millis(200));

    bounded.next().await.unwrap().unwrap();
    let ended = bounded.next().await.unwrap();
    let elapsed = started.elapsed();
    assert!(
        matches!(ended, Err(CallError::DeadlineExceeded)),
        "{ended:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_millis(400),
        "{elapsed:?}"
    );
    assert!(bounded.next().await.is_none());

    stops(running, Duration::from_millis(100)).await;
}

/// A request body of one frame.
struct OneFrame(Option<tonic::codegen::Bytes>);

impl hyper::body::Body for OneFrame {
    type Data = tonic::codegen::Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(self.0.take().map(|data| Ok(hyper::body::Frame::data(data))))
    }
}

// Test 26, before the answer: the serving side alone, without a caller whose
// channel also keeps the deadline. tonic would answer CANCELLED here. The
// request carries the caller a server session would put in it, without which
// the lab service refuses the call.
#[tokio::test]
async fn serving_side_ends_a_unary_call_past_its_deadline() {
    let lab = LabService::new();
    let mut running = lab.delayed_echoes();
    let mut serving = crate::serve::Serving::new(
        lab.services(),
        &parent(),
        None,
        None,
        crate::account::Parts::alone(LinkConfig::default().message_part),
    );

    let message = prost::Message::encode_to_vec(&pb::EchoRequest {
        payload: Default::default(),
        delay_ms: 5000,
    });
    let mut frame = vec![0u8];
    frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
    frame.extend_from_slice(&message);
    let request = http::Request::builder()
        .method("POST")
        .uri("/netdata.engine.lab.v1.Lab/Echo")
        .header("content-type", "application/grpc")
        .header("grpc-timeout", "200m")
        .extension(Caller {
            machine_guid: CHILD_GUID.into(),
            hostname: child().hostname,
            direction: Direction::Accepted,
            origin: CHILD_GUID.into(),
            passed: false,
        })
        .body(tonic::body::Body::new(OneFrame(Some(frame.into()))))
        .unwrap();

    let started = Instant::now();
    std::future::poll_fn(|cx| {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut serving, cx)
    })
    .await
    .unwrap();
    let response = tokio::spawn(serving.call(request));
    running.wait_for(|n| *n == 1).await.unwrap();

    let response = response.await.unwrap().unwrap();
    let elapsed = started.elapsed();
    assert_eq!(response.headers()["grpc-status"], "4", "{response:?}");
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_millis(400),
        "{elapsed:?}"
    );
    stops(running, Duration::from_millis(100)).await;
}

/// The lab service, except that every `Hold` call is reset by this side
/// after its first message, with `reason`.
#[derive(Clone)]
pub(super) struct ResetHold {
    pub(super) lab: pb::lab_server::LabServer<LabService>,
    pub(super) reason: h2::Reason,
}

impl tonic::server::NamedService for ResetHold {
    const NAME: &'static str =
        <pb::lab_server::LabServer<LabService> as tonic::server::NamedService>::NAME;
}

impl Service<http::Request<tonic::body::Body>> for ResetHold {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = tonic::codegen::BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut self.lab, cx)
    }

    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let reset = request.uri().path().ends_with("/Hold");
        let reason = self.reason;
        let response = self.lab.call(request);

        Box::pin(async move {
            let response = response.await?;
            if !reset {
                return Ok(response);
            }
            Ok(response.map(|body| {
                tonic::body::Body::new(ResetAfterFirst {
                    body,
                    reason,
                    pause: None,
                })
            }))
        })
    }
}

/// Passes the first frame, then fails, which makes the server session reset
/// the call with the reason of the error. A reset discards what the session
/// has not sent yet, so the failure waits a little after the first frame.
struct ResetAfterFirst {
    body: tonic::body::Body,
    reason: h2::Reason,
    // Started once the first frame has passed.
    pause: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl hyper::body::Body for ResetAfterFirst {
    type Data = tonic::codegen::Bytes;
    type Error = h2::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        if let Some(pause) = self.pause.as_mut() {
            std::task::ready!(pause.as_mut().poll(cx));
            return Poll::Ready(Some(Err(h2::Error::from(self.reason))));
        }

        let frame = std::task::ready!(Pin::new(&mut self.body).poll_frame(cx));
        self.pause = Some(Box::pin(tokio::time::sleep(Duration::from_millis(50))));
        Poll::Ready(frame.map(|f| f.map_err(|_| h2::Error::from(h2::Reason::INTERNAL_ERROR))))
    }
}

// Test 28.
#[tokio::test]
async fn far_side_resetting_one_call_is_not_link_lost() {
    for reason in [h2::Reason::CANCEL, h2::Reason::INTERNAL_ERROR] {
        let (d, a) = tcp_pair().await;
        let pair = pair_serving(d, a, false, &LinkConfig::default(), |lab| {
            Services::new().add(
                Callers::Any,
                ResetHold {
                    lab: lab.server(),
                    reason,
                },
            )
        })
        .await;
        let mut to_parent = pair.to_parent();
        let mut call = hold(&mut to_parent, None).await;

        let status = next_status(&mut call, Duration::from_secs(1)).await;
        let err = CallError::from(status);
        match reason {
            h2::Reason::CANCEL => assert!(matches!(err, CallError::Cancelled), "{err:?}"),
            _ => assert!(
                matches!(&err, CallError::Service(s) if s.code() == tonic::Code::Internal),
                "{err:?}"
            ),
        }

        let reply = echo(&mut to_parent, b"next").await.unwrap();
        assert_eq!(&reply.payload[..], b"next");
        stops(pair.parent_lab.holds(), Duration::from_millis(100)).await;
    }
}

/// The source chain of a status, by type.
fn describe(status: &tonic::Status) -> String {
    let mut parts = vec![format!("{:?} {:?}", status.code(), status.message())];
    let mut next = status.source();

    while let Some(err) = next {
        let kind = if err.is::<tonic::Status>() {
            "tonic::Status".to_owned()
        } else if err.is::<tonic::transport::Error>() {
            "tonic::transport::Error".to_owned()
        } else if let Some(e) = err.downcast_ref::<hyper::Error>() {
            format!(
                "hyper::Error(closed={} canceled={} timeout={} incomplete={})",
                e.is_closed(),
                e.is_canceled(),
                e.is_timeout(),
                e.is_incomplete_message()
            )
        } else if let Some(e) = err.downcast_ref::<h2::Error>() {
            format!(
                "h2::Error(io={} reset={} go_away={} remote={} reason={:?})",
                e.is_io(),
                e.is_reset(),
                e.is_go_away(),
                e.is_remote(),
                e.reason()
            )
        } else if let Some(e) = err.downcast_ref::<std::io::Error>() {
            format!("io::Error({:?})", e.kind())
        } else if err.is::<tonic::TimeoutExpired>() {
            "tonic::TimeoutExpired".to_owned()
        } else if err.is::<crate::call::LinkClosed>() {
            "LinkClosed".to_owned()
        } else {
            format!("other: {err:?}")
        };
        parts.push(kind);
        next = err.source();
    }

    parts.join(" <- ")
}

/// Prints the status each outcome produces, with its source chain:
/// `cargo test -p netdata-engine-link --features lab -- --ignored
/// --nocapture observe_statuses`
#[tokio::test]
#[ignore = "an observation, not a check"]
async fn observe_statuses() {
    let report = |what: &str, status: tonic::Status| {
        let line = describe(&status);
        println!("{what}: {line} => {:?}", CallError::from(status));
    };

    for tls in [false, true] {
        let pair = pair(tls, &LinkConfig::default()).await;
        let mut call = hold(&mut pair.to_parent(), None).await;
        pair.parent.close();
        report(
            &format!("far side closes, stream, tls {tls}"),
            next_status(&mut call, Duration::from_secs(1)).await,
        );

        let status = unary_call_cut_by_far_side_close(tls).await;
        report(&format!("far side closes, unary, tls {tls}"), status);

        let (pair, relay) = relayed_pair(tls, &LinkConfig::default()).await;
        let mut call = hold(&mut pair.to_parent(), None).await;
        relay.cut();
        report(
            &format!("relay drops both, stream, tls {tls}"),
            next_status(&mut call, Duration::from_secs(1)).await,
        );

        let (pair, relay) = relayed_pair(tls, &quick_keepalive()).await;
        let mut call = hold(&mut pair.to_parent(), None).await;
        relay.silence();
        report(
            &format!("keepalive timeout, stream, tls {tls}"),
            next_status(&mut call, Duration::from_secs(2)).await,
        );
    }

    let pair = pair(false, &LinkConfig::default()).await;
    let mut to_parent = pair.to_parent();
    report(
        "far handler error",
        fail(&mut to_parent, tonic::Code::InvalidArgument, "bad").await,
    );
    report(
        "caller-side deadline, unary",
        to_parent
            .echo(delayed_echo(
                Duration::from_secs(5),
                Some(Duration::from_millis(200)),
            ))
            .await
            .unwrap_err(),
    );
    let mut call = hold(&mut to_parent, Some("200m")).await;
    report(
        "serving-side deadline, stream",
        next_status(&mut call, Duration::from_secs(1)).await,
    );

    pair.parent.close();
    pair.child.closed().await;
    report(
        "call on a closed link",
        echo(&mut to_parent, b"").await.unwrap_err(),
    );

    for reason in [h2::Reason::CANCEL, h2::Reason::INTERNAL_ERROR] {
        let (d, a) = tcp_pair().await;
        let pair = pair_serving(d, a, false, &LinkConfig::default(), |lab| {
            Services::new().add(
                Callers::Any,
                ResetHold {
                    lab: lab.server(),
                    reason,
                },
            )
        })
        .await;
        let mut call = hold(&mut pair.to_parent(), None).await;
        report(
            &format!("far side resets one call ({reason:?})"),
            next_status(&mut call, Duration::from_secs(1)).await,
        );
    }
}

/// A delayed `Echo` in flight when the far side closes the link.
async fn unary_call_cut_by_far_side_close(tls: bool) -> tonic::Status {
    let pair = pair(tls, &LinkConfig::default()).await;
    let mut running = pair.parent_lab.delayed_echoes();
    let mut to_parent = pair.to_parent();
    let call = tokio::spawn(async move {
        to_parent
            .echo(delayed_echo(Duration::from_secs(5), None))
            .await
    });
    running.wait_for(|n| *n == 1).await.unwrap();
    pair.parent.close();

    call.await.unwrap().unwrap_err()
}
