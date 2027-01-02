// SPDX-License-Identifier: GPL-3.0-or-later
//! Which parent is used, and how the sending of a host starts, stops and comes back.

use std::{sync::atomic::Ordering, time::Duration};

use nd_stream_proto::handshake::HandshakeReason;
use nd_test::wait_until;

use super::{assert_same, run_until_live};
use crate::send::tests::{
    child::{self, Child, chart, collect, conf, point, wall},
    parent::{Parent, info},
};
use crate::send::{Ban, State};

#[test]
fn the_parent_with_the_newest_samples_is_used() {
    let id = "99999999-9999-9999-9999-999999999999";
    let (old, new, origin) = (Parent::new(), Parent::new(), Parent::new());
    *old.info.lock() = info(id, 1000, "archived", "archived");
    *new.info.lock() = info(id, 5000, "archived", "archived");
    *origin.info.lock() = info(id, 9000, "localhost", "online");
    let destination = [&old, &new, &origin].map(Parent::text).join(" ");
    let child = Child::new(conf(&destination));
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(status.destination, new.text());
    let banned = &status.parents[1];
    assert_eq!(banned.ban, Some(Ban::Origin));
    assert_eq!(banned.last_handshake, HandshakeReason::PARENT_IS_LOCALHOST);

    // the other one takes over
    *new.refusal.lock() = Some("no".into());
    new.budget.store(0, Ordering::Relaxed);
    wait_until("the old one is used", || {
        collect(&chart, chart.last_updated() + 1);
        old.seen.lock().charts.contains_key("system.a")
    });
}

/// The data and the alerts of a host wait at the parent for its return.
#[test]
fn a_connection_that_lasted_is_made_again_without_the_reconnect_delay() {
    let parent = Parent::new();
    let mut settings = conf(&parent.text());
    // a second of it is a millisecond here: 1 to 2 seconds
    settings.reconnect_delay_s = 2000;
    let child = Child::new(settings);
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let at_parent = || {
        let status = child.sender.status(&child.local).unwrap();
        status.parents.into_iter().next().unwrap()
    };
    wait_until("the wait that began with the connection is over", || {
        at_parent().next_check.is_none()
    });
    parent.budget.store(0, Ordering::Relaxed);
    wait_until("the connection is cut", || {
        collect(&chart, chart.last_updated() + 1);
        parent.budget.load(Ordering::Relaxed) < 0
    });
    parent.budget.store(i64::MAX, Ordering::Relaxed);
    wait_until("it connects again", || {
        collect(&chart, chart.last_updated() + 1);
        let now = at_parent();
        // the two times are of the sender, so a busy machine does not change what is between them
        if now.last_handshake != HandshakeReason::CONNECTED
            && let (Some(since), Some(next)) = (now.since, now.next_check)
        {
            let wait = next.duration_since(since).unwrap_or_default();
            assert!(wait < Duration::from_millis(500), "{wait:?}");
        }
        let seen = parent.seen.lock();
        let streams = seen.requests.iter().filter(|r| r.starts_with("STREAM "));
        streams.count() > 1
    });
}

#[test]
fn stopping_is_final() {
    let parent = Parent::new();
    let child = Child::new(conf("127.0.0.1:1"));
    let spec = child::host_spec("22222222-2222-2222-2222-222222222222", "grandchild");
    let pin = child.hosts.define_host(&spec, wall()).unwrap();
    let host = (*pin).clone();
    let chart = chart(&host, "a", 1);
    for at in 0..10 {
        assert!(point(&chart, wall() - 100 + at));
    }
    assert!(child.sender.status(&host).is_none(), "nobody asked for it");
    child.sender.start(&host, child::route(&parent.text()));
    wait_until("it runs", || {
        point(&chart, chart.last_updated() + 1);
        child.sender.status(&host).unwrap().state == State::Running
    });
    child.sender.stop(&host, HandshakeReason::RECEIVER_LEFT);
    let status = child.sender.status(&host).unwrap();
    assert_eq!(
        (status.state, status.reason),
        (State::Disabled, HandshakeReason::RECEIVER_LEFT)
    );
    assert!(!chart.is_replicating());
    for _ in 0..10 {
        point(&chart, chart.last_updated() + 1);
    }
    // a run that should not begin can be missed on a busy machine, never seen without a fault
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(child.sender.status(&host).unwrap().state, State::Disabled);
    assert_eq!(child.sender.sending(&host).0.now, 0);

    drop(pin);
    child.hosts.remove_host(&host).unwrap();
    let is_removed = nd_model::HostFlags::REMOVED;
    assert!(host.flags().contains(is_removed));
    child.sender.start(&host, child::route(&parent.text()));
    assert_eq!(child.sender.status(&host).unwrap().state, State::Disabled);
}

/// The daemon ends: its plugins stop after this, and their charts become obsolete.
#[test]
fn after_the_close_nothing_reaches_the_parent() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let chart = chart(&child.local, "a", 1);
    assert!(collect(&chart, wall() - 100));
    run_until_live(&child, &chart, collect);
    child.sender.close(&child.hosts.all());
    chart.set_obsolete(wall());
    // a sample starts a host that does not run
    for _ in 0..10 {
        collect(&chart, chart.last_updated() + 1);
    }
    // a run that should not begin can be missed on a busy machine, never seen without a fault
    std::thread::sleep(Duration::from_millis(100));
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(
        (status.state, status.reason),
        (State::Disabled, HandshakeReason::SHUTDOWN)
    );
    assert!(!parent.seen.lock().charts["system.a"].is_obsolete);
}

#[test]
fn a_host_whose_task_a_bug_stopped_is_sent_again() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    // asked for in the handshake
    child.world.panics.store(true, Ordering::Relaxed);
    let chart = chart(&child.local, "a", 2);
    assert!(collect(&chart, wall() - 5000));
    run_until_live(&child, &chart, collect);
    assert!(!child.world.panics.load(Ordering::Relaxed), "it failed");
    assert_same(&parent, &[chart]);
}

#[test]
fn an_answer_that_a_bug_stopped_is_asked_for_again() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    child
        .sender
        .shared
        .replicator
        .panics
        .store(true, Ordering::Relaxed);
    let chart = chart(&child.local, "a", 2);
    let start = wall() - 5000;
    for at in start..start + 100 {
        collect(&chart, at);
    }
    run_until_live(&child, &chart, collect);
    assert_same(&parent, &[chart]);
    let status = child.sender.status(&child.local).unwrap();
    assert_eq!(status.connections, 2);
}
