// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines that no good peer sends: they are bounded, and what is long stays whole.

use nd_model::ChartFlags;

use crate::daemon::{Daemon, define, feed, send};

/// The groups that wait for their end do not grow without limit.
#[test]
fn hostile_groups_are_bounded() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    define(&mut session);
    let mut reply = Vec::new();
    for i in 0..20_000 {
        let line = format!("CLABEL l{i} v 1\n");
        session.feed(line.as_bytes(), &mut reply).unwrap();
        session.feed(b"BEGIN t.c\n", &mut reply).unwrap();
        session.feed(b"SET a = 1\n", &mut reply).unwrap();
    }
    session.feed(b"CHART t.c\n", &mut reply).unwrap();
    for i in 0..20_000 {
        let line = format!("CLABEL l{i} v 1\n");
        session.feed(line.as_bytes(), &mut reply).unwrap();
    }
    session.feed(b"CLABEL_COMMIT\n", &mut reply).unwrap();
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    let kept = chart.labels().len();
    assert!((4096..=4096 + 2).contains(&kept), "{kept}");
}

/// Bytes that are not UTF-8 name the same dimension however they are written, and take no memory each time.
#[test]
fn ids_that_read_alike_are_one_dimension() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let mut reply = Vec::new();
    for line in [
        &b"CHART t.c\n"[..],
        b"DIMENSION \xff\n",
        b"BEGIN t.c\n",
        b"SET \xfe = 3\n",
        b"SET \xfd = 4\n",
        b"END\n",
    ] {
        session.feed(line, &mut reply).unwrap();
    }
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    assert_eq!(chart.dimensions().len(), 1);
}

/// Anybody can give a process a name of any length, and plugins make ids of them. The C daemon ends such a plugin.
#[test]
fn a_chart_with_a_long_id_collects() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    for long in ["x".repeat(5000), "\u{4e2d}".repeat(2000)] {
        let id = format!("t.{long}");
        let define = format!("CHART {id} '' T u f ctx line 1 1 hidden\nDIMENSION {long}\n");
        let collect = format!("BEGIN {id}\nSET {long} = 1\nEND\n");
        let again = format!("CHART {id}\n");
        feed(
            &mut session,
            &format!("{define}{collect}{collect}{again}{collect}"),
        )
        .unwrap();
        let chart = daemon.hosts.localhost().unwrap().chart_by_id(&id).unwrap();
        assert!(chart.id.len() < 1200);
        assert!(chart.flags().contains(ChartFlags::HIDDEN));
    }
    assert_eq!(session.collections(), 6);
}

#[test]
fn long_texts_of_a_peer_stay_whole() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let long = "é".repeat(3000);
    let lines = format!("CHART t.c '' {long} u f c line 1 1\nDIMENSION {long} {long}\n");
    send(&mut session, &lines);
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    assert_eq!(*chart.info().title, *long);
    let dimension = chart.dimension(&long).unwrap();
    assert_eq!(*dimension.info().name, *long);
}
