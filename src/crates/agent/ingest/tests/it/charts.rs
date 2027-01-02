// SPDX-License-Identifier: GPL-3.0-or-later
//! The life of a chart: who makes it obsolete, and what happens when it is removed while its lines arrive.

use std::sync::Arc;

use nd_ingest::Definers;
use nd_model::ChartFlags;

use crate::daemon::{Daemon, NOW, feed, later, points};

#[test]
fn what_was_removed_is_freed_and_can_come_back() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    later(&daemon, 0);
    let define = "CHART SLOT:1 t.gone '' T u f ctx line 1 1\nDIMENSION SLOT:1 a\n\
                  CHART SLOT:2 t.stays '' T u f ctx line 1 1\nDIMENSION SLOT:1 a\nDIMENSION SLOT:2 b\n";
    feed(&mut session, define).unwrap();
    let gone = host.chart_by_id("t.gone").unwrap();
    let stays = host.chart_by_id("t.stays").unwrap();
    let (chart, dimension) = (Arc::downgrade(&gone), stays.dimension("a").unwrap());
    stays.set_dimension_obsolete(&dimension);
    // long after, the cleanup removes it
    assert_eq!(daemon.hosts.clean_up(4_000_000_000).dimensions, 1);
    let dimension_gone = Arc::downgrade(&dimension);
    gone.remove();
    drop((gone, dimension));

    // lines of another chart, some time later
    later(&daemon, 60);
    feed(
        &mut session,
        "BEGIN SLOT:2 t.stays\nSET SLOT:2 b = 1\nEND\n",
    )
    .unwrap();
    assert!(chart.upgrade().is_none(), "the removed chart is held");
    assert!(
        dimension_gone.upgrade().is_none(),
        "the removed dimension is held"
    );

    // both come back, by their slots
    let back = "CHART SLOT:1 t.gone '' T u f ctx line 1 1\nDIMENSION SLOT:1 a\n\
                BEGIN2 SLOT:1 t.gone 1 1700000061 #\nSET2 SLOT:1 a 5 # A\nEND2\n\
                CHART SLOT:2 t.stays\nDIMENSION SLOT:1 a\n\
                BEGIN2 SLOT:2 t.stays 1 1700000061 #\nSET2 SLOT:2 b 6 # A\nSET2 SLOT:1 a 7 # A\nEND2\n";
    later(&daemon, 61);
    feed(&mut session, back).unwrap();
    assert_eq!(points(&host, "t.gone", "a"), [(NOW + 61, 5.0)]);
    assert_eq!(points(&host, "t.stays", "a"), [(NOW + 61, 7.0)]);
    assert!(points(&host, "t.stays", "b").ends_with(&[(NOW + 61, 6.0)]));
}

#[test]
fn only_the_last_definer_makes_a_chart_obsolete() {
    let daemon = Daemon::new();
    let definers = Definers::default();
    let plugin = || {
        let mut session = daemon.plugin();
        session.share_definers(&definers);
        session
    };
    let (mut first, mut second, mut reader) = (plugin(), plugin(), plugin());
    let define = "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\n";
    feed(&mut first, define).unwrap();
    feed(&mut second, define).unwrap();
    feed(&mut reader, "BEGIN t.c\nSET a = 1\nEND\n").unwrap();
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    let obsolete = || chart.flags().contains(ChartFlags::OBSOLETE);
    reader.close();
    first.close();
    assert!(!obsolete());
    second.close();
    assert!(obsolete());
}

#[test]
fn a_chart_removed_between_the_lines_of_a_point_is_defined_again() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    later(&daemon, 0);
    let define = "CHART t.c '' T u f ctx line 1 1\nCLABEL l v 1\nCLABEL_COMMIT\nDIMENSION a\n";
    feed(&mut session, define).unwrap();
    let chart = || host.chart_by_id("t.c");
    let remove = || assert!(chart().unwrap().remove());

    // BEGIN2 .. END2
    feed(&mut session, &format!("BEGIN2 t.c 1 {NOW} #\n")).unwrap();
    remove();
    feed(&mut session, "SET2 a 5 # A\nEND2\n").unwrap();
    assert_eq!(points(&host, "t.c", "a"), [(NOW, 5.0)]);
    assert_eq!(
        chart().unwrap().labels().get("l").map(|v| v.to_string()),
        Some("v".into())
    );

    // between SET2 and END2
    feed(
        &mut session,
        &format!("BEGIN2 t.c 1 {} #\nSET2 a 6 # A\n", NOW + 1),
    )
    .unwrap();
    remove();
    feed(&mut session, "END2\n").unwrap();
    assert!(points(&host, "t.c", "a").contains(&(NOW + 1, 6.0)));

    // BEGIN .. DIMENSION, SET, END
    feed(&mut session, "BEGIN t.c\n").unwrap();
    remove();
    feed(&mut session, "DIMENSION b\nSET a = 1\nSET b = 2\nEND\n").unwrap();
    assert_eq!(chart().unwrap().dimensions().len(), 2);
}

#[test]
fn a_begin_keeps_an_obsolete_chart_from_the_cleanup() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    later(&daemon, 0);
    feed(
        &mut session,
        "CHART t.c '' T u f ctx line 1 1 obsolete\nDIMENSION a\n",
    )
    .unwrap();
    later(&daemon, 1_000_000);
    feed(&mut session, "BEGIN t.c\n").unwrap();
    daemon.hosts.clean_up(NOW + 1_000_000);
    let chart = daemon.localhost.chart_by_id("t.c").expect("cleaned up");
    feed(&mut session, "SET a = 1\nEND\n").unwrap();
    assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
}
