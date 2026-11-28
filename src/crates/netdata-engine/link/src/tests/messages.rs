//! The largest message of a link, tests 77 to 82: a message above the limit
//! ends its call with `RESOURCE_EXHAUSTED` in each of the four places the
//! link checks it (the calling side on what it sends and receives, the
//! serving side on what it receives and sends), and the link stays the same
//! link. Managers in one process over loopback TCP, each serving the lab
//! service; the parser and the body wrapper alone with hand-made frames.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use tonic::codegen::Bytes;

use super::link::LabClient;
use super::manager::node;
use super::relay::{A_GUID, B_GUID, C_GUID, Engine};
use super::*;
use crate::lab::pb;
use crate::limit::{Framing, Limited, Oversized, Refusal, Way};

/// The default largest message.
const LIMIT: u32 = 64 * 1024;
/// A largest message far above every message of these tests.
const MIB: u32 = 1024 * 1024;
/// A `Count` payload whose messages are 65 534 bytes (sequence number 0),
/// exactly the limit (1 to 127) and one byte above it (128 and on).
const EDGE_PAYLOAD: u32 = 65_530;
/// The messages of an `EDGE_PAYLOAD` stream that pass.
const EDGE_PASSED: u64 = 128;
/// A payload whose `Echo` request is above the limit.
const LARGE: usize = 100_000;
/// The time any call of these tests has.
const WITHIN: Duration = Duration::from_secs(5);

fn with_limit(max_message: u32) -> LinkConfig {
    LinkConfig {
        max_message,
        ..LinkConfig::default()
    }
}

/// A parent P and a child C that dialled it, whose links use the largest
/// messages given.
async fn pair(parent: u32, child: u32) -> (Engine, Engine) {
    let p = Engine::configured(A_GUID, with_limit(parent)).await;
    let mut c = Engine::configured(C_GUID, with_limit(child)).await;

    c.dial(&p).await;
    (p, c)
}

/// A chain P, M, C, each the parent of the next, whose links use the
/// largest messages given. P routes C through M.
async fn chain(limits: [u32; 3]) -> (Engine, Engine, Engine) {
    let p = Engine::configured(A_GUID, with_limit(limits[0])).await;
    let mut m = Engine::configured(B_GUID, with_limit(limits[1])).await;
    let mut c = Engine::configured(C_GUID, with_limit(limits[2])).await;

    m.dial(&p).await;
    c.dial(&m).await;
    p.route(C_GUID, B_GUID);
    m.route(C_GUID, C_GUID);
    (p, m, c)
}

/// What changes when a link of the engine is replaced: its links, each with
/// the instant it was adopted, and the manager's count of link changes.
fn identity(engine: &Engine) -> (Vec<PeerLink>, u64) {
    let changes = *engine.manager.changes().borrow();
    (engine.manager.links(), changes)
}

/// The identity of each engine, after a moment in which a lost link would
/// have been noticed.
async fn identities(engines: &[&Engine]) -> Vec<(Vec<PeerLink>, u64)> {
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut all = Vec::new();
    for engine in engines {
        all.push(identity(engine));
    }
    all
}

/// The verb and the length a refusal names; panics on any other outcome.
fn refused(err: CallError) -> (String, u32) {
    let CallError::Service(status) = err else {
        panic!("expected the refusal, got {err:?}");
    };
    assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{status:?}");

    let text = status.message();
    let words = text
        .strip_prefix("refused to ")
        .and_then(|rest| rest.split_once(" a message of "))
        .and_then(|(verb, rest)| Some((verb, rest.split_once(" bytes: ")?)));
    let Some((verb, (length, rest))) = words else {
        panic!("not the text of a refusal: {text}");
    };
    assert_eq!(rest, "a message on a link is at most 65536 bytes", "{text}");

    (verb.to_owned(), length.parse().unwrap())
}

fn echo_request(payload: usize) -> pb::EchoRequest {
    pb::EchoRequest {
        payload: vec![7u8; payload].into(),
        delay_ms: 0,
    }
}

fn len(message: &impl prost::Message) -> u32 {
    message.encoded_len() as u32
}

async fn echo(client: &mut LabClient, payload: usize) -> Result<pb::EchoReply, CallError> {
    let reply = tokio::time::timeout(WITHIN, client.echo(echo_request(payload)));
    match reply.await.expect("the echo did not end") {
        Ok(reply) => Ok(reply.into_inner()),
        Err(status) => Err(CallError::from(status)),
    }
}

/// A `Count` stream read to its end or to its first error: the messages that
/// arrived, in order, and the error.
async fn count(client: &mut LabClient, count: u64, size: u32) -> (u64, Option<CallError>) {
    let read = async {
        let request = pb::CountRequest {
            count,
            size,
            pause_ms: 0,
        };
        let mut stream = match client.count(request).await {
            Ok(response) => response.into_inner(),
            Err(status) => return (0, Some(CallError::from(status))),
        };

        let mut seq = 0;
        loop {
            match stream.message().await {
                Ok(Some(chunk)) => {
                    assert_eq!((chunk.seq, chunk.payload.len()), (seq, size as usize));
                    seq += 1;
                }
                Ok(None) => return (seq, None),
                Err(status) => return (seq, Some(CallError::from(status))),
            }
        }
    };

    tokio::time::timeout(WITHIN, read)
        .await
        .expect("the stream did not end")
}

/// The reply to an `Echo` of `payload` bytes from the neighbour `caller` on
/// a link in `direction` (as the serving engine sees it), without a deadline.
fn reply(payload: usize, caller: &str, direction: Direction) -> pb::EchoReply {
    let direction = match direction {
        Direction::Accepted => pb::caller::Direction::Child,
        Direction::Dialled => pb::caller::Direction::Parent,
    };

    pb::EchoReply {
        payload: vec![7u8; payload].into(),
        caller: Some(pb::Caller {
            machine_guid: caller.into(),
            hostname: node(caller).hostname,
            direction: direction as i32,
            origin: caller.into(),
            passed: false,
        }),
        request_id: RequestId::new().to_string(),
        deadline_left_ms: None,
    }
}

/// The largest payload whose message (`message` of the payload) fits `limit`.
fn largest(limit: u32, message: impl Fn(usize) -> u32) -> usize {
    let mut payload = limit as usize;
    while message(payload) > limit {
        payload -= 1;
    }
    payload
}

async fn stop(engines: Vec<Engine>) {
    for engine in engines {
        engine.stop().await;
    }
}

// Test 77. A request above the limit, refused by the calling side that would
// send it (default limits on both sides) or by the serving side that
// receives it (the child's limit raised). The handler of the unary call
// does not run, and both engines keep the same link.
#[tokio::test]
async fn a_request_above_the_limit_is_refused() {
    for (child_limit, verb) in [(LIMIT, "send"), (MIB, "receive")] {
        let (p, c) = pair(LIMIT, child_limit).await;
        let before = identities(&[&p, &c]).await;

        let mut to_p = c.client(A_GUID).await;
        let err = echo(&mut to_p, LARGE).await.unwrap_err();
        let expected = (verb.to_owned(), len(&echo_request(LARGE)));

        assert_eq!(refused(err), expected);
        assert_eq!(p.lab.request_ids(), Vec::new(), "the handler ran ({verb})");
        assert_eq!(identities(&[&p, &c]).await, before, "{verb}");
        stop(vec![p, c]).await;
    }
}

// Test 78. A response above the limit, refused by the serving side that
// would send it (default limits) or by the calling side that receives it
// (the parent's limit raised): a unary reply, and a stream after 128
// messages, which arrive first. Ten refused streams in a row, more than the
// eight calls a link carries at once, all end: the refusal ended each
// stream at both ends, and the handler's stream at the serving side.
#[tokio::test]
async fn a_response_above_the_limit_is_refused() {
    for (parent_limit, verb) in [(LIMIT, "send"), (MIB, "receive")] {
        let (p, c) = pair(parent_limit, LIMIT).await;
        let before = identities(&[&p, &c]).await;
        let mut to_p = c.client(A_GUID).await;

        // The request fits; the reply has the payload and more.
        let payload = LIMIT as usize - 32;
        let err = echo(&mut to_p, payload).await.unwrap_err();
        let expected = len(&reply(payload, C_GUID, Direction::Accepted));
        assert!(expected > LIMIT);
        assert_eq!(refused(err), (verb.to_owned(), expected));
        assert_eq!(p.lab.request_ids().len(), 1, "the handler did not run");

        let counted = p.lab.counted();
        let (arrived, err) = count(&mut to_p, u64::MAX, EDGE_PAYLOAD).await;
        assert_eq!(arrived, EDGE_PASSED, "{verb}");
        assert_eq!(refused(err.unwrap()), (verb.to_owned(), LIMIT + 1));
        if verb == "send" {
            // The handler's stream was dropped at the refused message.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(p.lab.counted() - counted, EDGE_PASSED + 1);
        }

        for _ in 0..10 {
            let (arrived, err) = count(&mut to_p, u64::MAX, EDGE_PAYLOAD).await;
            assert_eq!(arrived, EDGE_PASSED, "{verb}");
            assert_eq!(refused(err.unwrap()), (verb.to_owned(), LIMIT + 1));
        }

        assert_eq!(identities(&[&p, &c]).await, before, "{verb}");
        stop(vec![p, c]).await;
    }
}

/// A body of hand-made frames.
struct Frames(VecDeque<hyper::body::Frame<Bytes>>);

impl hyper::body::Body for Frames {
    type Data = Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, tonic::Status>>> {
        Poll::Ready(self.get_mut().0.pop_front().map(Ok))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_empty()
    }
}

fn frames(frames: Vec<hyper::body::Frame<Bytes>>) -> tonic::body::Body {
    tonic::body::Body::new(Frames(frames.into()))
}

fn data(bytes: &Bytes) -> hyper::body::Frame<Bytes> {
    hyper::body::Frame::data(bytes.clone())
}

/// A gRPC message of `length` bytes: its prefix, then `length` bytes.
fn message(length: u32) -> Vec<u8> {
    let mut message = prefix(length);
    message.resize(5 + length as usize, 1);
    message
}

fn prefix(length: u32) -> Vec<u8> {
    let mut prefix = vec![0u8];
    prefix.extend_from_slice(&length.to_be_bytes());
    prefix
}

async fn next(body: &mut Limited) -> Option<Result<hyper::body::Frame<Bytes>, tonic::Status>> {
    std::future::poll_fn(|cx| hyper::body::Body::poll_frame(Pin::new(&mut *body), cx)).await
}

/// The status in a trailers frame.
fn status_of(frame: hyper::body::Frame<Bytes>) -> tonic::Status {
    let trailers = frame.into_trailers().expect("trailers");
    tonic::Status::from_header_map(&trailers).expect("a status in the trailers")
}

// Test 79. The parser: a prefix split across two frames at every point, a
// message across many frames, several messages in one frame with the last
// above the limit, and trailers after data. Frames pass as they came, not
// copied; the messages before a refused one are copied out of its frame, so
// they do not keep the refused message's memory.
#[tokio::test]
async fn the_parser_follows_the_framing_across_frames() {
    const SMALL: u32 = 100;
    let refusal_text = "a message on a link is at most 100 bytes";

    // A message, then one above the limit, split at every point.
    let first = message(10);
    let mut stream = first.clone();
    stream.extend_from_slice(&prefix(SMALL + 1));
    stream.extend_from_slice(&[9; 3]);
    for split in 0..=stream.len() {
        let (one, two) = stream.split_at(split);
        let mut framing = Framing::default();
        let found = Oversized {
            at: first.len(),
            length: SMALL + 1,
        };

        if split >= first.len() + 5 {
            assert_eq!(framing.scan(one, SMALL), Some(found), "split at {split}");
            continue;
        }
        assert_eq!(framing.scan(one, SMALL), None, "split at {split}");
        let at = first.len().saturating_sub(split);
        let found = Oversized { at, ..found };
        assert_eq!(framing.scan(two, SMALL), Some(found), "split at {split}");
    }

    // Messages of exactly the limit and empty ones, split at every point.
    let mut fits = message(SMALL);
    fits.extend_from_slice(&message(0));
    fits.extend_from_slice(&message(SMALL));
    for split in 0..=fits.len() {
        let (one, two) = fits.split_at(split);
        let mut framing = Framing::default();
        assert_eq!(framing.scan(one, SMALL), None, "split at {split}");
        assert_eq!(framing.scan(two, SMALL), None, "split at {split}");
        assert_eq!(
            framing.scan(&message(SMALL + 1), SMALL).map(|o| o.at),
            Some(0)
        );
    }

    // Several messages in one frame, the last above the limit: the complete
    // ones go on as a copy, then the call ends. A request makes its refusal
    // when it finds the message.
    let mut packed = message(10);
    packed.extend_from_slice(&message(20));
    let complete = packed.len();
    packed.extend_from_slice(&prefix(SMALL + 1));
    packed.extend_from_slice(&[9; 5]);
    let packed = Bytes::from(packed);
    for request in [false, true] {
        let refusal = Refusal::default();
        let inner = frames(vec![data(&packed)]);
        let mut body = match request {
            true => Limited::request(inner, SMALL, Way::Send, refusal.clone()),
            false => Limited::response(inner, SMALL, Way::Receive, refusal.clone()),
        };

        let cut = next(&mut body).await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(&cut[..], &packed[..complete]);
        assert_ne!(cut.as_ptr(), packed.as_ptr(), "a view into the frame");
        assert_eq!(refusal.status().is_some(), request);
        assert!(!hyper::body::Body::is_end_stream(&body));

        let status = match next(&mut body).await.unwrap() {
            Ok(frame) => status_of(frame),
            Err(status) => status,
        };
        assert_eq!(status.code(), tonic::Code::ResourceExhausted);
        let verb = if request { "send" } else { "receive" };
        let text = format!("refused to {verb} a message of 101 bytes: {refusal_text}");
        assert_eq!(status.message(), text);
        // A request makes the refusal of its call; a response only ends.
        assert_eq!(refusal.status().is_some(), request);
        assert!(next(&mut body).await.is_none());
        assert!(hyper::body::Body::is_end_stream(&body));
    }

    // A message of exactly the limit across one-byte frames, a small one,
    // then trailers: everything passes, frame by frame.
    let long = message(SMALL);
    let mut sent = Vec::new();
    for byte in &long {
        sent.push(Bytes::from(vec![*byte]));
    }
    sent.push(Bytes::from(message(3)));
    let mut input = Vec::new();
    for bytes in &sent {
        input.push(data(bytes));
    }
    let mut trailers = tonic::codegen::http::HeaderMap::new();
    trailers.insert("grpc-status", "0".parse().unwrap());
    input.push(hyper::body::Frame::trailers(trailers.clone()));

    let mut body = Limited::response(frames(input), SMALL, Way::Receive, Refusal::default());
    for bytes in &sent {
        let frame = next(&mut body).await.unwrap().unwrap().into_data().unwrap();
        assert_eq!((&frame[..], frame.as_ptr()), (&bytes[..], bytes.as_ptr()));
    }
    let last = next(&mut body).await.unwrap().unwrap();
    assert_eq!(last.into_trailers().unwrap(), trailers);
    assert!(next(&mut body).await.is_none());

    // A prefix split across frames: the frame with its first bytes passes,
    // the next one is refused from its start.
    let mut one = message(10);
    one.extend_from_slice(&prefix(SMALL + 1)[..2]);
    let one = Bytes::from(one);
    let mut two = prefix(SMALL + 1)[2..].to_vec();
    two.extend_from_slice(&[9; 50]);
    let two = Bytes::from(two);
    let inner = frames(vec![data(&one), data(&two)]);
    let mut body = Limited::response(inner, SMALL, Way::Send, Refusal::default());
    let passed = next(&mut body).await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(passed, one);
    let status = status_of(next(&mut body).await.unwrap().unwrap());
    let text = format!("refused to send a message of 101 bytes: {refusal_text}");
    assert_eq!(status.message(), text);

    // The request's refusal ends the response of its call, before its data.
    let refusal = Refusal::default();
    let request = frames(vec![hyper::body::Frame::data(Bytes::from(message(
        SMALL + 1,
    )))]);
    let mut request = Limited::request(request, SMALL, Way::Receive, refusal.clone());
    let mut response = Limited::response(
        frames(vec![data(&Bytes::from(message(3)))]),
        SMALL,
        Way::Send,
        refusal,
    );
    assert!(next(&mut request).await.unwrap().is_err());
    let status = status_of(next(&mut response).await.unwrap().unwrap());
    let text = format!("refused to receive a message of 101 bytes: {refusal_text}");
    assert_eq!(status.message(), text);
    assert!(next(&mut response).await.is_none());
}

// Test 80. Exactly the limit passes, both ways on the link, unary and in a
// stream; one byte more is refused. A request of exactly the limit reaches
// the handler, whose reply then carries more than the limit.
#[tokio::test]
async fn exactly_the_limit_passes() {
    let (p, c) = pair(LIMIT, LIMIT).await;
    let before = identities(&[&p, &c]).await;

    // (the client, the serving engine's lab, the caller and its direction)
    let ways = [
        (c.client(A_GUID).await, &p.lab, C_GUID, Direction::Accepted),
        (p.client(C_GUID).await, &c.lab, A_GUID, Direction::Dialled),
    ];
    for (mut client, lab, caller, direction) in ways {
        let reply_len = |payload| len(&reply(payload, caller, direction));
        let exact = largest(LIMIT, reply_len);
        assert_eq!(reply_len(exact), LIMIT);

        let answer = echo(&mut client, exact).await.unwrap();
        assert_eq!(len(&answer), LIMIT);
        let err = echo(&mut client, exact + 1).await.unwrap_err();
        assert_eq!(refused(err), ("send".to_owned(), LIMIT + 1));

        let request_len = |payload| len(&echo_request(payload));
        let exact = largest(LIMIT, request_len);
        assert_eq!(request_len(exact), LIMIT);
        let ran = lab.request_ids().len();
        let err = echo(&mut client, exact).await.unwrap_err();
        assert_eq!(refused(err), ("send".to_owned(), reply_len(exact)));
        assert_eq!(lab.request_ids().len(), ran + 1, "the handler did not run");
        let err = echo(&mut client, exact + 1).await.unwrap_err();
        assert_eq!(refused(err), ("send".to_owned(), LIMIT + 1));
        assert_eq!(lab.request_ids().len(), ran + 1, "the handler ran");

        let (arrived, err) = count(&mut client, u64::MAX, EDGE_PAYLOAD).await;
        assert_eq!(arrived, EDGE_PASSED);
        assert_eq!(refused(err.unwrap()), ("send".to_owned(), LIMIT + 1));
        let (arrived, err) = count(&mut client, EDGE_PASSED, EDGE_PAYLOAD).await;
        assert_eq!((arrived, err.is_none()), (EDGE_PASSED, true));
    }

    assert_eq!(identities(&[&p, &c]).await, before);
    stop(vec![p, c]).await;
}

// Test 81. A call passed on by M, the middle engine of P, M and C: a request
// above the limit refused where P sends it, where M receives it (P's limit
// raised) and where C receives it (P's and M's raised); a response above
// the limit refused where C sends it, where M receives it (C's raised) and
// where P receives it (C's and M's raised). P reads the same code and a text
// that names the limit; no engine's link changes.
#[tokio::test]
async fn a_passed_call_is_refused_alike() {
    let requests = [
        ([LIMIT, LIMIT, LIMIT], "send"),
        ([MIB, LIMIT, LIMIT], "receive"),
        ([MIB, MIB, LIMIT], "receive"),
    ];
    for (limits, verb) in requests {
        let (p, m, c) = chain(limits).await;
        let before = identities(&[&p, &m, &c]).await;

        let mut to_c = p.client(C_GUID).await;
        let err = echo(&mut to_c, LARGE).await.unwrap_err();
        let expected = (verb.to_owned(), len(&echo_request(LARGE)));
        assert_eq!(refused(err), expected, "{limits:?}");
        assert_eq!(c.lab.request_ids(), Vec::new(), "{limits:?}");

        assert_eq!(identities(&[&p, &m, &c]).await, before, "{limits:?}");
        stop(vec![p, m, c]).await;
    }

    let responses = [
        ([LIMIT, LIMIT, LIMIT], "send"),
        ([LIMIT, LIMIT, MIB], "receive"),
        ([LIMIT, MIB, MIB], "receive"),
    ];
    for (limits, verb) in responses {
        let (p, m, c) = chain(limits).await;
        let before = identities(&[&p, &m, &c]).await;

        let mut to_c = p.client(C_GUID).await;
        let (arrived, err) = count(&mut to_c, u64::MAX, EDGE_PAYLOAD).await;
        assert_eq!(arrived, EDGE_PASSED, "{limits:?}");
        assert_eq!(refused(err.unwrap()), (verb.to_owned(), LIMIT + 1));

        assert_eq!(identities(&[&p, &m, &c]).await, before, "{limits:?}");
        stop(vec![p, m, c]).await;
    }
}

// Test 82. While calls are refused, a delayed echo and a stream on the same
// link run on and complete. A refused call marked `Repeat::Safe` runs once,
// whether its request or its reply was refused.
#[tokio::test]
async fn other_calls_go_on_and_a_refused_call_is_not_repeated() {
    let (p, c) = pair(LIMIT, LIMIT).await;
    let before = identities(&[&p, &c]).await;

    let mut slow = c.client(A_GUID).await;
    let delayed = tokio::spawn(async move {
        let request = pb::EchoRequest {
            payload: b"slow".to_vec().into(),
            delay_ms: 500,
        };
        slow.echo(request).await
    });
    let mut streaming = c.client(A_GUID).await;
    let stream = tokio::spawn(async move {
        let request = pb::CountRequest {
            count: 200,
            size: 1024,
            pause_ms: 2,
        };
        let mut stream = streaming.count(request).await?.into_inner();
        let mut seq = 0;
        while stream.message().await?.is_some() {
            seq += 1;
        }
        Ok::<u64, tonic::Status>(seq)
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut to_p = c.client(A_GUID).await;
    for _ in 0..3 {
        let err = echo(&mut to_p, LARGE).await.unwrap_err();
        assert_eq!(refused(err).0, "send");
        let (arrived, err) = count(&mut to_p, u64::MAX, EDGE_PAYLOAD).await;
        assert_eq!(arrived, EDGE_PASSED);
        assert_eq!(refused(err.unwrap()).0, "send");
    }
    assert!(!delayed.is_finished() && !stream.is_finished());

    let answer = delayed.await.unwrap().unwrap().into_inner();
    assert_eq!(&answer.payload[..], b"slow");
    assert_eq!(stream.await.unwrap().unwrap(), 200);

    // (the payload, the length of the refused request, the handler runs
    // it); the reply carries the time the handler has, so its length is
    // only known to be above the limit.
    let request_len = len(&echo_request(LARGE));
    let reply_payload = LIMIT as usize - 32;
    for (payload, request, handled) in [(LARGE, Some(request_len), 0), (reply_payload, None, 1)] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let ran = p.lab.request_ids().len();
        let outcome = c
            .manager
            .call(A_GUID, WITHIN, Repeat::Safe, |channel| {
                attempts.fetch_add(1, Ordering::Relaxed);
                async move {
                    let mut client = pb::lab_client::LabClient::new(channel);
                    client.echo(echo_request(payload)).await
                }
            })
            .await;

        let (verb, length) = refused(outcome.unwrap_err());
        assert_eq!(verb, "send");
        match request {
            Some(request) => assert_eq!(length, request),
            None => assert!(length > LIMIT, "{length}"),
        }
        assert_eq!(attempts.load(Ordering::Relaxed), 1, "{payload}");
        assert_eq!(p.lab.request_ids().len(), ran + handled, "{payload}");
    }

    assert_eq!(identities(&[&p, &c]).await, before);
    stop(vec![p, c]).await;
}
