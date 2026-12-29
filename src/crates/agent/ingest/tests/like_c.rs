// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines that the C daemon got, and the charts and points it had afterwards.

#![allow(clippy::unwrap_used)]

mod support;

use nd_ingest::{Child, Replication, Session};
use support::{Daemon, Noted, anomalous, assert_like_c, dimension_points, replay};

fn first_second(log: &str) -> i64 {
    let (time, _) = log.split_once(' ').unwrap();
    time.parse::<i64>().unwrap() / 1_000_000
}

/// Gaps, long silences, counters that wrap and reset, percentages, obsoletion, renames, a change of the interval, labels,
/// variables, slots and dimensions that come late.
#[test]
fn a_scripted_plugin() {
    let log = include_str!("fixtures/plugin-scenario.lines");
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    replay(&daemon, &mut session, log);
    let start = first_second(log);
    assert_like_c(
        &daemon.localhost,
        include_str!("fixtures/plugin-scenario.json"),
        start - 5,
        start + 32,
    );

    // The chart that changes its interval: C answered on its grid of two seconds
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/plugin-scenario.json")).unwrap();
    let chart = daemon.localhost.chart_by_id("s.change").unwrap();
    for (name, wanted) in expected["charts"]["s.change"]["resampled"]
        .as_object()
        .unwrap()
    {
        let stored = dimension_points(&chart.dimension(name).unwrap());
        for point in wanted.as_array().unwrap() {
            let (time, value) = (point[0].as_i64().unwrap(), point[1].as_f64().unwrap());
            let have = stored.iter().find(|p| p.0 == time).map(|p| p.1);
            // the rate after the change follows the microseconds of two different runs
            assert!(
                have.is_some_and(|have| (have - value).abs() < 2e-3 * value),
                "{name} at {time}: {have:?}, C {value}"
            );
        }
    }
}

/// A C child with the same plugin: what it sent to a parent that connected late, so that it replicated first, and what it
/// had afterwards.
#[test]
fn a_child() {
    let log = include_str!("fixtures/child-scenario.lines");
    let (_, log) = log.split_once('\n').unwrap();
    let daemon = Daemon::new();
    daemon.set_time(first_second(log) as u64 * 1_000_000);
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    let reply = replay(&daemon, &mut session, log);
    // what we asked the C child is what it answered
    assert_eq!(
        String::from_utf8(reply).unwrap(),
        include_str!("fixtures/child-scenario.replies")
    );
    let noted = std::mem::take(&mut session.outward().0);
    for expected in ["claim None", "path {\"version\":1,\"streaming_path\":[]}"] {
        assert!(noted.iter().any(|n| n == expected), "{noted:?}");
    }
    session.close();
    let start = first_second(log);
    assert_like_c(
        &host,
        include_str!("fixtures/child-scenario.json"),
        start - 60,
        start + 60,
    );
}

/// The real apps.plugin, for two groups of processes.
#[test]
fn apps_plugin() {
    let log = include_str!("fixtures/apps-plugin.lines");
    let daemon = Daemon::new();
    let mut session = Session::plugin(
        daemon.hosts.clone(),
        daemon.localhost.clone(),
        "apps.plugin",
        1,
        Noted::default(),
    );
    session.set_clock(daemon.clock());
    replay(&daemon, &mut session, log);
    let start = first_second(log);
    let expected = include_str!("fixtures/apps-plugin.json");
    // C was asked while the plugin still ran, one chart after the other
    let parsed: serde_json::Value = serde_json::from_str(expected).unwrap();
    let end = parsed["charts"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|c| c["points"].as_object().unwrap().values())
        .filter_map(|p| p.as_array()?.last()?[0].as_i64())
        .min()
        .unwrap();
    assert_like_c(&daemon.localhost, expected, start - 5, end);
}

/// `BEGIN` with every kind of duration, `END` with and without times, and counters that wrap or start again.
#[test]
fn times_and_resets() {
    let log = include_str!("fixtures/plugin-times.lines");
    let daemon = Daemon::new();
    let mut session = Session::plugin(
        daemon.hosts.clone(),
        daemon.localhost.clone(),
        "times.plugin",
        1,
        Noted::default(),
    );
    session.set_clock(daemon.clock());
    replay(&daemon, &mut session, log);
    let start = first_second(log);
    assert_like_c(
        &daemon.localhost,
        include_str!("fixtures/plugin-times.json"),
        start - 30,
        start + 60,
    );
}

/// A child that uses every encoding of numbers and flags, and keeps sending while its history is replicated.
#[test]
fn encodings_and_replication_among_live_samples() {
    let log = include_str!("fixtures/child-encodings.lines");
    let daemon = Daemon::new();
    daemon.set_time(first_second(log) as u64 * 1_000_000);
    let host = daemon.child_host();
    let child = Child {
        update_every: 1,
        float_baseline: true,
        ml_models: true,
        replication: Replication {
            step: 10,
            ..Replication::default()
        },
    };
    let mut session = Session::child(daemon.hosts.clone(), host.clone(), child, Noted::default());
    session.set_clock(daemon.clock());
    let reply = replay(&daemon, &mut session, log);
    assert_eq!(
        String::from_utf8(reply).unwrap(),
        include_str!("fixtures/child-encodings.replies")
    );
    let expected = include_str!("fixtures/child-encodings.json");
    let start = first_second(log);
    assert_like_c(&host, expected, start - 60, start + 60);

    let parsed: serde_json::Value = serde_json::from_str(expected).unwrap();
    for (id, want) in parsed["charts"].as_object().unwrap() {
        let chart = host.chart_by_id(id).unwrap();
        for (dim, times) in want["anomalous"].as_object().unwrap() {
            let have = anomalous(&chart.dimension(dim).unwrap());
            let wanted: Vec<i64> = times
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t.as_i64())
                .collect();
            assert_eq!(have, wanted, "{id} {dim}");
        }
    }
}
