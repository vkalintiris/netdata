// SPDX-License-Identifier: GPL-3.0-or-later
//! Parents that misbehave on the way to a connection, or in it.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use nd_model::Chart;
use nd_stream_proto::{
    Capabilities,
    handshake::{HandshakeReason, accept_reply},
};

use super::{child::*, parent::Parent};
use crate::send::{State, Status, host::HostStream};

/// Takes connections, and gives each with its request to `answer`.
fn listen(answer: impl Fn(TcpStream, &str) + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || {
                let mut request = Vec::new();
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    let mut part = [0; 1024];
                    match socket.read(&mut part) {
                        Ok(length) if length > 0 => request.extend_from_slice(&part[..length]),
                        _ => return,
                    }
                }
                answer(socket, &String::from_utf8(request).unwrap());
            });
        }
    });
    address
}
fn is_probe(request: &str) -> bool {
    request.starts_with("GET ")
}
fn knows_nothing(mut socket: TcpStream) {
    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
}
fn read_all(mut socket: TcpStream) {
    let mut part = [0; 65536];
    while socket.read(&mut part).is_ok_and(|length| length > 0) {}
}
fn status(child: &Child) -> Option<Status> {
    child.sender.status(&child.local)
}
/// Collects until it is true. False when it does not become true in time.
fn within(limit: Duration, chart: &Arc<Chart>, mut is_true: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    let mut at = chart.last_updated().max(wall() - 40_000);
    while start.elapsed() < limit {
        if is_true() {
            return true;
        }
        at += 1;
        collect(chart, at);
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

#[test]
fn a_parent_that_closes_probes_is_used() {
    let probes = Arc::new(AtomicUsize::new(0));
    let count = probes.clone();
    let address = listen(move |mut socket, request| {
        if is_probe(request) {
            count.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let ours = Capabilities::ours(Capabilities::empty());
        let _ = socket.write_all(accept_reply(ours).as_bytes());
        read_all(socket);
    });
    let child = Child::new(conf(&address));
    let chart = chart(&child.local, "a", 1);
    let is_connected = || status(&child).is_some_and(|status| status.state.is_connected());
    assert!(within(Duration::from_secs(20), &chart, is_connected));
    let probes = probes.load(Ordering::Relaxed) as u64;
    assert!(probes > 0);
    assert_eq!(child.sender.counters().info_requests, probes);
    let failures = child.sender.info_failures();
    assert_eq!(failures, [(HandshakeReason::INTERNAL_ERROR, probes)]);
    assert!(!status(&child).unwrap().parents[0].is_blocked);
}

/// Each part of the answer comes in time, but the whole would take hours.
#[test]
fn a_slow_probe_does_not_keep_a_healthy_parent_away() {
    let good = Parent::new();
    let slow = listen(|mut socket, _| {
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2000\r\n\r\n");
        while socket.write_all(b"x").is_ok() {
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    let child = Child::new(conf(&format!("{slow} {}", good.text())));
    let chart = chart(&child.local, "a", 1);
    let is_connected = || status(&child).is_some_and(|status| status.state.is_connected());
    assert!(within(Duration::from_secs(15), &chart, is_connected));
    assert_eq!(status(&child).unwrap().destination, good.text());
}

#[test]
fn a_reply_in_two_parts_is_read_to_its_end() {
    let ours = Capabilities::ours(Capabilities::empty());
    let reply = accept_reply(ours);
    let mut known = Vec::new();
    // whole, in the text, and in the number
    for cut in [reply.len(), 20, reply.len() - 3] {
        let reply = reply.clone();
        let address = listen(move |mut socket, request| {
            if is_probe(request) {
                return knows_nothing(socket);
            }
            socket.set_nodelay(true).unwrap();
            let _ = socket.write_all(&reply.as_bytes()[..cut]);
            std::thread::sleep(Duration::from_millis(50));
            let _ = socket.write_all(&reply.as_bytes()[cut..]);
            read_all(socket);
        });
        let child = Child::new(conf(&address));
        let chart = chart(&child.local, "a", 1);
        let has_connected = || status(&child).is_some_and(|status| status.connections > 0);
        assert!(within(Duration::from_secs(20), &chart, has_connected));
        known.push(status(&child).unwrap().capabilities);
        assert!(child.sender.endings().is_empty());
    }
    assert!(known[0].contains(Capabilities::REPLICATION));
    assert_eq!(known, [known[0]; 3]);
}

/// Its requests wait for room in the buffer, which only it can make.
#[test]
fn a_parent_that_asks_and_does_not_read_is_left() {
    let has_history = Arc::new(AtomicBool::new(false));
    let may_ask = has_history.clone();
    let address = listen(move |mut socket, request| {
        if is_probe(request) {
            return knows_nothing(socket);
        }
        let ours = Capabilities::ours(Capabilities::COMPRESSIONS);
        let _ = socket.write_all(accept_reply(ours).as_bytes());
        while !may_ask.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let from = wall() - 40_000;
        for number in 0..100 {
            let to = from + 3000;
            let _ = writeln!(
                socket,
                "REPLAY_CHART \"system.c{number}\" \"false\" {from} {to}"
            );
        }
        std::thread::sleep(Duration::from_secs(60));
    });
    let mut settings = conf(&address);
    settings.compression_enabled = false;
    settings.buffer_max_size = 1_000_000;
    settings.timeout_s = 1;
    let child = Child::new(settings);
    let charts: Vec<_> = (0..100)
        .map(|number| chart(&child.local, &format!("c{number}"), 5))
        .collect();
    for chart in &charts {
        for at in wall() - 40_000..wall() - 35_000 {
            point(chart, at);
        }
    }
    eventually("the connection", || {
        status(&child).is_some_and(|status| status.state.is_connected())
    });
    // with this sample the parent gets to know the chart
    for chart in &charts {
        point(chart, chart.last_updated() + 1);
    }
    has_history.store(true, Ordering::Relaxed);
    // not collected any more, so that the buffer does not overflow
    let is_left = || {
        let endings = child.sender.endings();
        endings
            .iter()
            .any(|(reason, _)| *reason == HandshakeReason::TIMEOUT)
    };
    let mut requests = 0;
    let start = Instant::now();
    while !is_left() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{:?}",
            status(&child)
        );
        let stream = HostStream::of(&child.local).unwrap();
        requests = requests.max(stream.replication.requests.load(Ordering::Relaxed));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(requests > 50, "the parent asked for {requests} charts");
}

/// What the end of a connection takes back must not be that of the next one.
#[test]
fn a_new_run_waits_for_the_end_of_the_old_one() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 1);
    let stream = HostStream::of_or_new(&child.local, &child.sender.shared);
    let old = stream.turn.try_lock().unwrap();
    let is_connected = || status(&child).is_some_and(|status| status.connections > 0);
    // a connection takes some milliseconds
    assert!(!within(Duration::from_millis(500), &chart, is_connected));
    assert!(stream.is_running());
    drop(old);
    assert!(within(Duration::from_secs(20), &chart, is_connected));
}

/// A child leaves and comes back at the same time: one of both is the last, and the state says which.
#[test]
fn stop_and_start_do_not_mix() {
    let parent = Parent::new();
    let child = Child::new(conf("127.0.0.1:1"));
    let spec = host_spec("22222222-2222-2222-2222-222222222222", "grandchild");
    let pin = child.hosts.define_host(&spec, wall()).unwrap();
    let chart = chart(&pin, "a", 1);
    let route = route(&parent.text());
    child.sender.start(&pin, route.clone());
    let stream = HostStream::of(&pin).unwrap();
    for round in 0..5000 {
        let (both, is_stopped) = (Barrier::new(2), AtomicBool::new(false));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                both.wait();
                child.sender.stop(&pin, HandshakeReason::RECEIVER_LEFT);
                is_stopped.store(true, Ordering::Release);
            });
            both.wait();
            while !is_stopped.load(Ordering::Acquire) {
                child.sender.start(&pin, route.clone());
            }
        });
        assert_eq!(stream.run().is_some(), stream.is_running(), "round {round}");
        child.sender.start(&pin, route.clone());
    }

    // Stopped in the middle: what begins now has to wait, or the rest of the stop would end it.
    let run = stream.run().unwrap();
    let half_way = run.parents.lock();
    let is_started = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| child.sender.stop(&pin, HandshakeReason::RECEIVER_LEFT));
        eventually("the stop", || run.is_stopped());
        scope.spawn(|| {
            child.sender.start(&pin, route.clone());
            is_started.store(true, Ordering::Relaxed);
        });
        std::thread::sleep(Duration::from_millis(200));
        let is_early = is_started.load(Ordering::Relaxed);
        drop(half_way);
        assert!(!is_early);
    });
    assert!(stream.run().is_some() && stream.is_running());
    let is_running = || {
        let status = child.sender.status(&pin);
        status.is_some_and(|status| status.state == State::Running)
    };
    assert!(within(Duration::from_secs(20), &chart, is_running));
}
