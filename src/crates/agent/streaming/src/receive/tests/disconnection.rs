// SPDX-License-Identifier: GPL-3.0-or-later
//! How a connection ends, and what is left of it.

use std::{
    io::Read,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use nd_model::Labels;
use nd_stream_proto::{Capabilities, handshake::HandshakeReason as Reason};
use nd_test::wait_until;
use uuid::Uuid;

use super::super::{
    live::{Live, Received},
    settings::Times,
};
use super::parent::{Event, Options, Parent, RawChild, query};
use super::{CHART, RAW};
use crate::send::tests::child::{self, wall};

#[test]
fn a_silent_child_is_disconnected() {
    let parent = Parent::new(Options {
        times: Times {
            idle: Duration::from_millis(200),
            ..Options::default().times
        },
        ..Options::default()
    });
    let mut child = RawChild::new(&parent, &query(RAW));
    // two of its intervals are longer than the limit
    let start = Instant::now();
    child.send("BEGIN");
    wait_until("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::TIMEOUT]);
    assert!(start.elapsed() > Duration::from_millis(1900));
}

#[test]
fn a_parser_error_ends_the_connection() {
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send("SET 'nothing' = 1\nBEGIN 'no.such.chart'\n");
    wait_until("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::PARSER_FAILED]);
}

#[test]
fn refused_samples_are_counted_over_connections() {
    let parent = Parent::new(Options::default());
    // a point without a time
    let bad = "BEGIN2 app.x 1 0 #\nSET2 d 1 # A\nEND2\n";
    let refused = || {
        let host = parent.host(RAW)?;
        Some(parent.receivers.status(&host)?.refused)
    };
    let count = || refused().map_or(0, |refused| refused.invalid_time);
    for connection in 1..=2 {
        let mut child = RawChild::accepted(&parent, RAW);
        child.send(CHART);
        child.send(bad);
        wait_until("it is counted while the child is there", || {
            count() == connection
        });
        drop(child);
        wait_until("the child is gone", || parent.receivers.connected() == 0);
        assert_eq!(count(), connection);
    }
    assert_eq!(refused().map(|refused| refused.total()), Some(2));
}

#[test]
fn a_child_whose_connection_a_bug_ended_comes_back() {
    let parent = Parent::new(Options::default());
    parent.world.panics.store(true, Ordering::Relaxed);
    let claim = |child: &mut RawChild, id| {
        child.send(&format!("CLAIMED_ID '{RAW}' '{}'\n", Uuid::from_u128(id)));
    };
    let mut child = RawChild::accepted(&parent, RAW);
    claim(&mut child, 5);
    wait_until("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::INTERNAL_ERROR]);
    assert_eq!(parent.receivers.connected(), 0);

    let mut child = RawChild::accepted(&parent, RAW);
    claim(&mut child, 6);
    let heard = Event::Claimed(Some(Uuid::from_u128(6)));
    wait_until("it is heard again", || {
        parent.world.events.lock().contains(&heard)
    });
    assert_eq!(parent.receivers.connected(), 1);
}

/// It takes no requests, so they pile up.
#[test]
fn a_child_that_does_not_read_is_disconnected() {
    use nd_functions::{Access, Request};
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send("FUNCTION GLOBAL \"echo\" 10 \"help\" \"top\" \"0xFFFF\" 100 1\n");
    let host = parent.host(RAW).unwrap();
    let functions = parent.world.functions(&host);
    wait_until("the function", || functions.available("echo"));
    let payload = format!("\"{}\"", "x".repeat(8 << 20)).into_bytes();
    let calls: Vec<_> = (0..12)
        .map(|_| {
            let (world, functions, payload) =
                (parent.world.clone(), functions.clone(), payload.clone());
            parent.spawn(async move {
                let request = Request {
                    command: b"echo",
                    access: Access(u32::MAX),
                    payload: Some(payload),
                    timeout_s: 60,
                    ..Request::default()
                };
                world.service().call(&functions, request, &()).await.status
            })
        })
        .collect();
    wait_until("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::BUFFER_OVERFLOW]);
    for call in calls {
        assert_ne!(parent.block_on(call).unwrap(), 200);
    }
}

#[test]
fn a_virtual_node_takes_the_place_of_a_child() {
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send(CHART);
    wait_until("the chart", || {
        parent.host(RAW).unwrap().chart_by_id("app.x").is_some()
    });
    let node = parent
        .hosts
        .define_virtual_node(RAW, "node", &Labels::default(), wall());
    assert!(node.unwrap().is_virtual());
    assert_eq!(parent.endings(), [Reason::LOCAL_VNODE_CLAIMED]);
    assert_eq!(child.socket.read(&mut [0]).unwrap(), 0);
}

/// The child has the host already, but its connection cannot be seen yet.
#[test]
fn a_virtual_node_waits_for_a_child_that_attaches() {
    let parent = Parent::new(Options::default());
    let pin = parent
        .hosts
        .define_host(&child::host_spec(RAW, "raw"), wall())
        .unwrap();
    let received = Received::of_or_new(&pin);
    let turn = received.turn.lock();
    let attachment = pin.attach(wall()).unwrap();
    let live = Arc::new(Live::new(
        attachment,
        Capabilities::default(),
        wall(),
        String::new(),
        false,
    ));
    std::thread::scope(|scope| {
        let claim = scope.spawn(|| {
            let reason = Reason::LOCAL_VNODE_CLAIMED;
            parent.receivers.disconnect(&pin, reason, nd_test::LIMIT)
        });
        // the claim waits for its turn by then; if not, this only tests less
        std::thread::sleep(Duration::from_millis(50));
        *received.current.lock() = Some(live.clone());
        drop(turn);
        wait_until("it is told to end", || live.stop.is_cancelled());
        assert_eq!(live.reason(), Reason::LOCAL_VNODE_CLAIMED);
        *received.current.lock() = None;
        pin.detach(attachment, wall());
        live.set_gone();
        assert!(claim.join().unwrap());
    });
}

#[test]
fn the_reason_is_of_now() {
    let parent = Parent::new(Options::default());
    let status = || {
        let status = parent.receivers.status(&parent.host(RAW).unwrap()).unwrap();
        (Reason::shown(status.reason), status.connection.is_some())
    };
    for _ in 0..2 {
        let ended = parent.endings().len();
        let child = RawChild::accepted(&parent, RAW);
        assert_eq!(status(), ("CONNECTED", true));
        drop(child);
        wait_until("it is gone", || parent.endings().len() > ended);
        assert_eq!(status(), (Reason::CLOSED_BY_REMOTE.name(), false));
    }
}
