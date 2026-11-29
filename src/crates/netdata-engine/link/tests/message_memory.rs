//! The bytes the messages of stalled calls hold, per engine. A sending
//! engine holds about two whole messages per stalled call: nothing sent is
//! charged to an account. A receiving engine whose consumer does not read
//! holds the windows of its calls, whatever the size of a message; one whose
//! consumer reads one message per call and then holds the stream holds no
//! more than its account beside the windows.
//!
//! Two engines run in one process, each on a tokio runtime of its own whose
//! threads carry a tag. A global allocator puts the tag of the allocating
//! thread in a header before every block and charges the block to that tag
//! until it is freed, on whatever thread it is freed. So each engine's count
//! is the bytes it allocated and still holds; the payload the applications
//! send is allocated by the main thread (tag 0) and charged to no engine.
//!
//! T (the caller, tag 1) is the parent of M (tag 2), which dialled it. Both
//! serve the test's own `bulk.Bulk` service (tonic's server and client code,
//! prost encoding):
//! - `Pull`, server streaming: M sends messages without end;
//! - `Push`, bidirectional: T streams messages without end.
//!
//! Eight calls run at once, the most a direction allows.
//!
//! Its own binary, so the counting allocator belongs to this test only:
//!
//!   cargo test -p netdata-engine-link --features lab --test message_memory -- --nocapture
#![cfg(all(feature = "lab", target_os = "linux"))]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use futures_util::Stream;
use netdata_engine_link::lab::pb;
use netdata_engine_link::{
    AcceptTls, Admission, ApiKey, Callers, DialTarget, DialTls, LinkChannel, LinkConfig, LocalNode,
    Manager, ManagerConfig, NodeBelow, Refusal, Router, Services,
};
use tonic::codegen::{BoxFuture, Bytes, Context, Poll, Service, http};

// ---------------------------------------------------------------------------
// the tagged allocator

const TAGS: usize = 3;
const CALLER: usize = 1;
const SERVER: usize = 2;

static LIVE: [AtomicI64; TAGS] = [const { AtomicI64::new(0) }; TAGS];

thread_local! {
    static TAG: Cell<u8> = const { Cell::new(0) };
}

struct Tagged;

fn header(align: usize) -> usize {
    align.max(16)
}

fn charge(tag: usize, delta: i64) {
    LIVE[tag].fetch_add(delta, Ordering::Relaxed);
}

impl Tagged {
    unsafe fn allocate(&self, layout: Layout, zeroed: bool) -> *mut u8 {
        let h = header(layout.align());
        let Ok(outer) = Layout::from_size_align(layout.size() + h, layout.align()) else {
            return std::ptr::null_mut();
        };
        let base = match zeroed {
            true => unsafe { System.alloc_zeroed(outer) },
            false => unsafe { System.alloc(outer) },
        };
        if base.is_null() {
            return base;
        }
        let tag = TAG.try_with(Cell::get).unwrap_or(0);
        unsafe { *base = tag };
        charge(tag as usize, layout.size() as i64);
        unsafe { base.add(h) }
    }
}

unsafe impl GlobalAlloc for Tagged {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, false) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { self.allocate(layout, true) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let h = header(layout.align());
        let base = unsafe { ptr.sub(h) };
        let tag = unsafe { *base } as usize;
        let outer = unsafe { Layout::from_size_align_unchecked(layout.size() + h, layout.align()) };
        unsafe { System.dealloc(base, outer) };
        charge(tag, -(layout.size() as i64));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let h = header(layout.align());
        let base = unsafe { ptr.sub(h) };
        let tag = unsafe { *base } as usize;
        let outer = unsafe { Layout::from_size_align_unchecked(layout.size() + h, layout.align()) };
        let moved = unsafe { System.realloc(base, outer, new_size + h) };
        if moved.is_null() {
            return moved;
        }
        charge(tag, new_size as i64 - layout.size() as i64);
        unsafe { moved.add(h) }
    }
}

#[global_allocator]
static ALLOCATOR: Tagged = Tagged;

fn live(tag: usize) -> i64 {
    LIVE[tag].load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// the numbers

const KIB: i64 = 1024;
const MIB: i64 = 1024 * KIB;
/// The account of each engine, and the part of its one link.
const ACCOUNT: i64 = 8 * MIB;
/// A message far above the 64 KiB that are never charged.
const MESSAGE: i64 = 2 * MIB;
const CALLS: usize = 8;
/// What a stalled call holds at its receiver: the window of the call.
const CALL_WINDOW: i64 = 256 * KIB;
/// Room for what is not a message or a window: HTTP/2 and yamux state,
/// frames in transit, the tasks of the calls, about 128 KiB per call.
const SLACK: i64 = MIB + CALLS as i64 * 128 * KIB;

const KEY: &str = "11111111-2222-3333-4444-555555555555";
const T_GUID: &str = "00000000-0000-4000-8000-0000000000a1";
const M_GUID: &str = "00000000-0000-4000-8000-0000000000a2";
const WAIT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// the bulk service

type Chunks = Pin<Box<dyn Stream<Item = Result<pb::CountChunk, tonic::Status>> + Send>>;

/// `bulk.Bulk`: `Pull` sends slices of `payload` without end; `Push` holds
/// the caller's stream unread until `release` changes. Both lift tonic's
/// own limit on a received message, as a service on a link does.
#[derive(Clone)]
struct Bulk {
    // Allocated by the main thread, so charged to no engine.
    payload: Bytes,
    release: tokio::sync::watch::Receiver<u64>,
}

impl tonic::server::NamedService for Bulk {
    const NAME: &'static str = "bulk.Bulk";
}

struct PullSvc(Bulk);

impl tonic::server::ServerStreamingService<pb::CountRequest> for PullSvc {
    type Response = pb::CountChunk;
    type ResponseStream = Chunks;
    type Future = BoxFuture<tonic::Response<Chunks>, tonic::Status>;

    fn call(&mut self, request: tonic::Request<pb::CountRequest>) -> Self::Future {
        let payload = self.0.payload.slice(..request.into_inner().size as usize);
        let mut seq = 0;
        let stream = futures_util::stream::poll_fn(move |_| {
            seq += 1;
            Poll::Ready(Some(Ok(pb::CountChunk {
                seq,
                payload: payload.clone(),
            })))
        });
        Box::pin(std::future::ready(Ok(tonic::Response::new(
            Box::pin(stream) as Chunks,
        ))))
    }
}

struct PushSvc(Bulk);

impl tonic::server::StreamingService<pb::CountChunk> for PushSvc {
    type Response = pb::CountChunk;
    type ResponseStream = Chunks;
    type Future = BoxFuture<tonic::Response<Chunks>, tonic::Status>;

    fn call(&mut self, request: tonic::Request<tonic::Streaming<pb::CountChunk>>) -> Self::Future {
        let mut release = self.0.release.clone();
        let generation = *release.borrow_and_update();
        let held = request.into_inner();
        let stream = futures_util::stream::once(async move {
            let _held = held;
            let _ = release.wait_for(|now| *now != generation).await;
            Err(tonic::Status::cancelled("released"))
        });
        Box::pin(std::future::ready(Ok(tonic::Response::new(
            Box::pin(stream) as Chunks,
        ))))
    }
}

impl Service<http::Request<tonic::body::Body>> for Bulk {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let bulk = self.clone();
        Box::pin(async move {
            match request.uri().path() {
                "/bulk.Bulk/Pull" => {
                    let codec =
                        tonic_prost::ProstCodec::<pb::CountChunk, pb::CountRequest>::default();
                    let mut grpc = tonic::server::Grpc::new(codec)
                        .apply_max_message_size_config(Some(usize::MAX), None);
                    Ok(grpc.server_streaming(PullSvc(bulk), request).await)
                }
                "/bulk.Bulk/Push" => {
                    let codec =
                        tonic_prost::ProstCodec::<pb::CountChunk, pb::CountChunk>::default();
                    let mut grpc = tonic::server::Grpc::new(codec)
                        .apply_max_message_size_config(Some(usize::MAX), None);
                    Ok(grpc.streaming(PushSvc(bulk), request).await)
                }
                _ => Ok(tonic::Status::unimplemented("no such method").into_http()),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// the engines

struct KeyCheck;

impl Admission for KeyCheck {
    async fn admit(&self, _: &str, _: &str, api_key: &ApiKey, _: &str) -> Result<(), Refusal> {
        match api_key.expose() == KEY {
            true => Ok(()),
            false => Err(Refusal::new("unknown api key")),
        }
    }
}

struct NoBelow;

impl Router for NoBelow {
    fn next_hop(&self, _: &str) -> Option<String> {
        None
    }

    fn below(&self) -> Vec<NodeBelow> {
        Vec::new()
    }
}

struct Engine {
    rt: tokio::runtime::Runtime,
    manager: Manager,
    addr: SocketAddr,
}

/// Runs `future` as a task of `rt` and waits for it from this thread.
fn on<F>(rt: &tokio::runtime::Runtime, future: F) -> F::Output
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    rt.block_on(rt.spawn(future)).unwrap()
}

/// An engine serving `bulk`, listening, and dialling `parent` when given.
fn engine(
    tag: u8,
    guid: &'static str,
    bulk: Bulk,
    parent: Option<(SocketAddr, &'static str)>,
) -> Engine {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name(guid)
        .on_thread_start(move || TAG.with(|t| t.set(tag)))
        .enable_all()
        .build()
        .unwrap();
    let (manager, addr) = on(&rt, async move {
        let local = LocalNode {
            machine_guid: guid.to_owned(),
            hostname: format!("host-{}", &guid[24..]),
        };
        let services = Services::new().add(Callers::Any, bulk);
        let config = ManagerConfig {
            link: LinkConfig {
                message_part: ACCOUNT as usize,
                ..LinkConfig::default()
            },
            message_account: ACCOUNT as usize,
            ..ManagerConfig::default()
        };
        let manager = Manager::new(local, services, Arc::new(NoBelow), config);

        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let accepting = manager.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = socket.accept().await.unwrap();
                let manager = accepting.clone();
                tokio::spawn(async move {
                    let _ = manager
                        .accept(tcp, "127.0.0.1", AcceptTls::None, &KeyCheck)
                        .await;
                });
            }
        });

        if let Some((address, expect)) = parent {
            let target = DialTarget {
                address,
                tls: DialTls::Off,
                api_key: ApiKey::new(KEY),
                expect: Some(expect.to_owned()),
            };
            let (_, targets) = tokio::sync::watch::channel(Some(target));
            manager.follow(targets);
        }
        (manager, addr)
    });

    Engine { rt, manager, addr }
}

fn wait_link(engine: &Engine) {
    let manager = engine.manager.clone();
    on(&engine.rt, async move {
        let deadline = tokio::time::Instant::now() + WAIT;
        while manager.links().len() != 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the link did not come up"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// the calls

async fn pull(channel: LinkChannel) -> tonic::Streaming<pb::CountChunk> {
    let mut grpc = tonic::client::Grpc::new(channel).max_decoding_message_size(usize::MAX);
    grpc.ready().await.unwrap();
    let codec = tonic_prost::ProstCodec::<pb::CountRequest, pb::CountChunk>::default();
    let path = http::uri::PathAndQuery::from_static("/bulk.Bulk/Pull");
    let request = pb::CountRequest {
        count: u64::MAX,
        size: MESSAGE as u32,
        pause_ms: 0,
    };
    grpc.server_streaming(tonic::Request::new(request), path, codec)
        .await
        .unwrap()
        .into_inner()
}

async fn push(channel: LinkChannel, payload: Bytes) -> tonic::Streaming<pb::CountChunk> {
    let mut grpc = tonic::client::Grpc::new(channel).max_decoding_message_size(usize::MAX);
    grpc.ready().await.unwrap();
    let codec = tonic_prost::ProstCodec::<pb::CountChunk, pb::CountChunk>::default();
    let path = http::uri::PathAndQuery::from_static("/bulk.Bulk/Push");
    let messages = futures_util::stream::repeat_with(move || pb::CountChunk {
        seq: 0,
        payload: payload.clone(),
    });
    grpc.streaming(tonic::Request::new(messages), path, codec)
        .await
        .unwrap()
        .into_inner()
}

/// Waits until the bytes held by every engine stop changing; returns them.
fn settle() -> [i64; TAGS] {
    let mut history: Vec<[i64; TAGS]> = Vec::new();
    let start = std::time::Instant::now();

    loop {
        std::thread::sleep(Duration::from_millis(100));
        history.push(std::array::from_fn(live));
        if history.len() >= 8 {
            let window = &history[history.len() - 8..];
            let mut still = true;
            for tag in 1..TAGS {
                let mut low = i64::MAX;
                let mut high = i64::MIN;
                for sample in window {
                    low = low.min(sample[tag]);
                    high = high.max(sample[tag]);
                }
                still &= high - low < 16 * KIB;
            }
            if still {
                return history[history.len() - 1];
            }
        }
        assert!(
            start.elapsed() < WAIT,
            "the bytes held did not settle: {history:?}"
        );
    }
}

/// How the calls of one case go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    /// M sends; T never reads.
    Pulled,
    /// T sends; M never reads.
    Pushed,
    /// M sends; T reads one message of each call and holds the stream.
    PulledAndHeld,
}

async fn stopped(stop: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// Starts `CALLS` calls from T to M as `case` says; returns what each engine
/// holds above the idle state, as (sender, receiver), once it settled. The
/// calls end before it returns, and both engines come back to the idle
/// state. Every call runs in a task of its own: in `PulledAndHeld` the
/// first message of a call may wait for room until the end.
fn stalled(
    t: &Engine,
    payload: &Bytes,
    release: &tokio::sync::watch::Sender<u64>,
    case: Case,
) -> (i64, i64) {
    let (sender, receiver) = match case {
        Case::Pulled | Case::PulledAndHeld => (SERVER, CALLER),
        Case::Pushed => (CALLER, SERVER),
    };
    let base = settle();
    let channel = {
        let manager = t.manager.clone();
        on(&t.rt, async move {
            manager.channel(M_GUID, WAIT).await.unwrap()
        })
    };
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);

    let mut calls = Vec::new();
    for _ in 0..CALLS {
        let channel = channel.clone();
        let source = payload.slice(..MESSAGE as usize);
        let mut stop = stop_rx.clone();
        calls.push(t.rt.spawn(async move {
            let call = async {
                match case {
                    Case::Pulled => pull(channel).await,
                    Case::Pushed => push(channel, source).await,
                    Case::PulledAndHeld => {
                        let mut stream = pull(channel).await;
                        drop(stream.message().await.unwrap());
                        stream
                    }
                }
            };
            tokio::select! {
                _ = stopped(&mut stop) => {}
                held = call => {
                    stopped(&mut stop).await;
                    drop(held);
                }
            }
        }));
    }
    let held = settle();

    let _ = stop_tx.send(true);
    release.send_modify(|generation| *generation += 1);
    for call in calls {
        t.rt.block_on(call).unwrap();
    }
    drop(channel);
    let after = settle();
    for tag in [sender, receiver] {
        let residual = after[tag] - base[tag];
        assert!(
            residual.abs() < 256 * KIB,
            "engine {tag} keeps {residual} bytes"
        );
    }

    (held[sender] - base[sender], held[receiver] - base[receiver])
}

#[test]
fn stalled_large_messages_are_bounded_by_the_calls_the_account_and_the_windows() {
    // Allocated here, on the main thread: charged to no engine.
    let payload = Bytes::from(vec![7u8; MESSAGE as usize]);
    let (release, released) = tokio::sync::watch::channel(0u64);
    let bulk = Bulk {
        payload: payload.clone(),
        release: released,
    };

    let t = engine(CALLER as u8, T_GUID, bulk.clone(), None);
    let m = engine(SERVER as u8, M_GUID, bulk, Some((t.addr, T_GUID)));
    wait_link(&t);
    wait_link(&m);

    // A sender holds two messages per stalled call: one queued in HTTP/2,
    // one waiting in hyper for the window. A receiver that does not read
    // holds the window of each call.
    let two_per_call = CALLS as i64 * 2 * MESSAGE;
    let windows = CALLS as i64 * CALL_WINDOW;
    for case in [Case::Pulled, Case::Pushed] {
        let (sender, receiver) = stalled(&t, &payload, &release, case);
        println!("{case:?}: sender {sender} bytes, receiver {receiver} bytes");

        assert!(
            (two_per_call..=two_per_call + SLACK).contains(&sender),
            "{case:?}: the sender held {sender} bytes"
        );
        assert!(
            receiver <= windows + SLACK,
            "{case:?}: the receiver held {receiver} bytes"
        );
    }

    // A receiver that reads one message per call and holds the stream holds
    // what its account admitted, and the windows of the calls that wait.
    let (_, receiver) = stalled(&t, &payload, &release, Case::PulledAndHeld);
    println!("PulledAndHeld: receiver {receiver} bytes");
    assert!(
        receiver <= ACCOUNT + windows + SLACK,
        "PulledAndHeld: the receiver held {receiver} bytes"
    );

    for engine in [&m, &t] {
        engine.manager.shutdown();
    }
    drop((m, t));
}
