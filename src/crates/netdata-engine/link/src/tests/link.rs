//! Running links, tests 11 to 19: two engines in one process over loopback
//! TCP, each serving the lab service to the other.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::lab::LabService;
use crate::lab::pb;

pub(super) type LabClient = pb::lab_client::LabClient<LinkChannel>;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// Both ends of a running link: the child dialled, the parent accepted.
pub(super) struct Pair {
    pub(super) child: Link,
    pub(super) parent: Link,
    pub(super) parent_lab: LabService,
}

impl Pair {
    /// Calls served by the parent.
    pub(super) fn to_parent(&self) -> LabClient {
        pb::lab_client::LabClient::new(self.child.channel()).max_decoding_message_size(usize::MAX)
    }

    /// Calls served by the child.
    pub(super) fn to_child(&self) -> LabClient {
        pb::lab_client::LabClient::new(self.parent.channel()).max_decoding_message_size(usize::MAX)
    }
}

fn tls_configs() -> (DialTls, AcceptTls) {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new("test authority");
    let (cert, key) = ca.sign(&["localhost"]);
    let ca_file = write(dir.path(), "ca.pem", &ca.pem());

    let accept = AcceptTls::Required(server_tls(dir.path(), &cert, &key));
    let dial = dial_tls(&verifying(Some(ca_file), None, true), "localhost");
    (dial, accept)
}

pub(super) async fn pair(tls: bool, config: &LinkConfig) -> Pair {
    let (d, a) = tcp_pair().await;
    pair_over(d, a, tls, config).await
}

/// Runs both ends over a connected pair.
pub(super) async fn pair_over(
    d: tokio::net::TcpStream,
    a: tokio::net::TcpStream,
    tls: bool,
    config: &LinkConfig,
) -> Pair {
    pair_serving(d, a, tls, config, LabService::services).await
}

/// Runs both ends over a connected pair; `parent_services` makes the services the
/// parent serves from its lab service.
pub(super) async fn pair_serving(
    d: tokio::net::TcpStream,
    a: tokio::net::TcpStream,
    tls: bool,
    config: &LinkConfig,
    parent_services: impl FnOnce(&LabService) -> Services,
) -> Pair {
    let (dial_tls, accept_tls) = match tls {
        true => tls_configs(),
        false => (DialTls::Off, AcceptTls::None),
    };
    let (child_node, parent_node, key) = (child(), parent(), ApiKey::new(KEY));
    let (child_lab, parent_lab) = (LabService::new(), LabService::new());
    let admission = AdmitAll::default();

    let (child, parent) = tokio::join!(
        dial(d, dial_tls, &child_node, &key, child_lab.services(), config),
        accept(
            a,
            CLIENT_IP,
            accept_tls,
            &parent_node,
            &admission,
            parent_services(&parent_lab),
            config
        ),
    );

    Pair {
        child: child.unwrap(),
        parent: parent.unwrap(),
        parent_lab,
    }
}

pub(super) async fn echo(
    client: &mut LabClient,
    payload: &[u8],
) -> Result<pb::EchoReply, tonic::Status> {
    let request = pb::EchoRequest {
        payload: payload.to_vec().into(),
        delay_ms: 0,
    };
    client.echo(request).await.map(tonic::Response::into_inner)
}

pub(super) async fn count(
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

/// Reads a `Count` stream to its end: (messages, payload bytes). Panics on a
/// gap in the sequence.
pub(super) async fn read_count(mut stream: tonic::Streaming<pb::CountChunk>) -> (u64, usize) {
    let (mut seq, mut bytes) = (0, 0);

    while let Some(chunk) = stream.message().await.unwrap() {
        assert_eq!(chunk.seq, seq);
        seq += 1;
        bytes += chunk.payload.len();
    }
    (seq, bytes)
}

// Test 11.
#[tokio::test]
async fn unary_calls_both_ways_plaintext_and_tls() {
    for tls in [false, true] {
        let pair = pair(tls, &LinkConfig::default()).await;

        let reply = echo(&mut pair.to_parent(), b"from the child")
            .await
            .unwrap();
        assert_eq!(&reply.payload[..], b"from the child", "tls {tls}");

        let reply = echo(&mut pair.to_child(), b"from the parent")
            .await
            .unwrap();
        assert_eq!(&reply.payload[..], b"from the parent", "tls {tls}");
    }
}

// Test 12.
#[tokio::test]
async fn count_both_ways_at_once_arrives_in_order() {
    let pair = pair(false, &LinkConfig::default()).await;
    let (mut to_parent, mut to_child) = (pair.to_parent(), pair.to_child());

    let (up, down) = tokio::join!(
        async { read_count(count(&mut to_parent, 1000, 1024).await).await },
        async { read_count(count(&mut to_child, 1000, 1024).await).await },
    );
    assert_eq!(up, (1000, 1000 * 1024));
    assert_eq!(down, (1000, 1000 * 1024));
}

// Test 13. The child starts eight endless `Count` calls served by the parent,
// with messages of the largest size a link allows,
// reads one message of each and then stops reading. The parent's handlers keep
// producing until each call's 256 KiB stream window is full; together they
// hold 2 MiB of the child's 2.25 MiB connection window, and all eight of the
// eight streams the parent's session admits are taken.
#[tokio::test]
async fn stalled_calls_block_neither_direction() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut to_parent = pair.to_parent();

    let mut stalled = Vec::new();

    for _ in 0..8 {
        let mut stream = count(&mut to_parent, u64::MAX, COUNT_PAYLOAD).await;
        stream.message().await.unwrap().unwrap();
        stalled.push(stream);
    }
    // Time for the handlers to fill the windows.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // The other direction runs on the other lane and session.
    let mut to_child = pair.to_child();
    let other = tokio::time::timeout(Duration::from_secs(1), echo(&mut to_child, b"x"));
    other
        .await
        .expect("the other direction is blocked")
        .unwrap();

    // A ninth call in the stalled direction waits for a free stream...
    let ninth = {
        let mut client = pair.to_parent();
        tokio::spawn(async move { echo(&mut client, b"ninth").await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!ninth.is_finished(), "the ninth call did not wait");

    // ...and completes once one of the eight is dropped.
    drop(stalled.pop());
    let ninth = tokio::time::timeout(Duration::from_secs(2), ninth);
    let reply = ninth.await.expect("the ninth call still waits").unwrap();
    assert_eq!(&reply.unwrap().payload[..], b"ninth");

    // With seven stalled, a unary call in the same direction goes through.
    let same = tokio::time::timeout(Duration::from_secs(1), echo(&mut to_parent, b"same"));
    same.await.expect("the same direction is blocked").unwrap();

    drop(stalled);
}

// Test 14. A message of 16 MiB passes both ways with the default part of a
// link; a large result arrives whole as a stream of messages. After the
// calls, the link holds nothing.
#[tokio::test]
async fn large_message_and_large_stream_arrive_whole() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut to_parent = pair.to_parent();

    let payload = vec![7u8; 16 * MIB];
    let reply = echo(&mut to_parent, &payload).await.unwrap();
    assert!(reply.payload == payload, "the echo changed the payload");

    let stream = count(&mut to_parent, 1024, COUNT_PAYLOAD).await;
    assert_eq!(read_count(stream).await, (1024, 1024 * COUNT_PAYLOAD));

    // A chunk's charge goes when HTTP/2 drops it, after its last byte.
    let child = pair.child.parts();
    let parent = pair.parent.parts();
    let parts = [&child.sent, &child.received, &parent.sent, &parent.received];
    let start = Instant::now();
    while parts.iter().any(|part| part.used() != 0) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the link holds bytes"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// Test 15. The far side learns the same reason with and without TLS.
#[tokio::test]
async fn closing_one_side_closes_the_other() {
    for tls in [false, true] {
        let pair = pair(tls, &LinkConfig::default()).await;

        let mut call = pair
            .to_parent()
            .hold(pb::HoldRequest {})
            .await
            .unwrap()
            .into_inner();
        call.message().await.unwrap().unwrap();

        pair.parent.close();
        let closed = tokio::time::timeout(Duration::from_secs(1), pair.child.closed()).await;
        assert_eq!(
            closed.expect("the child's link is still open"),
            Closed::Peer,
            "tls {tls}"
        );
        assert_eq!(pair.parent.closed().await, Closed::Local);

        let next = tokio::time::timeout(Duration::from_secs(1), call.message()).await;
        assert!(next.unwrap().is_err(), "the call in flight did not fail");

        // The sessions and drivers ended with the link; what remains are the
        // channels' workers, which end with the last handle.
        drop((call, pair));
        let metrics = tokio::runtime::Handle::current().metrics();
        let deadline = Instant::now() + Duration::from_secs(1);
        while metrics.num_alive_tasks() > 0 {
            assert!(Instant::now() < deadline, "a task outlived the link");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Forwards bytes between two sockets while `forward` is set; afterwards it
/// keeps reading and drops what it reads, so neither end hears anything again
/// and neither end's writes block.
pub(super) async fn relay(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    forward: Arc<AtomicBool>,
) {
    let mut buf = vec![0u8; 64 * KIB];

    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if forward.load(Ordering::Relaxed) && to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

// Test 16. A relay task sits between the two ends. Once it stops forwarding,
// only the HTTP/2 keepalive pings can notice: a ping goes unanswered and the
// session that sent it ends, which closes the link.
#[tokio::test]
async fn silent_peer_closes_both_ends() {
    let config = LinkConfig {
        keepalive_interval: Duration::from_millis(300),
        keepalive_timeout: Duration::from_millis(300),
        ..LinkConfig::default()
    };

    let (d, relay_child) = tcp_pair().await;
    let (relay_parent, a) = tcp_pair().await;
    let forward = Arc::new(AtomicBool::new(true));
    let (child_read, child_write) = relay_child.into_split();
    let (parent_read, parent_write) = relay_parent.into_split();
    let up = tokio::spawn(relay(child_read, parent_write, forward.clone()));
    let down = tokio::spawn(relay(parent_read, child_write, forward.clone()));

    let pair = pair_over(d, a, false, &config).await;
    echo(&mut pair.to_parent(), b"through the relay")
        .await
        .unwrap();

    forward.store(false, Ordering::Relaxed);
    let silent = Instant::now();
    let both = async { tokio::join!(pair.child.closed(), pair.parent.closed()) };
    tokio::time::timeout(Duration::from_secs(2), both)
        .await
        .expect("a silent peer was not noticed within 2 s");
    tracing::debug!(elapsed = ?silent.elapsed(), "silent peer noticed");

    up.abort();
    down.abort();
}

// Test 17.
#[tokio::test]
async fn handlers_see_the_far_node_and_direction() {
    let pair = pair(false, &LinkConfig::default()).await;

    let reply = echo(&mut pair.to_parent(), b"").await.unwrap();
    let expected = pb::Caller {
        machine_guid: CHILD_GUID.into(),
        hostname: "child-host".into(),
        direction: pb::caller::Direction::Child as i32,
        origin: CHILD_GUID.into(),
        passed: false,
    };
    assert_eq!(reply.caller, Some(expected));

    let reply = echo(&mut pair.to_child(), b"").await.unwrap();
    let expected = pb::Caller {
        machine_guid: PARENT_GUID.into(),
        hostname: "parent-host".into(),
        direction: pb::caller::Direction::Parent as i32,
        origin: PARENT_GUID.into(),
        passed: false,
    };
    assert_eq!(reply.caller, Some(expected));
}

/// A dialler that completes the setup, waits for the acceptor's lane, then
/// opens two lanes of its own. It keeps polling yamux until the link ends.
async fn dial_two_lanes(tcp: tokio::net::TcpStream) {
    let config = LinkConfig::default();
    let established = dial_setup(tcp, DialTls::Off, &child(), &ApiKey::new(KEY), &config)
        .await
        .unwrap();
    let io = tokio_util::compat::TokioAsyncReadCompatExt::compat(established.io);
    let mut conn = yamux::Connection::new(io, yamux::Config::default(), yamux::Mode::Client);

    let mut lanes = Vec::new();

    for _ in 0..2 {
        let lane = std::future::poll_fn(|cx| conn.poll_new_outbound(cx))
            .await
            .unwrap();
        lanes.push(tokio_util::compat::FuturesAsyncReadCompatExt::compat(lane));
    }

    let (first_inbound, inbound_seen) = tokio::sync::oneshot::channel();

    let driver = tokio::spawn(async move {
        let mut first_inbound = Some(first_inbound);
        let mut held = Vec::new();
        while let Some(Ok(stream)) = std::future::poll_fn(|cx| conn.poll_next_inbound(cx)).await {
            held.push(stream);
            if let Some(tx) = first_inbound.take() {
                let _ = tx.send(());
            }
        }
    });

    // The acceptor's own lane is up, so its client session has started.
    inbound_seen.await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // yamux announces a lane with the first bytes written on it.
    for lane in &mut lanes {
        lane.write_all(b"P").await.unwrap();
        lane.flush().await.unwrap();
    }

    driver.await.unwrap();
}

// Test 18.
#[tokio::test]
async fn second_lane_closes_the_link() {
    let (d, a) = tcp_pair().await;
    let far = tokio::spawn(dial_two_lanes(d));

    let lab = LabService::new();
    let link = accept(
        a,
        CLIENT_IP,
        AcceptTls::None,
        &parent(),
        &AdmitAll::default(),
        lab.services(),
        &LinkConfig::default(),
    )
    .await
    .unwrap();

    let closed = tokio::time::timeout(Duration::from_secs(1), link.closed()).await;
    assert_eq!(closed.expect("the link is still open"), Closed::SecondLane);

    tokio::time::timeout(Duration::from_secs(1), far)
        .await
        .expect("the far side did not see the link end")
        .unwrap();
}

// Test 19.
#[tokio::test]
async fn cancelled_hold_ends_its_handler() {
    let pair = pair(false, &LinkConfig::default()).await;
    let mut holds = pair.parent_lab.holds();

    let mut call = pair
        .to_parent()
        .hold(pb::HoldRequest {})
        .await
        .unwrap()
        .into_inner();
    call.message().await.unwrap().unwrap();
    assert_eq!(*holds.borrow_and_update(), 1);

    drop(call);
    let ended = tokio::time::timeout(Duration::from_millis(100), holds.wait_for(|n| *n == 0));
    ended.await.expect("the handler still runs").unwrap();
}

/// Throughput of one `Count` stream of 100 MiB, child to parent, in messages
/// of the largest size a link allows, for each mix of plaintext or TLS, lane
/// writer size and writer size below yamux: five runs per cell, the median
/// with the lowest and highest beside it. Reported, not asserted:
/// `cargo test --release -p netdata-engine-link --features lab --lib
/// measure_count_throughput -- --ignored --nocapture`
///
/// `LINK_THROUGHPUT_CELLS` limits the run to some cells, as `lane/below` in
/// KiB separated by commas (`1024/256,16/64`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, not a check"]
async fn measure_count_throughput() {
    const TOTAL: usize = 100 * MIB;
    const RUNS: usize = 5;
    const LANE_BUFFERS: [usize; 6] = [8 * KIB, 16 * KIB, 32 * KIB, 64 * KIB, 256 * KIB, MIB];
    const BELOW_BUFFERS: [usize; 3] = [16 * KIB, 64 * KIB, 256 * KIB];

    let cells = std::env::var("LINK_THROUGHPUT_CELLS").ok();
    let wanted = |lane: usize, below: usize| match &cells {
        Some(cells) => cells
            .split(',')
            .any(|cell| cell.trim() == format!("{}/{}", lane / KIB, below / KIB)),
        None => true,
    };
    let messages = TOTAL.div_ceil(COUNT_PAYLOAD) as u64;

    println!("transport  lane KiB  below KiB  median MiB/s  lowest  highest");
    for tls in [false, true] {
        for lane_buffer in LANE_BUFFERS {
            for write_buffer in BELOW_BUFFERS {
                if !wanted(lane_buffer, write_buffer) {
                    continue;
                }
                let config = LinkConfig {
                    lane_write_buffer: lane_buffer,
                    write_buffer,
                    ..LinkConfig::default()
                };

                let mut rates = Vec::with_capacity(RUNS);

                for _ in 0..RUNS {
                    let pair = pair(tls, &config).await;

                    let start = Instant::now();
                    let stream = count(&mut pair.to_parent(), messages, COUNT_PAYLOAD).await;
                    let (got, bytes) = read_count(stream).await;
                    let took = start.elapsed();
                    assert_eq!(got, messages);

                    rates.push(bytes as f64 / took.as_secs_f64() / MIB as f64);
                }
                rates.sort_by(f64::total_cmp);
                println!(
                    "{:<9}  {:>8}  {:>9}  {:>12.0}  {:>6.0}  {:>7.0}",
                    if tls { "tls" } else { "plaintext" },
                    lane_buffer / KIB,
                    write_buffer / KIB,
                    rates[RUNS / 2],
                    rates[0],
                    rates[RUNS - 1]
                );
            }
        }
    }
}
