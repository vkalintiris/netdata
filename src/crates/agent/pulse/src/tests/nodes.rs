// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of each child and parent, and of what ends their connections.

use super::*;

#[test]
fn a_child_is_counted_in_the_state_it_is_in() {
    let mut daemon = daemon(true);
    let permanent = "netdata.netdata.streaming_inbound_permanent";
    let state = format!("netdata.streaming.in.state.{CHILD}");
    let age = format!("netdata.streaming.in.age.{CHILD}");
    let connection = attach(&daemon.hosts);
    let session = |now, started| Fake {
        session: Some(ChildSession {
            replicates: true,
            replicating: Replicating { now, started },
        }),
        ..running()
    };

    daemon.collect(0, &Figures::default(), Some(&session(0, 0)));
    assert_eq!(daemon.value(permanent, "local"), 1);
    // the contexts of the archived host are not loaded yet
    assert_eq!(daemon.value(permanent, "loading"), 1);
    assert_eq!(daemon.value(permanent, "waiting replication"), 1);
    assert_eq!(daemon.value(&state, "waiting replication"), 1);

    daemon.collect(1, &Figures::default(), Some(&session(2, 2)));
    assert_eq!(daemon.value(permanent, "replicating"), 1);

    daemon.collect(2, &Figures::default(), Some(&session(0, 2)));
    // charts that replicate later do not take it back
    daemon.collect(5, &Figures::default(), Some(&session(1, 3)));
    assert_eq!(daemon.value(permanent, "running"), 1);
    assert_eq!(daemon.value(&state, "running"), 1);
    assert_eq!(daemon.value(&age, "age"), 3);
    assert_eq!(daemon.value("netdata.streaming_outbound", "running"), 1);

    daemon.child.detach(connection, T0 + 6);
    let gone = Fake {
        session: None,
        bytes: 1500,
        ..running()
    };
    daemon.collect(6, &Figures::default(), Some(&gone));
    assert_eq!(daemon.value(permanent, "stale disconnected"), 1);
    assert_eq!(daemon.value(&state, "offline"), 1);
    assert_eq!(daemon.value(&age, "age"), 0);
    // received from the child, and sent to it and to the parent
    let traffic = daemon.chart("netdata.network_streaming");
    assert_eq!(traffic.value("in"), Some(1500));
    assert_eq!(traffic.value("out"), Some(650));
}

#[test]
fn refused_samples_of_a_child_are_charted() {
    let mut daemon = daemon(false);
    let id = format!("netdata.streaming.in.refused.{CHILD}");
    attach(&daemon.hosts);
    daemon.collect(0, &Figures::default(), Some(&running()));
    assert!(daemon.recorder.chart(&id).is_none());

    let mut child = running();
    child.refused.invalid_time = 3;
    child.refused.dimension_gone = 1;
    daemon.collect(1, &Figures::default(), Some(&child));
    let chart = daemon.chart(&id);
    assert_eq!(chart.context, "netdata.streaming.in.refused");
    assert_eq!(chart.label("hostname"), Some("there"));
    assert_eq!(chart.value("invalid time"), Some(3));
    assert_eq!(chart.value("dimension gone"), Some(1));
    assert_eq!(chart.value("clock back"), Some(0));
}

#[test]
fn a_child_that_is_removed_loses_its_charts() {
    let mut daemon = daemon(false);
    let traffic = format!("netdata.streaming.in.traffic.{CHILD}");
    daemon.collect(0, &Figures::default(), Some(&running()));
    let chart = daemon.chart(&traffic);
    assert_eq!(chart.label("machine_guid"), Some(CHILD));
    assert_eq!(chart.label("hostname"), Some("there"));
    assert_eq!(chart.context, "netdata.streaming.in.traffic");
    daemon.hosts.remove_host(&daemon.child).unwrap();
    daemon.collect(1, &Figures::default(), Some(&running()));
    assert!(daemon.chart(&traffic).obsolete);
}

#[test]
fn ends_and_refusals_of_connections_are_counted_by_reason() {
    let mut daemon = daemon(true);
    attach(&daemon.hosts);
    daemon.collect(0, &Figures::default(), Some(&running()));
    let reason = |code: i32| HandshakeReason(code).name().to_ascii_lowercase();
    let rejected = "netdata.streaming_rejections_inbound";
    let left = "netdata.streaming_disconnects_inbound";
    assert_eq!(daemon.value(rejected, "connect"), 7);
    assert_eq!(daemon.value(rejected, &reason(-4)), 2);
    assert_eq!(daemon.value(left, &reason(-13)), 3);
    assert_eq!(daemon.value(left, "connected"), 1);
    let parents = "netdata.streaming_rejections_outbound";
    assert_eq!(daemon.value(parents, "other"), 1);
    assert_eq!(daemon.value(parents, "connect"), 2);
}
