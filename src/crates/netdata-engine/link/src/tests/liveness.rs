//! When a link counts as lost: nothing arrived from the far engine for the
//! keepalive interval plus its timeout. A slow link that still delivers bytes
//! stays, and a burst of abandoned calls does not end it.

use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::link::{echo, pair_over};
use super::*;
use crate::lab::LabService;
use crate::lab::pb;

const KIB: usize = 1024;

/// The reason a link closed with, if it is closing or closed.
async fn reason(link: &Link) -> Option<Closed> {
    match link.is_closed() {
        true => Some(link.closed().await),
        false => None,
    }
}

/// Short keepalive numbers, so the tests are fast.
fn quick(keepalive: Duration) -> LinkConfig {
    LinkConfig {
        keepalive_interval: keepalive,
        keepalive_timeout: keepalive,
        ..LinkConfig::default()
    }
}

// A far engine that completes the setup and then neither reads nor writes:
// the link's own writes (its client session's preface and pings) must not keep
// it alive, and it ends with the silence as its reason after the limit.
#[tokio::test]
async fn a_silent_far_side_ends_the_link_after_the_limit() {
    let config = quick(Duration::from_millis(300));
    let limit = config.keepalive_interval + config.keepalive_timeout;
    let margin = Duration::from_millis(300);

    let (d, a) = tcp_pair().await;
    let (child_node, parent_node, key) = (child(), parent(), ApiKey::new(KEY));
    let (lab, admission) = (LabService::new(), AdmitAll::default());
    let started = Instant::now();
    let (far, link) = tokio::join!(
        dial_setup(d, DialTls::Off, &child_node, &key, &config),
        accept(
            a,
            CLIENT_IP,
            AcceptTls::None,
            &parent_node,
            &admission,
            lab.services(),
            &config,
        ),
    );
    let far = far.unwrap();
    let link = link.unwrap();

    let closed = tokio::time::timeout(limit + margin, link.closed()).await;
    let elapsed = started.elapsed();

    assert_eq!(
        closed.expect("the link outlived its limit"),
        Closed::Silent(limit),
        "after {elapsed:?}"
    );
    assert!(elapsed >= limit, "closed early, after {elapsed:?}");
    drop(far);
}

/// Passes bytes from one socket to another in pieces of `piece` bytes, one
/// piece every `every` at most.
async fn paced(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    piece: usize,
    every: Duration,
) {
    let mut buf = vec![0u8; piece];
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tick.tick().await;
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

// A link through a relay that passes 1500 bytes every 10 ms each way, about
// 146 KiB/s, with keepalive pings every 500 ms and a timeout of 500 ms. The
// child reads a stream of 768 KiB from the parent. A ping of the parent's
// session waits behind the data in flight (up to the call's 256 KiB window,
// about 1.7 s at that rate), longer than the timeout; bytes still arrive at
// both ends all the time, so the link stays.
#[tokio::test]
async fn a_slow_link_that_is_busy_stays() {
    const MESSAGES: u64 = 12;

    let config = quick(Duration::from_millis(500));
    let (piece, every) = (1500, Duration::from_millis(10));

    let (d, relay_child) = tcp_pair().await;
    let (relay_parent, a) = tcp_pair().await;
    let (child_read, child_write) = relay_child.into_split();
    let (parent_read, parent_write) = relay_parent.into_split();
    let up = tokio::spawn(paced(child_read, parent_write, piece, every));
    let down = tokio::spawn(paced(parent_read, child_write, piece, every));

    let pair = pair_over(d, a, false, &config).await;
    let started = Instant::now();
    let request = pb::CountRequest {
        count: MESSAGES,
        size: LARGEST_COUNT_PAYLOAD as u32,
        pause_ms: 0,
    };
    let mut stream = pair.to_parent().count(request).await.unwrap().into_inner();
    let read = async {
        let (mut seq, mut bytes) = (0, 0);

        while let Some(chunk) = stream.message().await? {
            assert_eq!(chunk.seq, seq);
            seq += 1;
            bytes += chunk.payload.len();
        }
        Ok::<_, tonic::Status>((seq, bytes))
    };
    let read = tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .expect("the stream did not end within 30 s");
    let elapsed = started.elapsed();

    let (child_reason, parent_reason) = (reason(&pair.child).await, reason(&pair.parent).await);
    let read = read.unwrap_or_else(|status| {
        panic!(
            "the stream broke after {elapsed:?}: {status:?}; the link closed on the child \
             with {child_reason:?}, on the parent with {parent_reason:?}"
        )
    });
    assert_eq!(read, (MESSAGES, MESSAGES as usize * LARGEST_COUNT_PAYLOAD));
    assert_eq!((child_reason, parent_reason), (None, None));
    echo(&mut pair.to_parent(), b"after").await.unwrap();

    up.abort();
    down.abort();
}

/// Passes bytes from one socket to another while `open` says so; while it
/// does not, it reads nothing, so the bytes wait in the kernel.
async fn gated(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    mut open: tokio::sync::watch::Receiver<bool>,
) {
    let mut buf = vec![0u8; 64 * KIB];

    loop {
        if open.wait_for(|open| *open).await.is_err() {
            return;
        }
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

// While the relay holds the child's bytes, the child starts and abandons 104
// calls, eight at a time, each at a deadline of 20 ms. When the relay lets
// the bytes through, their requests and cancellations reach the parent's
// session together, before its server took any of them up. The link stays
// and an echo on it succeeds.
#[tokio::test]
async fn a_burst_of_abandoned_calls_does_not_end_the_link() {
    const TASKS: usize = 8;
    const CALLS: usize = 13;

    let config = LinkConfig::default();
    let (open_tx, open) = tokio::sync::watch::channel(true);

    let (d, relay_child) = tcp_pair().await;
    let (relay_parent, a) = tcp_pair().await;
    let (child_read, child_write) = relay_child.into_split();
    let (parent_read, parent_write) = relay_parent.into_split();
    let up = tokio::spawn(gated(child_read, parent_write, open.clone()));
    let down = tokio::spawn(gated(parent_read, child_write, open));

    let pair = pair_over(d, a, false, &config).await;
    echo(&mut pair.to_parent(), b"before").await.unwrap();

    open_tx.send_replace(false);
    let mut tasks = Vec::new();

    for _ in 0..TASKS {
        let mut client = pair.to_parent();
        tasks.push(tokio::spawn(async move {
            let mut abandoned = 0;

            for _ in 0..CALLS {
                let call = echo(&mut client, b"abandoned");
                if tokio::time::timeout(Duration::from_millis(20), call)
                    .await
                    .is_err()
                {
                    abandoned += 1;
                }
            }
            abandoned
        }));
    }

    let mut abandoned = 0;

    for task in tasks {
        abandoned += task.await.unwrap();
    }
    assert_eq!(abandoned, TASKS * CALLS);

    open_tx.send_replace(true);
    // Time for the parent's session to read the burst.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let reasons = (reason(&pair.child).await, reason(&pair.parent).await);
    assert_eq!(reasons, (None, None), "the link closed (child, parent)");
    let mut to_parent = pair.to_parent();
    tokio::time::timeout(Duration::from_secs(5), echo(&mut to_parent, b"after"))
        .await
        .expect("the echo after the burst did not end")
        .unwrap();

    up.abort();
    down.abort();
}
