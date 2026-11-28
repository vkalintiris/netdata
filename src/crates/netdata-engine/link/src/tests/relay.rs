//! Passing calls on, tests 40 to 48: managers in one process over loopback
//! TCP, each serving the lab service, each with a fixed router. A peer that
//! breaks a rule is a bare link made by hand, whose calls carry the metadata
//! the test gives them.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tonic::codegen::{Service, http};

use super::calls::ResetHold;
use super::link::LabClient;
use super::manager::{KeyCheck, Listener, dial_by_hand, follow, node, quick, target, until};
use super::*;
use crate::lab::LabService;
use crate::lab::pb;

const A_GUID: &str = "00000000-0000-4000-8000-0000000000a1";
const B_GUID: &str = "00000000-0000-4000-8000-0000000000b1";
const C_GUID: &str = "00000000-0000-4000-8000-0000000000c1";
const C2_GUID: &str = "00000000-0000-4000-8000-0000000000c2";
const D_GUID: &str = "00000000-0000-4000-8000-0000000000d1";
const RAW_GUID: &str = "00000000-0000-4000-8000-0000000000f1";
const UNKNOWN_GUID: &str = "00000000-0000-4000-8000-000000000099";

const KIB: usize = 1024;

/// A router whose routes the test sets.
#[derive(Default)]
struct Table(std::sync::Mutex<HashMap<String, String>>);

impl Router for Table {
    fn next_hop(&self, target: &str) -> Option<String> {
        self.0.lock().unwrap().get(target).cloned()
    }
}

/// One engine: a manager serving its own lab service, accepting links on a
/// listener, and dialling at most one parent.
struct Engine {
    guid: &'static str,
    manager: Manager,
    lab: LabService,
    table: Arc<Table>,
    listener: Listener,
    target: Option<tokio::sync::watch::Sender<Option<DialTarget>>>,
}

impl Engine {
    async fn new(guid: &'static str) -> Engine {
        Engine::serving(guid, LabService::routes).await
    }

    /// An engine whose routes `routes` makes from its lab service.
    async fn serving(
        guid: &'static str,
        routes: impl FnOnce(&LabService) -> tonic::service::Routes,
    ) -> Engine {
        let lab = LabService::new();
        let table = Arc::new(Table::default());
        let manager = Manager::new(node(guid), routes(&lab), table.clone(), quick());
        let listener = Listener::start(&manager).await;

        Engine {
            guid,
            manager,
            lab,
            table,
            listener,
            target: None,
        }
    }

    /// The next hop toward `target` is `next`.
    fn route(&self, target: &str, next: &str) {
        let mut table = self.table.0.lock().unwrap();
        table.insert(target.to_owned(), next.to_owned());
    }

    /// Dials `parent`, expecting its machine GUID, and waits for the link.
    async fn dial(&mut self, parent: &Engine) {
        let to = target(parent.listener.addr, Some(parent.guid));
        match &self.target {
            Some(targets) => targets.send(Some(to)).unwrap(),
            None => self.target = Some(follow(&self.manager, Some(to))),
        }
        linked(self, parent).await;
    }

    /// Stops dialling; the link dialled to the parent closes.
    fn undial(&self) {
        let targets = self.target.as_ref().expect("this engine dials no parent");
        targets.send(None).unwrap();
    }

    async fn client(&self, to: &str) -> LabClient {
        let channel = self.manager.channel(to, Duration::from_secs(1)).await;
        pb::lab_client::LabClient::new(channel.unwrap())
    }

    async fn stop(self) {
        self.listener.stop().await;
    }
}

/// Waits until `child` holds the link it dialled to `parent`, and `parent`
/// holds it too.
async fn linked(child: &Engine, parent: &Engine) {
    let within = Duration::from_secs(3);
    let (to_parent, to_child) = (parent.guid, child.guid);

    until(&child.manager, within, |links| {
        links
            .iter()
            .any(|l| l.peer.machine_guid == to_parent && l.direction == Direction::Dialled)
    })
    .await;
    until(&parent.manager, within, |links| {
        links
            .iter()
            .any(|l| l.peer.machine_guid == to_child && l.direction == Direction::Accepted)
    })
    .await;
}

/// Three engines in a chain, each the parent of the next: A, B, C. A routes
/// C through B; B routes C to C.
async fn chain() -> (Engine, Engine, Engine) {
    chain_to(Engine::new(C_GUID).await).await
}

/// A chain whose last engine is `c`.
async fn chain_to(mut c: Engine) -> (Engine, Engine, Engine) {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;

    b.dial(&a).await;
    c.dial(&b).await;
    a.route(C_GUID, B_GUID);
    b.route(C_GUID, C_GUID);
    (a, b, c)
}

/// An echo request with the metadata given, in order (a key given twice is
/// sent twice).
fn echo_request(
    metadata: &[(&'static str, &str)],
    delay_ms: u32,
) -> tonic::Request<pb::EchoRequest> {
    let mut request = tonic::Request::new(pb::EchoRequest {
        payload: b"x".to_vec().into(),
        delay_ms,
    });
    for (key, value) in metadata {
        request.metadata_mut().append(*key, value.parse().unwrap());
    }

    request
}

/// An echo with a delay, so that the lab service's counter of delayed echoes
/// shows whether a handler ran.
async fn echo_with(
    client: &mut LabClient,
    metadata: &[(&'static str, &str)],
) -> Result<pb::EchoReply, CallError> {
    let request = echo_request(metadata, 1);
    match client.echo(request).await {
        Ok(reply) => Ok(reply.into_inner()),
        Err(status) => Err(CallError::from(status)),
    }
}

async fn count(
    client: &mut LabClient,
    count: u64,
    size: usize,
) -> tonic::Streaming<pb::CountChunk> {
    let request = pb::CountRequest {
        count,
        size: size as u32,
        pause_ms: 0,
    };
    client.count(request).await.unwrap().into_inner()
}

// Test 40.
#[tokio::test]
async fn a_call_is_passed_down_a_chain() {
    let (a, b, c) = chain().await;

    let id = RequestId::new().to_string();
    let mut to_c = a.client(C_GUID).await;
    let reply = echo_with(&mut to_c, &[(REQUEST_ID_KEY, &id)])
        .await
        .unwrap();
    assert_eq!(&reply.payload[..], b"x");
    assert_eq!(reply.request_id, id);
    let expected = pb::Caller {
        machine_guid: B_GUID.into(),
        hostname: node(B_GUID).hostname,
        direction: pb::caller::Direction::Parent as i32,
        origin: A_GUID.into(),
        passed: true,
    };
    assert_eq!(reply.caller, Some(expected));

    // A direct call to the neighbour is not passed.
    let reply = echo_with(&mut a.client(B_GUID).await, &[]).await.unwrap();
    let expected = pb::Caller {
        machine_guid: A_GUID.into(),
        hostname: node(A_GUID).hostname,
        direction: pb::caller::Direction::Parent as i32,
        origin: A_GUID.into(),
        passed: false,
    };
    assert_eq!(reply.caller, Some(expected));

    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 41. A stream passed through B arrives whole and in order. Then A
// stops reading an endless stream: C stops producing once the windows of the
// two links are full, so B holds no more than flow control lets it.
#[tokio::test]
async fn a_passed_stream_arrives_whole_and_b_holds_no_backlog() {
    let (a, b, c) = chain().await;
    let mut to_c = a.client(C_GUID).await;

    let mut stream = count(&mut to_c, 1000, KIB).await;
    let mut seq = 0;
    while let Some(chunk) = stream.message().await.unwrap() {
        assert_eq!(chunk.seq, seq);
        assert_eq!(chunk.payload.len(), KIB);
        seq += 1;
    }
    assert_eq!(seq, 1000);

    let before = c.lab.counted();
    let mut stalled = count(&mut to_c, u64::MAX, 64 * KIB).await;
    stalled.message().await.unwrap().unwrap();

    // Settles once the windows are full; then nothing moves.
    let mut made = c.lab.counted() - before;
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let now = c.lab.counted() - before;
        if now == made {
            break;
        }
        made = now;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(c.lab.counted() - before, made, "C still produces");

    // Two stream windows of 256 KiB (A's from B, B's from C), one frame held
    // by B, and what C's encoder holds: about 1 MiB, never the stream.
    let bytes = made as usize * 64 * KIB;
    assert!(bytes <= 1536 * KIB, "{made} messages of 64 KiB were made");
    eprintln!("made {made} messages of 64 KiB while A did not read");

    drop(stalled);
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

/// Waits until a lab counter reads `n`.
async fn reaches(running: &mut tokio::sync::watch::Receiver<usize>, n: usize, within: Duration) {
    let reached = tokio::time::timeout(within, running.wait_for(|now| *now == n)).await;
    reached
        .unwrap_or_else(|_| panic!("the counter did not reach {n}"))
        .unwrap();
}

/// A `Hold` call, after its first message; `timeout` goes in the metadata
/// only, so the caller does not enforce it.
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

/// The error that ends a call in flight, within `within`.
async fn ends_with<T: std::fmt::Debug>(
    call: &mut tonic::Streaming<T>,
    within: Duration,
) -> CallError {
    let next = tokio::time::timeout(within, call.message()).await;
    match next.expect("the call did not end") {
        Ok(message) => panic!("expected an error, got {message:?}"),
        Err(status) => CallError::from(status),
    }
}

// Test 42. A's deadline ends a slow call at C, and C's handler is dropped. A
// call A drops ends C's handler. A deadline A only sends, without keeping it,
// is kept by the engines on the way.
#[tokio::test]
async fn deadlines_and_drops_reach_the_far_handler() {
    let (a, b, c) = chain().await;
    let mut to_c = a.client(C_GUID).await;

    let mut delayed = c.lab.delayed_echoes();
    let mut request = echo_request(&[], 5000);
    request.set_timeout(Duration::from_millis(200));
    let call = {
        let mut to_c = to_c.clone();
        tokio::spawn(async move { to_c.echo(request).await })
    };
    reaches(&mut delayed, 1, Duration::from_secs(1)).await;
    let err = CallError::from(call.await.unwrap().unwrap_err());
    assert!(matches!(err, CallError::DeadlineExceeded), "{err:?}");
    reaches(&mut delayed, 0, Duration::from_millis(300)).await;

    let mut holds = c.lab.holds();
    let call = hold(&mut to_c, None).await;
    reaches(&mut holds, 1, Duration::from_secs(1)).await;
    drop(call);
    reaches(&mut holds, 0, Duration::from_millis(300)).await;

    let mut call = hold(&mut to_c, Some("200m")).await;
    let err = ends_with(&mut call, Duration::from_secs(1)).await;
    assert!(matches!(err, CallError::DeadlineExceeded), "{err:?}");
    reaches(&mut holds, 0, Duration::from_millis(300)).await;

    // The link from A to B is still up and takes calls.
    echo_with(&mut a.client(B_GUID).await, &[]).await.unwrap();
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 43. No route at B, a route to a node B has no link to, and no route at
// C for a call B passes on (C's answer passes B unchanged): all are
// unreachable at A. Then a call to a reachable node works.
#[tokio::test]
async fn a_call_without_a_way_is_unreachable() {
    let (a, b, c) = chain().await;

    for target in [UNKNOWN_GUID, D_GUID, C2_GUID] {
        a.route(target, B_GUID);
    }
    b.route(D_GUID, D_GUID);
    b.route(C2_GUID, C_GUID);

    for target in [UNKNOWN_GUID, D_GUID, C2_GUID] {
        let err = echo_with(&mut a.client(target).await, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, CallError::Unreachable), "{target}: {err:?}");
    }

    // The caller's side: no route at A.
    let none = a.manager.channel(D_GUID, Duration::ZERO).await;
    assert!(none.is_ok(), "A routes D through B");
    let none = a.manager.channel("not a node", Duration::ZERO).await;
    assert!(matches!(none, Err(CallError::Unreachable)), "{none:?}");

    let reply = echo_with(&mut a.client(C_GUID).await, &[]).await.unwrap();
    assert!(reply.caller.unwrap().passed);
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 43, the caller's side: a route that appears while the caller waits,
// without any link changing, is seen at the end of the wait.
#[tokio::test]
async fn a_route_that_appears_during_the_wait_is_seen() {
    let (a, b, c) = chain().await;

    let started = tokio::time::Instant::now();
    let waiting = {
        let manager = a.manager.clone();
        tokio::spawn(async move { manager.channel(D_GUID, Duration::from_millis(300)).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    a.route(D_GUID, B_GUID);

    let channel = waiting.await.unwrap();
    assert!(channel.is_ok(), "{channel:?}");
    assert!(started.elapsed() >= Duration::from_millis(300));
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 44. The link from B to C goes while a unary call and then a stream is
// on it: A gets `LinkLost` both times, and its link to B stays as it was.
#[tokio::test]
async fn a_lost_link_below_is_link_lost() {
    let (a, b, mut c) = chain().await;
    let a_to_b = a.manager.links();

    let mut delayed = c.lab.delayed_echoes();
    let call = {
        let mut to_c = a.client(C_GUID).await;
        tokio::spawn(async move { to_c.echo(echo_request(&[], 5000)).await })
    };
    reaches(&mut delayed, 1, Duration::from_secs(1)).await;
    c.undial();
    let status = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("the unary call did not end")
        .unwrap()
        .unwrap_err();
    let err = CallError::from(status);
    assert!(matches!(err, CallError::LinkLost), "unary: {err:?}");

    c.dial(&b).await;
    let mut call = hold(&mut a.client(C_GUID).await, None).await;
    c.undial();
    let err = ends_with(&mut call, Duration::from_secs(2)).await;
    assert!(matches!(err, CallError::LinkLost), "stream: {err:?}");

    assert_eq!(a.manager.links(), a_to_b);
    echo_with(&mut a.client(B_GUID).await, &[]).await.unwrap();
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

/// A grandparent A, a parent B and two children of B: C and C2. Every
/// engine routes the nodes below it.
async fn family() -> (Engine, Engine, Engine, Engine) {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::new(B_GUID).await;
    let mut c = Engine::new(C_GUID).await;
    let mut c2 = Engine::new(C2_GUID).await;

    b.dial(&a).await;
    c.dial(&b).await;
    c2.dial(&b).await;
    for below in [C_GUID, C2_GUID] {
        a.route(below, B_GUID);
        b.route(below, below);
    }
    (a, b, c, c2)
}

// Test 45. A child names its sibling and its grandparent in calls by hand:
// the parent refuses both, and neither handler runs. From the grandparent,
// the same call reaches the sibling.
#[tokio::test]
async fn a_child_cannot_reach_through_its_parent() {
    let (a, b, c, c2) = family().await;
    // A third child of B, made by hand, so its calls carry any metadata.
    let rogue = dial_by_hand(b.listener.addr, &node(D_GUID), KEY)
        .await
        .unwrap();
    let mut by_hand = pb::lab_client::LabClient::new(rogue.channel());
    b.route(D_GUID, D_GUID);

    let mut sibling = c2.lab.delayed_echoes();
    let mut grandparent = a.lab.delayed_echoes();
    sibling.mark_unchanged();
    grandparent.mark_unchanged();

    for target in [C2_GUID, A_GUID] {
        let request = echo_request(&[(TARGET_KEY, target)], 1);
        let err = CallError::from(by_hand.echo(request).await.unwrap_err());
        assert!(matches!(err, CallError::Refused(_)), "{target}: {err:?}");
    }
    assert!(!sibling.has_changed().unwrap(), "the sibling's handler ran");
    assert!(
        !grandparent.has_changed().unwrap(),
        "the grandparent's handler ran"
    );

    // The child's own manager has no way either: its router knows nothing.
    let err = c
        .manager
        .channel(C2_GUID, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Unreachable), "{err:?}");

    let mut to_c2 = a.client(C2_GUID).await;
    let reply = to_c2.echo(echo_request(&[], 1)).await.unwrap().into_inner();
    assert_eq!(reply.caller.unwrap().origin, A_GUID);
    assert!(
        sibling.has_changed().unwrap(),
        "the call from above did not run"
    );

    drop((by_hand, rogue));
    for engine in [a, b, c, c2] {
        engine.stop().await;
    }
}

/// A parent made by hand: it accepts the one link `child` dials to it and
/// returns that link, whose calls `child` serves as calls from its parent.
async fn raw_parent(child: &mut Engine) -> Link {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = socket.local_addr().unwrap();
    let accepting = tokio::spawn(async move {
        let (tcp, _) = socket.accept().await.unwrap();
        let routes = LabService::new().routes();
        let raw = node(RAW_GUID);
        accept(
            tcp,
            CLIENT_IP,
            AcceptTls::None,
            &raw,
            &KeyCheck,
            routes,
            &LinkConfig::default(),
        )
        .await
        .unwrap()
    });

    child.target = Some(follow(&child.manager, Some(target(addr, Some(RAW_GUID)))));
    accepting.await.unwrap()
}

/// `n` machine GUIDs that name no engine.
fn strangers(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("00000000-0000-4000-8000-{:012x}", 0x100 + i))
        .collect()
}

// Test 46. Forged paths. A child sends a path; a parent sends a path whose
// last entry is not itself, a path with a bad machine GUID, seventeen
// entries, two paths, an empty one. All are refused and no handler runs. A
// well-formed path from the parent is believed.
#[tokio::test]
async fn a_forged_path_is_refused() {
    let mut b = Engine::new(B_GUID).await;
    let parent = raw_parent(&mut b).await;
    let mut from_parent = pb::lab_client::LabClient::new(parent.channel());
    let child = dial_by_hand(b.listener.addr, &node(C_GUID), KEY)
        .await
        .unwrap();
    let mut from_child = pb::lab_client::LabClient::new(child.channel());

    let mut handler = b.lab.delayed_echoes();
    handler.mark_unchanged();

    let err = echo_with(&mut from_child, &[(PATH_KEY, C_GUID)])
        .await
        .unwrap_err();
    assert!(
        matches!(err, CallError::Refused(_)),
        "from a child: {err:?}"
    );

    let sixteen = strangers(16).join(",");
    let seventeen = format!("{sixteen},{RAW_GUID}");
    let forged: Vec<Vec<(&'static str, String)>> = vec![
        vec![(PATH_KEY, UNKNOWN_GUID.to_owned())],
        vec![(PATH_KEY, format!("{RAW_GUID},{UNKNOWN_GUID}"))],
        vec![(PATH_KEY, format!("not-a-guid,{RAW_GUID}"))],
        vec![(PATH_KEY, format!("{},{RAW_GUID}", D_GUID.to_uppercase()))],
        vec![(PATH_KEY, format!("{UNKNOWN_GUID}, {RAW_GUID}"))],
        vec![(PATH_KEY, seventeen)],
        vec![(PATH_KEY, String::new())],
        vec![
            (PATH_KEY, RAW_GUID.to_owned()),
            (PATH_KEY, RAW_GUID.to_owned()),
        ],
    ];
    for metadata in &forged {
        let metadata: Vec<(&'static str, &str)> =
            metadata.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let err = echo_with(&mut from_parent, &metadata).await.unwrap_err();
        assert!(
            matches!(err, CallError::Refused(_)),
            "{metadata:?}: {err:?}"
        );
    }
    assert!(!handler.has_changed().unwrap(), "a handler ran");

    // Sixteen entries, the last one the parent: served, and believed.
    let fifteen = strangers(15);
    let path = format!("{},{RAW_GUID}", fifteen.join(","));
    let reply = echo_with(&mut from_parent, &[(PATH_KEY, &path)])
        .await
        .unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(
        (caller.origin.as_str(), caller.passed),
        (fifteen[0].as_str(), true)
    );
    assert_eq!(caller.machine_guid, RAW_GUID);
    assert!(
        handler.has_changed().unwrap(),
        "the counter does not see a handler that ran"
    );

    drop((from_parent, from_child, parent, child));
    b.stop().await;
}

// Test 46, the rules of passing on, each broken by the parent: the next hop
// is the parent itself, the next hop is in the path, the path is full, and
// the next hop has no link. Each is unreachable, and the handler below never
// runs. The same call with room in its path is passed.
#[tokio::test]
async fn a_call_from_the_parent_is_passed_only_by_the_rules() {
    let mut b = Engine::new(B_GUID).await;
    let parent = raw_parent(&mut b).await;
    let mut from_parent = pb::lab_client::LabClient::new(parent.channel());
    let mut c = Engine::new(C_GUID).await;
    c.dial(&b).await;
    b.route(C_GUID, C_GUID);
    b.route(D_GUID, D_GUID);
    b.route(UNKNOWN_GUID, RAW_GUID);

    let mut below = c.lab.delayed_echoes();
    below.mark_unchanged();

    let in_path = format!("{C_GUID},{RAW_GUID}");
    let full = format!("{},{RAW_GUID}", strangers(15).join(","));
    let broken: Vec<Vec<(&'static str, &str)>> = vec![
        vec![(TARGET_KEY, UNKNOWN_GUID)],
        vec![(TARGET_KEY, C_GUID), (PATH_KEY, &in_path)],
        vec![(TARGET_KEY, C_GUID), (PATH_KEY, &full)],
        vec![(TARGET_KEY, D_GUID)],
    ];
    for metadata in &broken {
        let request = echo_request(metadata, 1);
        let err = CallError::from(from_parent.echo(request).await.unwrap_err());
        assert!(
            matches!(err, CallError::Unreachable),
            "{metadata:?}: {err:?}"
        );
    }
    assert!(!below.has_changed().unwrap(), "the handler below ran");

    // Fourteen strangers and the parent: B makes it sixteen.
    let fourteen = strangers(14);
    let path = format!("{},{RAW_GUID}", fourteen.join(","));
    let request = echo_request(&[(TARGET_KEY, C_GUID), (PATH_KEY, &path)], 1);
    let caller = from_parent
        .echo(request)
        .await
        .unwrap()
        .into_inner()
        .caller
        .unwrap();
    assert_eq!(caller.origin, fourteen[0]);
    assert_eq!(
        (caller.machine_guid.as_str(), caller.passed),
        (B_GUID, true)
    );

    // Without a path B writes the parent as the origin.
    let reply = echo_with(&mut from_parent, &[(TARGET_KEY, C_GUID)])
        .await
        .unwrap();
    assert_eq!(reply.caller.unwrap().origin, RAW_GUID);

    drop((from_parent, parent));
    c.stop().await;
    b.stop().await;
}

// Test 47. Two parents that dial each other keep one link. Only the engine
// that dialled it has the other as its parent: an accepted link gives no
// parent's rights, whatever machine GUID its dialler gave. So the pair passes
// calls one way: the dialler passes on what the acceptor sends, and the
// acceptor refuses what the dialler sends for another node. Their routers
// each name the other for the same target: that call ends at the second hop,
// which will not send it back.
#[tokio::test]
async fn two_parents_pass_calls_one_way_and_a_loop_ends() {
    // The smaller machine GUID's dial wins the tie.
    let mut small = Engine::new(A_GUID).await;
    let mut large = Engine::new(B_GUID).await;
    let mut small_child = Engine::new(C_GUID).await;
    let mut large_child = Engine::new(C2_GUID).await;

    let to_large = target(large.listener.addr, Some(B_GUID));
    let to_small = target(small.listener.addr, Some(A_GUID));
    small.target = Some(follow(&small.manager, Some(to_large)));
    large.target = Some(follow(&large.manager, Some(to_small)));
    let within = Duration::from_secs(3);
    until(&small.manager, within, |links| {
        links.len() == 1 && links[0].direction == Direction::Dialled
    })
    .await;
    until(&large.manager, within, |links| {
        links.len() == 1 && links[0].direction == Direction::Accepted
    })
    .await;
    small_child.dial(&small).await;
    large_child.dial(&large).await;

    small.route(UNKNOWN_GUID, B_GUID);
    large.route(UNKNOWN_GUID, A_GUID);
    small.route(C2_GUID, B_GUID);
    large.route(C2_GUID, C2_GUID);
    large.route(C_GUID, A_GUID);
    small.route(C_GUID, C_GUID);

    // From the acceptor: the dialler would send it back, so it is unreachable.
    let err = echo_with(&mut large.client(UNKNOWN_GUID).await, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Unreachable), "{err:?}");

    // From the acceptor, through the dialler, to the dialler's child.
    let caller = echo_with(&mut large.client(C_GUID).await, &[])
        .await
        .unwrap()
        .caller
        .unwrap();
    assert_eq!(
        (
            caller.machine_guid.as_str(),
            caller.origin.as_str(),
            caller.passed
        ),
        (A_GUID, B_GUID, true)
    );

    // From the dialler: the acceptor holds an accepted link from a node that
    // gives its parent's machine GUID, and passes nothing on for it.
    let mut below = large_child.lab.delayed_echoes();
    below.mark_unchanged();
    for target in [C2_GUID, UNKNOWN_GUID] {
        let err = echo_with(&mut small.client(target).await, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, CallError::Refused(_)), "{target}: {err:?}");
    }
    assert!(!below.has_changed().unwrap(), "the handler below ran");

    for engine in [small_child, large_child, small, large] {
        engine.stop().await;
    }
}

// Test 48. Eight calls held open through B take every call slot: a ninth
// waits, and completes once one of the eight ends.
#[tokio::test]
async fn a_ninth_passed_call_waits_for_a_slot() {
    let (a, b, c) = chain().await;
    let mut to_c = a.client(C_GUID).await;

    let mut held = Vec::new();

    for _ in 0..8 {
        held.push(hold(&mut to_c, None).await);
    }
    let ninth = {
        let mut to_c = to_c.clone();
        tokio::spawn(async move { echo_with(&mut to_c, &[]).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!ninth.is_finished(), "the ninth call did not wait");

    drop(held.pop());
    let ninth = tokio::time::timeout(Duration::from_secs(2), ninth);
    let reply = ninth.await.expect("the ninth call still waits").unwrap();
    assert!(reply.unwrap().caller.unwrap().passed);

    drop(held);
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 44, a reset: C resets one passed call. That is C's answer, not a lost
// link: A sees it by its reason, and the links stay up.
#[tokio::test]
async fn a_reset_below_is_passed_as_the_answer() {
    let c = Engine::serving(C_GUID, |lab| {
        tonic::service::Routes::new(ResetHold {
            lab: lab.server(),
            reason: h2::Reason::CANCEL,
        })
    })
    .await;
    let (a, b, c) = chain_to(c).await;
    let links = (a.manager.links(), c.manager.links());

    let mut call = hold(&mut a.client(C_GUID).await, None).await;
    let err = ends_with(&mut call, Duration::from_secs(1)).await;
    assert!(matches!(err, CallError::Cancelled), "{err:?}");

    echo_with(&mut a.client(C_GUID).await, &[]).await.unwrap();
    assert_eq!((a.manager.links(), c.manager.links()), links);
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

/// The lab service, except that it adds the mark [`RELAY_KEY`] to its own
/// answers: to the status of `Fail` (in the response headers) and to the
/// status that ends a `Count` stream, which it makes an error (in the
/// trailers).
#[derive(Clone)]
struct Marking {
    lab: pb::lab_server::LabServer<LabService>,
}

impl tonic::server::NamedService for Marking {
    const NAME: &'static str =
        <pb::lab_server::LabServer<LabService> as tonic::server::NamedService>::NAME;
}

impl Service<http::Request<tonic::body::Body>> for Marking {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = tonic::codegen::BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut self.lab, cx)
    }

    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let stream = request.uri().path().ends_with("/Count");
        let response = self.lab.call(request);

        Box::pin(async move {
            let mut response = response.await?;
            let mark = http::HeaderValue::from_static(RELAY_UNREACHABLE);
            response.headers_mut().insert(RELAY_KEY, mark);
            if !stream {
                return Ok(response);
            }
            Ok(response.map(|body| tonic::body::Body::new(MarkedEnd { body })))
        })
    }
}

/// Passes the data frames; the trailers become an `INTERNAL` status that
/// carries the mark.
struct MarkedEnd {
    body: tonic::body::Body,
}

impl hyper::body::Body for MarkedEnd {
    type Data = tonic::codegen::Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        let frame = std::task::ready!(Pin::new(&mut self.body).poll_frame(cx));
        let Some(Ok(frame)) = frame else {
            return Poll::Ready(frame);
        };
        if !frame.is_trailers() {
            return Poll::Ready(Some(Ok(frame)));
        }

        let mut status = tonic::Status::internal("made by the service");
        status.metadata_mut().insert(
            RELAY_KEY,
            tonic::metadata::MetadataValue::from_static(RELAY_UNREACHABLE),
        );
        let mut trailers = http::HeaderMap::new();
        status.add_header(&mut trailers).unwrap();
        Poll::Ready(Some(Ok(hyper::body::Frame::trailers(trailers))))
    }
}

// The marks: a service's own status never carries them, so it never reads as
// unreachable, whether the caller is a neighbour or the call was passed.
#[tokio::test]
async fn a_service_cannot_mark_its_own_answer() {
    let c = Engine::serving(C_GUID, |lab| {
        tonic::service::Routes::new(Marking { lab: lab.server() })
    })
    .await;
    let (a, b, c) = chain_to(c).await;

    for client in [b.client(C_GUID).await, a.client(C_GUID).await] {
        let mut client = client;
        let request = pb::FailRequest {
            code: tonic::Code::InvalidArgument as u32,
            message: "bad".into(),
        };
        let status = client.fail(request).await.unwrap_err();
        assert!(status.metadata().get(RELAY_KEY).is_none(), "{status:?}");
        let err = CallError::from(status);
        assert!(
            matches!(&err, CallError::Service(s) if s.code() == tonic::Code::InvalidArgument),
            "{err:?}"
        );

        let mut stream = count(&mut client, 3, KIB).await;
        for _ in 0..3 {
            stream.message().await.unwrap().unwrap();
        }
        let err = ends_with(&mut stream, Duration::from_secs(1)).await;
        assert!(
            matches!(&err, CallError::Service(s) if s.code() == tonic::Code::Internal),
            "{err:?}"
        );
    }

    for engine in [a, b, c] {
        engine.stop().await;
    }
}
