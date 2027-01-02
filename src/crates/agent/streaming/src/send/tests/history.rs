// SPDX-License-Identifier: GPL-3.0-or-later
//! What the child has arrives at the parent: history, then live samples.

use std::sync::atomic::Ordering;

use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use nd_test::wait_until;

use super::{assert_same, run_until_live};
use crate::send::State;
use crate::send::tests::{
    child::{Child, chart, collect, conf, point, wall},
    parent::Parent,
};

#[test]
fn history_then_live() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 3);
    let start = wall() - 10_000;
    for at in start..start + 3000 {
        collect(&chart, at);
    }
    run_until_live(&child, &chart, collect);
    for at in 1..500 {
        collect(&chart, chart.last_updated() + at % 7);
    }
    assert_same(&parent, &[chart]);
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(status.reason, HandshakeReason::CONNECTED);
    assert_eq!((status.replicating.now, status.replicating.started), (0, 1));
    assert!(status.traffic.data > 0 && status.traffic.replication > 0);
    assert_eq!(status.hops, 1);
    let counters = child.sender.counters();
    assert_eq!(
        (counters.connection_attempts, counters.info_requests),
        (1, 1)
    );
    assert!(child.sender.info_failures().is_empty());
    // the reply and a request for history
    assert!(status.received > 50 && status.received == counters.received);
    // each answer queries each of the 3 dimensions, and the history comes in as many answers as the buffer takes
    assert!(counters.replication_queries >= 3 && counters.replication_queries.is_multiple_of(3));
    assert!(counters.replication_points_read >= 3000);
    assert!(counters.replication_points_generated >= 3000);
}

/// We pass on the samples of a child whose clock is ahead of ours.
#[test]
fn points_ahead_of_our_clock_are_in_the_history() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 2);
    let ahead = wall() + 30;
    for at in ahead - 200..=ahead {
        assert!(point(&chart, at));
    }
    let state = || child.sender.status(&child.local).map(|status| status.state);
    wait_until("the host is connected", || state() == Some(State::Waiting));
    // the first point after that defines the chart
    assert!(point(&chart, ahead + 1));
    wait_until("the chart is live", || state() == Some(State::Running));
    for at in 2..=4 {
        assert!(point(&chart, ahead + at));
    }
    assert_same(&parent, &[chart]);
}

/// Several threads collect, charts and dimensions come and go, and the connection is cut again and again.
/// The parent asks for the history of an obsolete chart too, and its answer may come after the chart is back.
#[test]
fn a_chart_that_comes_back_at_once_loses_nothing() {
    for collect in [collect, point] {
        let parent = Parent::new();
        let child = Child::new(conf(&parent.text()));
        let chart = chart(&child.local, "a", 2);
        assert!(collect(&chart, wall() - 5000));
        run_until_live(&child, &chart, collect);
        for _ in 0..300 {
            chart.set_obsolete(wall());
            for _ in 0..3 {
                assert!(collect(&chart, chart.last_updated() + 1));
            }
        }
        assert_same(&parent, &[chart]);
    }
}

#[test]
fn parents_that_interpolate_get_collected_values() {
    let parent = Parent::new();
    *parent.capabilities.lock() = Capabilities::ours(Capabilities::INTERPOLATED);
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 2);
    run_until_live(&child, &chart, collect);
    let before = parent.seen.lock().charts["system.a"].collected;
    let last = chart.last_updated();
    for at in 1..=10 {
        collect(&chart, last + at);
    }
    wait_until("the samples arrive", || {
        parent.seen.lock().charts["system.a"].collected >= before + 20
    });
    assert_eq!(parent.seen.lock().breaches, Vec::<String>::new());
}

#[test]
fn only_selected_charts_are_sent() {
    let parent = Parent::new();
    let mut settings = conf(&parent.text());
    settings.send_charts_matching = Some("!system.no* *".into());
    let child = Child::new(settings);
    let (yes, no) = (chart(&child.local, "yes", 1), chart(&child.local, "no", 1));
    run_until_live(&child, &yes, collect);
    for at in 1..50 {
        collect(&no, yes.last_updated() + at);
        collect(&yes, yes.last_updated() + at);
    }
    assert_same(&parent, &[yes]);
    assert!(!parent.seen.lock().charts.contains_key("system.no"));
    // it is not waited for either
    assert!(!no.is_replicating());
}

#[test]
fn a_full_buffer_ends_the_connection() {
    let parent = Parent::new();
    let mut settings = conf(&parent.text());
    settings.buffer_max_size = 100_000;
    settings.compression_enabled = false;
    *parent.capabilities.lock() = Capabilities::ours(Capabilities::COMPRESSIONS);
    let child = Child::new(settings);
    let chart = chart(&child.local, "a", 50);
    run_until_live(&child, &chart, collect);
    parent.is_stuck.store(true, Ordering::Relaxed);
    wait_until("the buffer is full", || {
        for _ in 0..20 {
            collect(&chart, chart.last_updated() + 1);
        }
        let endings = child.sender.endings();
        endings
            .iter()
            .any(|(reason, _)| *reason == HandshakeReason::BUFFER_OVERFLOW)
    });
    parent.is_stuck.store(false, Ordering::Relaxed);
    run_until_live(&child, &chart, collect);
    assert_same(&parent, &[chart]);
}
