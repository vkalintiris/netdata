//! The account of a link's received messages, tests 77 to 90. A message larger than
//! the part of its link ends its call with `RESOURCE_EXHAUSTED` in each of
//! the four places the link checks it (the calling side on what it sends and
//! receives, the serving side on what it receives and sends), and the link
//! stays the same link; a message that fits waits for room; an engine that
//! passes a call on charges and checks nothing. Managers in one process over
//! loopback TCP, each serving the lab service; the parser and the body
//! wrapper alone with hand-made frames.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tonic::codegen::Bytes;

use super::link::LabClient;
use super::manager::node;
use super::relay::{A_GUID, B_GUID, C_GUID, Engine};
use super::*;
use crate::account::{Account, Part};
use crate::lab::pb;
use crate::limit::{Framing, Limited, Refusal, Step, Way};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
/// The part of a link in the refusal tests.
const LIMIT: u32 = 64 * 1024;
/// A part far above every message of the refusal tests.
const LARGE_PART: u32 = 1024 * 1024;
/// A `Count` payload whose messages are 65 534 bytes (sequence number 0),
/// exactly `LIMIT` (1 to 127) and one byte above it (128 and on).
const EDGE_PAYLOAD: u32 = 65_530;
/// The messages of an `EDGE_PAYLOAD` stream that pass.
const EDGE_PASSED: u64 = 128;
/// A payload whose `Echo` request is above `LIMIT`.
const LARGE: usize = 100_000;
/// The time any call of these tests has.
const WITHIN: Duration = Duration::from_secs(5);
/// The part and the account of the tests of waiting.
const SMALL_PART: usize = MIB;
/// The payload of a message of which one fits `SMALL_PART` and two do not.
const HALF_AND_MORE: usize = 700 * KIB;

/// A parent P and a child C that dialled it, whose parts (and accounts) are
/// the sizes given.
async fn pair(parent: u32, child: u32) -> (Engine, Engine) {
    let p = Engine::configured(A_GUID, parent as usize, parent as usize).await;
    let mut c = Engine::configured(C_GUID, child as usize, child as usize).await;

    c.dial(&p).await;
    (p, c)
}

/// A chain P, M, C, each the parent of the next, whose parts (and accounts)
/// are the sizes given. P routes C through M.
async fn chain(parts: [u32; 3]) -> (Engine, Engine, Engine) {
    let p = Engine::configured(A_GUID, parts[0] as usize, parts[0] as usize).await;
    let mut m = Engine::configured(B_GUID, parts[1] as usize, parts[1] as usize).await;
    let mut c = Engine::configured(C_GUID, parts[2] as usize, parts[2] as usize).await;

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

/// The verb, the length and the bound a refusal names; panics on any other
/// outcome.
fn refused(err: CallError) -> (String, u32, u32) {
    let CallError::Service(status) = err else {
        panic!("expected the refusal, got {err:?}");
    };
    assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{status:?}");

    let text = status.message();
    let words = text
        .strip_prefix("refused to ")
        .and_then(|rest| rest.split_once(" a message of "))
        .and_then(|(verb, rest)| Some((verb, rest.split_once(" bytes: ")?)))
        .and_then(|(verb, (length, rest))| {
            let bound = rest
                .strip_prefix("the messages of a link may hold at most ")?
                .strip_suffix(" bytes")?;
            Some((verb, length, bound))
        });
    let Some((verb, length, bound)) = words else {
        panic!("not the text of a refusal: {text}");
    };

    (
        verb.to_owned(),
        length.parse().unwrap(),
        bound.parse().unwrap(),
    )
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

fn count_request(count: u64, size: usize) -> pb::CountRequest {
    pb::CountRequest {
        count,
        size: size as u32,
        pause_ms: 0,
    }
}

/// A `Count` stream read to its end or to its first error: the messages that
/// arrived, in order, and the error.
async fn count(client: &mut LabClient, count: u64, size: u32) -> (u64, Option<CallError>) {
    let read = async {
        let mut stream = match client.count(count_request(count, size as usize)).await {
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

/// The account of the messages an engine receives.
fn account(engine: &Engine) -> Account {
    engine.manager.account().expect("the manager lives")
}

/// Waits until the account of `engine` holds `bytes`.
async fn holds(engine: &Engine, bytes: u64) {
    let account = account(engine);
    let start = tokio::time::Instant::now();
    while account.used() != bytes {
        assert!(
            start.elapsed() < WITHIN,
            "{} holds {} bytes, not {bytes}",
            engine.guid,
            account.used()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until the account of `engine` holds nothing.
async fn empty(engine: &Engine) {
    holds(engine, 0).await;
}

/// The length of the `Count` message number `seq` of `size` bytes.
fn count_len(seq: u64, size: usize) -> u64 {
    let chunk = pb::CountChunk {
        seq,
        payload: vec![0u8; size].into(),
    };
    u64::from(len(&chunk))
}

async fn stop(engines: Vec<Engine>) {
    for engine in engines {
        engine.stop().await;
    }
}

// Test 77. A request above the part, refused by the calling side that would
// send it (default parts on both sides) or by the serving side that receives
// it (the child's part raised). The handler of the unary call does not run,
// and both engines keep the same link.
#[tokio::test]
async fn a_request_above_the_part_is_refused() {
    for (child_part, verb) in [(LIMIT, "send"), (LARGE_PART, "receive")] {
        let (p, c) = pair(LIMIT, child_part).await;
        let before = identities(&[&p, &c]).await;

        let mut to_p = c.client(A_GUID).await;
        let err = echo(&mut to_p, LARGE).await.unwrap_err();
        let expected = (verb.to_owned(), len(&echo_request(LARGE)), LIMIT);

        assert_eq!(refused(err), expected);
        assert_eq!(p.lab.request_ids(), Vec::new(), "the handler ran ({verb})");
        assert_eq!(identities(&[&p, &c]).await, before, "{verb}");
        stop(vec![p, c]).await;
    }
}

// Test 78. A response above the part, refused by the serving side that would
// send it (default parts) or by the calling side that receives it (the
// parent's part raised): a unary reply, and a stream after 128 messages,
// which arrive first. Ten refused streams in a row, more than the eight
// calls a link carries at once, all end: the refusal ended each stream at
// both ends, and the handler's stream at the serving side.
#[tokio::test]
async fn a_response_above_the_part_is_refused() {
    for (parent_part, verb) in [(LIMIT, "send"), (LARGE_PART, "receive")] {
        let (p, c) = pair(parent_part, LIMIT).await;
        let before = identities(&[&p, &c]).await;
        let mut to_p = c.client(A_GUID).await;

        // The request fits; the reply has the payload and more.
        let payload = LIMIT as usize - 32;
        let err = echo(&mut to_p, payload).await.unwrap_err();
        let expected = len(&reply(payload, C_GUID, Direction::Accepted));
        assert!(expected > LIMIT);
        assert_eq!(refused(err), (verb.to_owned(), expected, LIMIT));
        assert_eq!(p.lab.request_ids().len(), 1, "the handler did not run");

        let counted = p.lab.counted();
        let (arrived, err) = count(&mut to_p, u64::MAX, EDGE_PAYLOAD).await;
        assert_eq!(arrived, EDGE_PASSED, "{verb}");
        assert_eq!(refused(err.unwrap()), (verb.to_owned(), LIMIT + 1, LIMIT));
        if verb == "send" {
            // The handler's stream was dropped at the refused message.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(p.lab.counted() - counted, EDGE_PASSED + 1);
        }

        for _ in 0..10 {
            let (arrived, err) = count(&mut to_p, u64::MAX, EDGE_PAYLOAD).await;
            assert_eq!(arrived, EDGE_PASSED, "{verb}");
            assert_eq!(refused(err.unwrap()), (verb.to_owned(), LIMIT + 1, LIMIT));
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

type Polled = Poll<Option<Result<hyper::body::Frame<Bytes>, tonic::Status>>>;

/// One poll of `body`, with a waker that does nothing.
fn poll(body: &mut Limited) -> Polled {
    let mut cx = Context::from_waker(Waker::noop());
    hyper::body::Body::poll_frame(Pin::new(body), &mut cx)
}

/// The data of the next frame, which must be ready.
fn ready_data(body: &mut Limited) -> Bytes {
    match poll(body) {
        Poll::Ready(Some(Ok(frame))) => frame.into_data().expect("data"),
        other => panic!("expected data, got {other:?}"),
    }
}

async fn next(body: &mut Limited) -> Option<Result<hyper::body::Frame<Bytes>, tonic::Status>> {
    std::future::poll_fn(|cx| hyper::body::Body::poll_frame(Pin::new(&mut *body), cx)).await
}

/// The status in a trailers frame.
fn status_of(frame: hyper::body::Frame<Bytes>) -> tonic::Status {
    let trailers = frame.into_trailers().expect("trailers");
    tonic::Status::from_header_map(&trailers).expect("a status in the trailers")
}

/// The boundaries the framing finds in `chunks`, read one after the other,
/// as places in the whole stream: (the byte that completes a prefix, the
/// length it states) and the end of each message.
fn boundaries(chunks: &[&[u8]]) -> (Vec<(usize, u32)>, Vec<usize>) {
    let mut framing = Framing::default();
    let (mut prefixes, mut ends) = (Vec::new(), Vec::new());
    let mut offset = 0;

    for chunk in chunks {
        let mut at = 0;
        loop {
            match framing.step(chunk, at) {
                Step::End => break,
                Step::Ended(end) => {
                    ends.push(offset + end);
                    at = end;
                }
                Step::Prefix { at: last, length } => {
                    prefixes.push((offset + last, length));
                    if framing.admit(length) {
                        ends.push(offset + last + 1);
                    }
                    at = last + 1;
                }
            }
        }
        offset += chunk.len();
    }
    (prefixes, ends)
}

// Test 79. The parser and the body wrapper. The framing finds every prefix
// and every end of a message wherever the frames split. A received message
// above a quarter of the window is charged at the byte that completes its
// prefix, before that byte goes on, and released at the next poll after its
// last byte went on; one that does not fit waits with its frame held back,
// and goes on once room is released; a body dropped while it waits leaves
// nothing charged. A smaller message, and anything sent, is not charged and
// never waits. A message above the part is refused at its prefix: the
// complete messages before it go on as a copy.
#[tokio::test]
async fn the_parser_and_the_body_follow_the_framing_and_the_part() {
    const SMALL: u32 = 100;
    let refusal_text = "the messages of a link may hold at most 100 bytes";
    // A part of 100 bytes; messages of 40 bytes or less are not charged.
    let config = LinkConfig {
        message_part: SMALL as usize,
        call_window: 160,
        ..LinkConfig::default()
    };

    // Messages of 10, 0 and 100 bytes, split into two frames at every point.
    let mut stream = message(10);
    stream.extend_from_slice(&message(0));
    stream.extend_from_slice(&message(SMALL));
    let expected = (vec![(4, 10), (19, 0), (24, SMALL)], vec![15, 20, 125]);
    for split in 0..=stream.len() {
        let (one, two) = stream.split_at(split);
        assert_eq!(boundaries(&[one, two]), expected, "split at {split}");
    }

    // Receiving: two messages of 60 bytes in one frame, on a part of 100.
    // The first is charged and goes on with four bytes of the second's
    // prefix; the second waits until the first is released at the next
    // poll. The data goes on as views into the frame, not copied.
    let part = Part::alone(&config);
    let mut two = message(60);
    two.extend_from_slice(&message(60));
    let two = Bytes::from(two);
    let mut body = Limited::response(
        frames(vec![data(&two)]),
        part.clone(),
        Way::Receive,
        Refusal::default(),
        None,
    );
    let first = ready_data(&mut body);
    assert_eq!((&first[..], first.as_ptr()), (&two[..69], two.as_ptr()));
    assert_eq!(part.used(), 60);
    let second = ready_data(&mut body);
    assert_eq!(&second[..], &two[69..]);
    assert_eq!(part.used(), 60);
    assert!(matches!(poll(&mut body), Poll::Ready(None)));
    assert_eq!(part.used(), 0);

    // Two bodies on one part: Y waits while X holds a message whose last
    // byte has not arrived, and goes on once X has released it. Z, which
    // waits behind Y, gives up its wait; nothing of it stays. W's message
    // of 30 bytes is not charged and goes on at once.
    let part = Part::alone(&config);
    let whole = message(60);
    let (head, tail) = whole.split_at(40);
    let receive = |input: Vec<hyper::body::Frame<Bytes>>| {
        Limited::response(
            frames(input),
            part.clone(),
            Way::Receive,
            Refusal::default(),
            None,
        )
    };
    let mut x = receive(vec![
        data(&Bytes::copy_from_slice(head)),
        data(&Bytes::copy_from_slice(tail)),
    ]);
    let mut y = receive(vec![data(&Bytes::from(message(60)))]);
    let mut z = receive(vec![data(&Bytes::from(message(50)))]);
    let small = Bytes::from(message(30));
    let mut w = receive(vec![data(&small)]);
    assert_eq!(&ready_data(&mut x)[..], head);
    assert_eq!(part.used(), 60);
    // The first four bytes of a prefix go on; the decoder reserves nothing
    // before the fifth.
    assert_eq!(&ready_data(&mut y)[..], &whole[..4]);
    assert!(poll(&mut y).is_pending());
    assert_eq!(&ready_data(&mut z)[..], &prefix(50)[..4]);
    assert!(poll(&mut z).is_pending(), "Z went before Y, which waits");
    assert_eq!(&ready_data(&mut w)[..], &small[..]);
    assert!(matches!(poll(&mut w), Poll::Ready(None)));
    assert_eq!(part.used(), 60);
    drop(z);
    assert_eq!(&ready_data(&mut x)[..], tail);
    assert_eq!(part.used(), 60);
    assert!(matches!(poll(&mut x), Poll::Ready(None)));
    assert_eq!(part.used(), 60, "Y was granted its message");
    assert_eq!(&ready_data(&mut y)[..], &whole[4..]);
    drop((x, y));
    assert_eq!((part.used(), part.account().used()), (0, 0));

    // Sending: nothing is charged, also beyond the part's room.
    let part = Part::alone(&config);
    let chunk = Bytes::from(message(95));
    let input = vec![data(&chunk), data(&chunk), data(&chunk)];
    let mut body = Limited::request(frames(input), part.clone(), Way::Send, Refusal::default());
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.push(ready_data(&mut body));
    }
    assert_eq!((sent, part.used()), (vec![chunk.clone(); 3], 0));
    assert!(matches!(poll(&mut body), Poll::Ready(None)));

    // Several messages in one frame, the last above the part: the complete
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
        let part = Part::alone(&config);
        let mut body = match request {
            true => Limited::request(inner, part, Way::Send, refusal.clone()),
            false => Limited::response(inner, part, Way::Receive, refusal.clone(), None),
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

    // A message of exactly the part across one-byte frames, a small one,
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

    let part = Part::alone(&config);
    let mut body = Limited::response(frames(input), part, Way::Receive, Refusal::default(), None);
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
    let part = Part::alone(&config);
    let mut body = Limited::response(inner, part, Way::Send, Refusal::default(), None);
    let passed = next(&mut body).await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(passed, one);
    let status = status_of(next(&mut body).await.unwrap().unwrap());
    let text = format!("refused to send a message of 101 bytes: {refusal_text}");
    assert_eq!(status.message(), text);

    // The request's refusal ends the response of its call, before its data.
    let refusal = Refusal::default();
    let part = Part::alone(&config);
    let request = frames(vec![hyper::body::Frame::data(Bytes::from(message(
        SMALL + 1,
    )))]);
    let mut request = Limited::request(request, part.clone(), Way::Receive, refusal.clone());
    let mut response = Limited::response(
        frames(vec![data(&Bytes::from(message(3)))]),
        part,
        Way::Send,
        refusal,
        None,
    );
    assert!(next(&mut request).await.unwrap().is_err());
    let status = status_of(next(&mut response).await.unwrap().unwrap());
    let text = format!("refused to receive a message of 101 bytes: {refusal_text}");
    assert_eq!(status.message(), text);
    assert!(next(&mut response).await.is_none());
}

// Test 80. Exactly the part passes, both ways on the link, unary and in a
// stream; one byte more is refused. A request of exactly the part reaches
// the handler, whose reply then carries more than the part.
#[tokio::test]
async fn exactly_the_part_passes() {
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
        assert_eq!(refused(err), ("send".to_owned(), LIMIT + 1, LIMIT));

        let request_len = |payload| len(&echo_request(payload));
        let exact = largest(LIMIT, request_len);
        assert_eq!(request_len(exact), LIMIT);
        let ran = lab.request_ids().len();
        let err = echo(&mut client, exact).await.unwrap_err();
        assert_eq!(refused(err), ("send".to_owned(), reply_len(exact), LIMIT));
        assert_eq!(lab.request_ids().len(), ran + 1, "the handler did not run");
        let err = echo(&mut client, exact + 1).await.unwrap_err();
        assert_eq!(refused(err), ("send".to_owned(), LIMIT + 1, LIMIT));
        assert_eq!(lab.request_ids().len(), ran + 1, "the handler ran");

        let (arrived, err) = count(&mut client, u64::MAX, EDGE_PAYLOAD).await;
        assert_eq!(arrived, EDGE_PASSED);
        assert_eq!(refused(err.unwrap()), ("send".to_owned(), LIMIT + 1, LIMIT));
        let (arrived, err) = count(&mut client, EDGE_PASSED, EDGE_PAYLOAD).await;
        assert_eq!((arrived, err.is_none()), (EDGE_PASSED, true));
    }

    assert_eq!(identities(&[&p, &c]).await, before);
    stop(vec![p, c]).await;
}

// Test 81. A call passed on by M, the middle engine of P, M and C, is
// refused only at its ends, by the part of the engine there: a request
// above the part where P sends it or where C receives it, a response where C
// sends it or where P receives it. M checks nothing: with a part smaller
// than the message, a call whose ends allow the message passes through it.
// P reads the same code and a text that names the bound of the end that
// refused; no engine's link changes.
#[tokio::test]
async fn a_passed_call_is_refused_only_at_its_ends() {
    let requests = [
        ([LIMIT, LIMIT, LIMIT], Some("send")),
        ([LARGE_PART, LARGE_PART, LIMIT], Some("receive")),
        ([LARGE_PART, LIMIT, LARGE_PART], None),
    ];
    for (parts, verb) in requests {
        let (p, m, c) = chain(parts).await;
        let before = identities(&[&p, &m, &c]).await;

        let mut to_c = p.client(C_GUID).await;
        let outcome = echo(&mut to_c, LARGE).await;
        match verb {
            Some(verb) => {
                let expected = (verb.to_owned(), len(&echo_request(LARGE)), LIMIT);
                assert_eq!(refused(outcome.unwrap_err()), expected, "{parts:?}");
                assert_eq!(c.lab.request_ids(), Vec::new(), "{parts:?}");
            }
            None => assert_eq!(outcome.unwrap().payload.len(), LARGE, "{parts:?}"),
        }

        assert_eq!(identities(&[&p, &m, &c]).await, before, "{parts:?}");
        stop(vec![p, m, c]).await;
    }

    let responses = [
        ([LIMIT, LIMIT, LIMIT], Some("send")),
        ([LIMIT, LARGE_PART, LARGE_PART], Some("receive")),
        ([LARGE_PART, LIMIT, LARGE_PART], None),
    ];
    for (parts, verb) in responses {
        let (p, m, c) = chain(parts).await;
        let before = identities(&[&p, &m, &c]).await;

        let mut to_c = p.client(C_GUID).await;
        match verb {
            Some(verb) => {
                let (arrived, err) = count(&mut to_c, u64::MAX, EDGE_PAYLOAD).await;
                assert_eq!(arrived, EDGE_PASSED, "{parts:?}");
                let expected = (verb.to_owned(), LIMIT + 1, LIMIT);
                assert_eq!(refused(err.unwrap()), expected, "{parts:?}");
            }
            None => {
                let (arrived, err) = count(&mut to_c, 200, EDGE_PAYLOAD).await;
                assert_eq!((arrived, err.is_none()), (200, true), "{parts:?}");
            }
        }

        assert_eq!(identities(&[&p, &m, &c]).await, before, "{parts:?}");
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
    // only known to be above the part.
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

        let (verb, length, _) = refused(outcome.unwrap_err());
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

// Test 83. With the default configuration, a message of 16 MiB passes as a
// request and as a response (an echo of 16 MiB, and a stream), directly from
// P to M and from P to C through M. The engines at the ends charge what they
// receive; M charges nothing while it passes a call on. Afterwards every
// engine holds nothing.
#[tokio::test]
async fn a_large_message_passes_directly_and_through_an_engine() {
    let (p, m, c) = super::relay::chain().await;
    let payload = 16 * MIB;
    // Every message of these calls carries the payload and a few bytes more.
    let message = payload as u64;

    // (the target, whether P, M and C are at an end of the calls); an end
    // receives a message, either the request or the replies.
    let cases = [(B_GUID, [true, true, false]), (C_GUID, [true, false, true])];
    for (target, ends) in cases {
        let sampler = Sampler::start(vec![account(&p), account(&m), account(&c)]);

        let mut client = p.client(target).await;
        let answer = echo(&mut client, payload).await.unwrap();
        assert_eq!(answer.payload.len(), payload, "{target}");
        let (arrived, err) = count(&mut client, 3, payload as u32).await;
        assert_eq!((arrived, err.is_none()), (3, true), "{target}");

        let peaks = sampler.stop().await;
        let engines = ["P", "M", "C"].into_iter().zip(ends);
        for ((engine, end), peak) in engines.zip(peaks) {
            match end {
                true => assert!(
                    peak >= message,
                    "{target}: {engine} held at most {peak} bytes"
                ),
                false => assert_eq!(peak, 0, "{target}: {engine} charged"),
            }
        }
        for engine in [&p, &m, &c] {
            empty(engine).await;
        }
    }
    stop(vec![p, m, c]).await;
}

/// Samples the most each account holds, until it is stopped.
struct Sampler {
    running: Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<Vec<u64>>,
}

impl Sampler {
    fn start(accounts: Vec<Account>) -> Sampler {
        let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let still = running.clone();
        let task = tokio::spawn(async move {
            let mut peaks = vec![0; accounts.len()];
            while still.load(Ordering::Relaxed) {
                for (peak, account) in peaks.iter_mut().zip(&accounts) {
                    *peak = account.used().max(*peak);
                }
                tokio::time::sleep(Duration::from_micros(100)).await;
            }
            peaks
        });
        Sampler { running, task }
    }

    async fn stop(self) -> Vec<u64> {
        self.running.store(false, Ordering::Relaxed);
        self.task.await.unwrap()
    }
}

/// A parent P whose part and account are `SMALL_PART`, and a child C with
/// the defaults that dialled it.
async fn small_parent() -> (Engine, Engine) {
    let p = Engine::configured(A_GUID, SMALL_PART, SMALL_PART).await;
    let mut c = Engine::new(C_GUID).await;

    c.dial(&p).await;
    (p, c)
}

/// A `Count` stream from `client` of messages of `HALF_AND_MORE` bytes,
/// after its response headers.
async fn half_and_more(client: &mut LabClient) -> tonic::Streaming<pb::CountChunk> {
    let request = count_request(u64::MAX, HALF_AND_MORE);
    let response = tokio::time::timeout(WITHIN, client.count(request)).await;
    response.unwrap().unwrap().into_inner()
}

/// A stream whose first message P read and holds: the charge of that
/// message stays until the stream is read again or dropped, and the next
/// message cannot fit beside it.
async fn holding(client: &mut LabClient) -> tonic::Streaming<pb::CountChunk> {
    let mut stream = half_and_more(client).await;
    let first = tokio::time::timeout(WITHIN, stream.message()).await;
    assert_eq!(first.unwrap().unwrap().unwrap().seq, 0);
    stream
}

// Test 84. A message that does not fit waits, and goes on when room is
// released. P's part is 1 MiB. Stream A holds its first message of 700 KiB;
// the first message of stream B cannot fit beside it and waits (P holds
// A's message only), until A is dropped.
#[tokio::test]
async fn a_message_that_does_not_fit_waits_until_room_is_released() {
    let (p, c) = small_parent().await;
    let mut to_c = p.client(C_GUID).await;
    let held = count_len(0, HALF_AND_MORE);

    let a = holding(&mut to_c).await;
    let mut b = half_and_more(&mut to_c).await;
    let first = tokio::spawn(async move {
        let first = b.message().await.unwrap().unwrap();
        (first.seq, b)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    holds(&p, held).await;
    assert!(!first.is_finished(), "B's message did not wait");

    drop(a);
    let (seq, b) = tokio::time::timeout(WITHIN, first).await.unwrap().unwrap();
    assert_eq!(seq, 0);
    holds(&p, held).await;

    drop(b);
    empty(&p).await;
    empty(&c).await;
    stop(vec![p, c]).await;
}

// Test 85. A waiting call ends at its deadline and leaves nothing charged:
// on the calling side (P's stream B, whose first message waits) and on the
// serving side (C's echo to P, whose request waits at P). P holds only A's
// message afterwards, and the echo's handler never ran.
#[tokio::test]
async fn a_waiting_call_ends_at_its_deadline_and_leaves_nothing() {
    let (p, c) = small_parent().await;
    let mut to_c = p.client(C_GUID).await;
    let held = count_len(0, HALF_AND_MORE);
    let a = holding(&mut to_c).await;

    let b = half_and_more(&mut to_c).await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let mut b = crate::with_deadline(b, deadline);
    let outcome = tokio::time::timeout(WITHIN, tokio_stream::StreamExt::next(&mut b)).await;
    assert!(
        matches!(outcome.unwrap(), Some(Err(CallError::DeadlineExceeded))),
        "B did not end at its deadline"
    );
    holds(&p, held).await;

    let outcome = c
        .manager
        .call(
            A_GUID,
            Duration::from_millis(500),
            Repeat::NotDelivered,
            |channel| async move {
                let mut client = pb::lab_client::LabClient::new(channel);
                client.echo(echo_request(HALF_AND_MORE)).await
            },
        )
        .await;
    assert!(
        matches!(outcome, Err(CallError::DeadlineExceeded)),
        "{outcome:?}"
    );
    holds(&p, held).await;
    assert_eq!(p.lab.request_ids(), Vec::new(), "the echo's handler ran");

    drop((a, b));
    empty(&p).await;
    empty(&c).await;
    stop(vec![p, c]).await;
}

// Test 86. A lost link leaves nothing charged. P holds stream A's message,
// P's stream B waits for room on the calling side, and C's echo to P waits
// for room on P's serving side. C stops dialling, which closes the link: B
// ends as a lost link at once, A ends with an error when it is read again,
// and then both engines hold nothing.
#[tokio::test]
async fn a_lost_link_leaves_nothing_charged() {
    let (p, c) = small_parent().await;
    let mut to_c = p.client(C_GUID).await;
    let mut a = holding(&mut to_c).await;

    let mut b = half_and_more(&mut to_c).await;
    let waiting = tokio::spawn(async move { b.message().await.map(|_| ()) });
    let mut to_p = c.client(A_GUID).await;
    let echo = tokio::spawn(async move { echo(&mut to_p, HALF_AND_MORE).await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished() && !echo.is_finished());

    c.undial();
    let ended = tokio::time::timeout(WITHIN, waiting)
        .await
        .unwrap()
        .unwrap();
    let err = ended.expect_err("B got a message");
    assert!(
        matches!(CallError::from(err), CallError::LinkLost),
        "B did not end as a lost link"
    );
    assert!(
        tokio::time::timeout(WITHIN, echo)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );

    empty(&c).await;
    let read = tokio::time::timeout(WITHIN, async {
        loop {
            match a.message().await {
                Ok(Some(_)) => {}
                Ok(None) => return None,
                Err(status) => return Some(status),
            }
        }
    });
    assert!(read.await.unwrap().is_some(), "A ended without an error");
    empty(&p).await;

    drop(a);
    stop(vec![p, c]).await;
}

// Test 87. One link at its part does not stop another link. P (account
// 4 MiB, part 1 MiB on each link) has two children, B and C. On the link to
// C, stream A holds a message and stream W waits behind it; on the link to
// B, a stream of twenty messages of 700 KiB arrives whole meanwhile, and W
// still waits.
#[tokio::test]
async fn one_link_at_its_part_does_not_stop_another() {
    let p = Engine::configured(A_GUID, 4 * SMALL_PART, SMALL_PART).await;
    let mut b = Engine::new(B_GUID).await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&p).await;
    c.dial(&p).await;
    let held = count_len(0, HALF_AND_MORE);

    let mut to_c = p.client(C_GUID).await;
    let a = holding(&mut to_c).await;
    let mut w = half_and_more(&mut to_c).await;
    let waiting = tokio::spawn(async move { w.message().await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(200)).await;
    holds(&p, held).await;

    let mut to_b = p.client(B_GUID).await;
    let (arrived, err) = count(&mut to_b, 20, HALF_AND_MORE as u32).await;
    assert_eq!((arrived, err.is_none()), (20, true));
    assert!(!waiting.is_finished(), "W did not wait for its link's part");
    holds(&p, held).await;

    drop(a);
    let ended = tokio::time::timeout(WITHIN, waiting)
        .await
        .unwrap()
        .unwrap();
    assert!(ended.is_ok(), "W did not go on");
    empty(&p).await;
    stop(vec![p, b, c]).await;
}

// Test 88. The two engines of a link send to each other at the same time,
// and each reads what it receives: P streams twenty messages of 400 KiB to
// C, and C twenty to P, on two calls at once, with parts of 1 MiB on both
// engines and no deadline. Every message arrives: what an engine sends is
// not charged, so it never takes the room of what it receives.
#[tokio::test]
async fn two_engines_sending_to_each_other_do_not_stall() {
    let p = Engine::configured(A_GUID, SMALL_PART, SMALL_PART).await;
    let mut c = Engine::configured(C_GUID, SMALL_PART, SMALL_PART).await;
    c.dial(&p).await;
    let size = 400 * KIB as u32;

    let mut to_c = p.client(C_GUID).await;
    let mut to_p = c.client(A_GUID).await;
    let from_c = tokio::spawn(async move { count(&mut to_c, 20, size).await });
    let from_p = tokio::spawn(async move { count(&mut to_p, 20, size).await });

    for read in [from_c, from_p] {
        let (arrived, err) = read.await.unwrap();
        assert_eq!((arrived, err.is_none()), (20, true));
    }
    stop(vec![p, c]).await;
}

/// An echo of `payload` bytes from `engine` to `target` through the manager,
/// with `within`; its reply carries the payload and less than 100 bytes more.
async fn echo_within(
    engine: &Engine,
    target: &str,
    payload: usize,
    within: Duration,
) -> Result<usize, CallError> {
    let outcome = engine
        .manager
        .call(target, within, Repeat::NotDelivered, |channel| async move {
            let mut client = pb::lab_client::LabClient::new(channel);
            client.echo(echo_request(payload)).await
        })
        .await;
    outcome.map(|reply| reply.into_inner().payload.len())
}

// Test 89. Stalled large sends do not stop other calls. P (account and
// parts of 1 MiB) sends an endless stream of 700 KiB messages to its child
// B, which never reads it. Meanwhile a small echo from P's other child C
// is answered in time, and so is a stream of twenty 700 KiB messages to C.
#[tokio::test]
async fn stalled_large_sends_do_not_stop_other_calls() {
    let p = Engine::configured(A_GUID, SMALL_PART, SMALL_PART).await;
    let mut b = Engine::new(B_GUID).await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&p).await;
    c.dial(&p).await;

    let mut to_p = b.client(A_GUID).await;
    let stalled = half_and_more(&mut to_p).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let answered = echo_within(&c, A_GUID, 1024, Duration::from_secs(2)).await;
    assert_eq!(answered.unwrap(), 1024, "the echo was not answered");
    let mut to_p = c.client(A_GUID).await;
    let (arrived, err) = count(&mut to_p, 20, HALF_AND_MORE as u32).await;
    assert_eq!((arrived, err.is_none()), (20, true));

    drop(stalled);
    stop(vec![p, b, c]).await;
}

// Test 90. A full account does not stop a message of 64 KiB or less. P
// (account and parts of 1 MiB) holds a message of 1 MiB less 32 KiB from
// its child C, and the next one waits. Echoes whose replies are about
// 60 KiB are answered in time, from C on the same link and from B on
// another.
#[tokio::test]
async fn a_full_account_does_not_stop_small_messages() {
    let p = Engine::configured(A_GUID, SMALL_PART, SMALL_PART).await;
    let mut b = Engine::new(B_GUID).await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&p).await;
    c.dial(&p).await;

    let mut to_c = p.client(C_GUID).await;
    let request = count_request(u64::MAX, SMALL_PART - 32 * KIB);
    let mut held = to_c.count(request).await.unwrap().into_inner();
    let first = tokio::time::timeout(WITHIN, held.message()).await;
    assert_eq!(first.unwrap().unwrap().unwrap().seq, 0);
    tokio::time::sleep(Duration::from_millis(200)).await;

    for target in [C_GUID, B_GUID] {
        let answered = echo_within(&p, target, 60 * KIB, Duration::from_secs(2)).await;
        assert_eq!(answered.unwrap(), 60 * KIB, "the echo from {target} waited");
    }

    drop(held);
    stop(vec![p, b, c]).await;
}
