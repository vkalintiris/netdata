// SPDX-License-Identifier: GPL-3.0-or-later
//! The history and the live samples of a child arrive, whatever happens to the connection.

use std::time::Duration;

use nd_stream_proto::{Capabilities, conf::StreamConf, handshake::HandshakeReason as Reason};
use nd_test::{wait_until, write_files};

use super::super::settings::Times;
use super::parent::{KEY, Options, Parent, RawChild};
use super::{CHART, RAW, ROOM, assert_same, fill, is_live, run};
use crate::send::tests::child::{self, Child, chart, conf, wall};

fn with_compression(name: Option<&str>) -> Options {
    match name {
        Some(name) => Options::default().with("compression algorithms order", name),
        None => Options::default().with("enable compression", "no"),
    }
}

#[test]
fn history_then_live_with_every_compression() {
    let all = [
        (Some("zstd"), Capabilities::ZSTD),
        (Some("lz4"), Capabilities::LZ4),
        (Some("gzip"), Capabilities::GZIP),
        (Some("brotli"), Capabilities::BROTLI),
        (None, Capabilities::empty()),
    ];
    let any = all
        .iter()
        .fold(Capabilities::empty(), |any, one| any | one.1);
    for (name, capability) in all {
        let parent = Parent::new(with_compression(name));
        let child = Child::new(conf(&parent.address.to_string()));
        let charts = [chart(&child.local, "a", 3), chart(&child.local, "b", 1)];
        for chart in &charts {
            fill(chart, 9000);
        }
        run(&charts, || is_live(&parent, &child));
        let mut more = 300;
        run(&charts, || {
            more -= 1;
            more == 0
        });
        assert_same(&parent, &child, &charts);
        let host = parent.host(child::LOCAL).unwrap();
        assert_eq!(&*host.info().hostname, "child");
        let status = parent.receivers.status(&host).unwrap();
        assert!(status.bytes_in > 1000 && status.bytes_out > 100);
        let connection = status.connection.unwrap();
        assert_eq!(connection.capabilities & any, capability);
        assert_eq!(connection.ends.unwrap().local, parent.address);
        assert!(!connection.tls);
        assert_eq!(parent.receivers.connected(), 1);
        let us = parent.hosts.localhost().unwrap();
        assert_eq!(us.labels().get("_is_parent").map(|v| &**v), Some("true"));
        // the higher tier has the same samples
        let theirs = host.chart_by_id(&charts[0].id).unwrap();
        assert!(theirs.dimensions()[0].metrics[1].retention().is_some());
        child.sender.stop(&child.local, Reason::SHUTDOWN);
        wait_until("the child is gone", || parent.receivers.connected() == 0);
        assert_eq!(parent.endings(), [Reason::CLOSED_BY_REMOTE]);
        assert_eq!(us.labels().get("_is_parent").map(|v| &**v), Some("false"));
    }
}

#[test]
fn nothing_is_lost_when_connections_break() {
    let parent = Parent::new(Options::default());
    let child = Child::new(conf(&parent.address.to_string()));
    let charts = [chart(&child.local, "a", 2), chart(&child.local, "b", 2)];
    for chart in &charts {
        fill(chart, 20_000);
    }
    for round in 0..15 {
        run(&charts, || is_live(&parent, &child));
        let host = parent.host(child::LOCAL).unwrap();
        let limit = nd_test::LIMIT;
        assert!(
            parent
                .receivers
                .disconnect(&host, Reason::SIGNALED_TO_STOP, limit)
        );
        // the child may be back already, as it does not wait after a connection that lasted
        // a gap in the live stream, long or short
        let mut more = round * 10;
        run(&charts, || {
            more -= 1;
            more <= 0
        });
    }
    run(&charts, || is_live(&parent, &child));
    assert_same(&parent, &child, &charts);
    let host = parent.host(child::LOCAL).unwrap();
    let bytes = parent.receivers.status(&host).unwrap().bytes_in;
    assert!(bytes > 10_000);
}

#[test]
fn without_replication_there_is_only_what_comes_live() {
    let parent = Parent::new(Options::default().with("enable replication", "no"));
    let child = Child::new(conf(&parent.address.to_string()));
    let chart = chart(&child.local, "a", 1);
    fill(&chart, 5000);
    let charts = [chart];
    let has_some = || {
        let host = parent.host(child::LOCAL)?;
        let theirs = host.chart_by_id(&charts[0].id)?;
        let has = theirs.dimensions().first()?.metrics.first()?.retention()?;
        (has.last > has.first + 10).then_some(has.first)
    };
    run(&charts, || has_some().is_some());
    assert!(has_some().unwrap() >= wall() - ROOM);
}

#[test]
fn history_that_does_not_come_ends_the_connection() {
    let parent = Parent::new(Options {
        times: Times {
            replication: Duration::from_millis(300),
            ..Options::default().times
        },
        ..Options::default()
    });
    let mut child = RawChild::accepted(&parent, RAW);
    let now = wall();
    child.send(&format!(
        "{CHART}CHART_DEFINITION_END {} {now} {now}\n",
        now - 500
    ));
    child.expect("REPLAY_CHART \"app.x\" ");
    let host = parent.host(RAW).unwrap();
    let receiving = parent.receivers.receiving(&host);
    assert_eq!((receiving.now, receiving.started), (1, 1));
    wait_until("it is gone", || !parent.endings().is_empty());
    assert_eq!(parent.endings(), [Reason::REPLICATION_STALLED]);
    assert!(!host.chart_by_id("app.x").unwrap().is_replicating());
}

/// Only complete seconds count: what was cut in the middle is asked for again.
#[test]
fn a_connection_that_ends_inside_a_second_loses_nothing() {
    let parent = Parent::new(Options::default());
    let now = wall() / 10 * 10;
    let mut child = RawChild::accepted(&parent, RAW);
    let end = |child: &mut RawChild| {
        child.send(&format!(
            "{CHART}CHART_DEFINITION_END {} {now} {now}\n",
            now - 100
        ));
        child.expect("REPLAY_CHART \"app.x\" ")
    };
    end(&mut child);
    child.send(&format!(
        "RBEGIN 'app.x' {} {} {now}\nRSET 'd' 5 ''\nRBEGIN 'app.x' {} {} {now}\nRSET 'd' 6",
        now - 51,
        now - 50,
        now - 50,
        now - 49
    ));
    let stored = || {
        let chart = parent.host(RAW)?.chart_by_id("app.x")?;
        let has = chart.dimensions().first()?.metrics[0].retention()?;
        Some(has.last)
    };
    wait_until("the row is there", || stored().is_some());
    drop(child);
    wait_until("it is gone", || !parent.endings().is_empty());
    let mut child = RawChild::accepted(&parent, RAW);
    let asked = end(&mut child);
    let last = stored().unwrap();
    assert!(asked.contains(&format!(" {last} ")), "{asked} after {last}");
    assert!(last < now - 48);
}

/// child -> parent -> grandparent, and the connections break on both sides of the parent.
#[test]
fn a_parent_passes_its_children_on() {
    const GRANDPARENT: &str = "66666666-6666-6666-6666-666666666666";
    let top = Parent::new(Options {
        guid: GRANDPARENT,
        ..Options::default()
    });
    let middle = Parent::new(
        Options::default()
            .with("proxy enabled", "yes")
            .with("proxy destination", top.address.to_string())
            .with("proxy api key", KEY),
    );
    let child = Child::new(conf(&middle.address.to_string()));
    let charts = [chart(&child.local, "a", 2), chart(&child.local, "b", 1)];
    for chart in &charts {
        fill(chart, 6000);
    }
    let all_live = || is_live(&middle, &child) && is_live(&top, &child);
    run(&charts, all_live);
    for broken in [&middle, &top] {
        let host = broken.host(child::LOCAL).unwrap();
        let limit = nd_test::LIMIT;
        assert!(
            broken
                .receivers
                .disconnect(&host, Reason::SIGNALED_TO_STOP, limit)
        );
        run(&charts, all_live);
    }
    assert_same(&middle, &child, &charts);
    assert_same(&top, &child, &charts);
    let host = top.host(child::LOCAL).unwrap();
    assert_eq!(host.info().system.hops, 2);
    // the path is known to everybody
    let ids = |json: &str| {
        let path: serde_json::Value = serde_json::from_str(json).unwrap();
        let agents = path["streaming_path"].as_array().unwrap().clone();
        agents
            .iter()
            .map(|a| a["host_id"].to_string())
            .collect::<Vec<_>>()
    };
    wait_until("the child knows its path", || {
        let link = child.sender.link(&child.local);
        let agent = Default::default();
        ids(&link.path_json(&child.local, &agent, Default::default(), wall())).len() == 3
    });
    // the end of a child is the end of its stream to the grandparent
    child.sender.stop(&child.local, Reason::SHUTDOWN);
    wait_until("nobody streams", || top.receivers.connected() == 0);
    // the middle says that its child left, not why, and counts only what a connection sends
    let passed_on = middle.host(child::LOCAL).unwrap();
    let sent = middle.sender.status(&passed_on).unwrap();
    assert_eq!(sent.reason, Reason::RECEIVER_LEFT);
    assert!(!sent.parents.is_empty());
    for parent in &sent.parents {
        assert_eq!(parent.last_handshake, Reason::RECEIVER_LEFT);
    }
    assert_eq!(sent.traffic, Default::default());
}

#[test]
fn encrypted() {
    let made = rcgen::generate_simple_self_signed(vec!["parent.example".into()]).unwrap();
    let directory = tempfile::tempdir().unwrap();
    write_files(
        directory.path(),
        &[
            ("key", &made.signing_key.serialize_pem()),
            ("pem", &made.cert.pem()),
        ],
    );
    let file = |name| directory.path().join(name);
    let parent = Parent::new(Options {
        tls: Some(nd_http::TlsConfig {
            key: file("key"),
            certificate: file("pem"),
            version: "1.3".into(),
            ciphers: "none".into(),
        }),
        ..Options::default()
    });
    let settings: StreamConf = conf(&format!("{}:SSL", parent.address));
    let child = Child::new(settings);
    let charts = [chart(&child.local, "a", 2)];
    fill(&charts[0], 9000);
    run(&charts, || is_live(&parent, &child));
    assert_same(&parent, &child, &charts);
    let host = parent.host(child::LOCAL).unwrap();
    assert!(
        parent
            .receivers
            .status(&host)
            .unwrap()
            .connection
            .unwrap()
            .tls
    );
}
