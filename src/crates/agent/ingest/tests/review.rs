// SPDX-License-Identifier: GPL-3.0-or-later
//! What a review found: removed charts, virtual nodes that cannot be taken, labels, stuck replications, who owns a
//! chart, and charts that are removed while their lines arrive.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use nd_ingest::{Definers, Session, Stop};
use nd_model::ChartFlags;
use support::{CHILD, Daemon, LOCAL, Noted, points};

const NOW: i64 = 1_700_000_000;

fn feed(session: &mut Session<Noted>, lines: &str) -> Result<String, Stop> {
    let mut reply = Vec::new();
    for line in lines.split_inclusive('\n') {
        session.feed(line.as_bytes(), &mut reply)?;
    }
    Ok(String::from_utf8(reply).unwrap())
}

fn later(daemon: &Daemon, seconds: i64) {
    daemon.set_time((NOW + seconds) as u64 * 1_000_000);
}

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
    stays.remove_dimension(&dimension);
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
fn a_virtual_node_with_our_guid_is_skipped() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let other = "55555555-5555-5555-5555-555555555555";
    let lines = format!(
        "HOST_DEFINE {LOCAL} me\nHOST_LABEL site x\nHOST_DEFINE_END\n\
         CHART t.skipped '' T u f ctx line 1 1\nDIMENSION a\nBEGIN t.skipped\nSET a = 1\nEND\n\
         VARIABLE HOST v = 1\nFUNCTION GLOBAL f 1 help\n\
         HOST {LOCAL}\nCHART t.skipped_too\n\
         HOST_DEFINE {other} other\nHOST_DEFINE_END\nCHART t.theirs '' T u f ctx line 1 1\n\
         HOST localhost\nCHART t.ours '' T u f ctx line 1 1\n"
    );
    assert_eq!(feed(&mut session, &lines), Ok(String::new()));
    for id in ["t.skipped", "t.skipped_too", "t.theirs"] {
        assert!(daemon.localhost.chart_by_id(id).is_none(), "{id}");
    }
    assert!(daemon.localhost.chart_by_id("t.ours").is_some());
    let guid = nd_model::machine_guid(other).unwrap();
    let theirs = daemon.hosts.by_guid(&guid).unwrap();
    assert!(theirs.chart_by_id("t.theirs").is_some());
    assert!(session.outward().0.is_empty());
}

/// The child may go later, so the node is not given up.
#[test]
fn a_virtual_node_that_a_child_still_has_is_tried_again() {
    let daemon = Daemon::new();
    let _child = daemon.child_host();
    let mut session = daemon.plugin();
    let lines = format!("HOST_DEFINE {CHILD} node\nHOST_DEFINE_END\n");
    assert_eq!(feed(&mut session, &lines), Err(Stop::Retry));
}

#[test]
fn a_label_without_commit_shows() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let lines = "CHART t.c '' T u f ctx line 1 1\nCLABEL first 1 1\nCLABEL_COMMIT\nCHART t.c\nCLABEL second 2 1\n";
    feed(&mut session, lines).unwrap();
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    let has = |name: &str| chart.labels().get(name).map(|v| v.to_string());
    assert_eq!(has("second"), Some("2".into()));
    assert_eq!(has("first"), Some("1".into()), "only a commit removes");
    feed(&mut session, "CLABEL_COMMIT\n").unwrap();
    assert_eq!(has("first"), None);
}

#[test]
fn answers_with_data_do_not_add_up_as_stuck() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    later(&daemon, 0);
    let lines = format!(
        "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\nBEGIN2 t.c 1 {NOW} #\nSET2 a 1 # A\nEND2\n"
    );
    feed(&mut session, &lines).unwrap();
    let chart = host.chart_by_id("t.c").unwrap();
    chart.set_flags(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    // the child has nothing newer than we have, but keeps sending points
    let answer = format!(
        "RBEGIN t.c {} {NOW} {NOW}\nRSET a 1 A\nREND 1 {a} {NOW} false {a} {NOW} {NOW}\n",
        NOW - 1,
        a = NOW - 5
    );
    for _ in 0..5 {
        feed(&mut session, &answer).unwrap();
        assert!(chart.is_replicating(), "it has data: we go on");
    }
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

#[test]
fn a_row_cut_by_a_lost_connection_is_not_stored() {
    let define = "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\nDIMENSION b\n";
    let live = format!("BEGIN2 t.c 1 {NOW} #\nSET2 a 6 # A\n");
    let replayed = format!("RBEGIN t.c {} {NOW} {}\nRSET a 6 A\n", NOW - 1, NOW + 10);
    for cut in [live, replayed] {
        let daemon = Daemon::new();
        let host = daemon.child_host();
        let mut session = daemon.child(host.clone(), false);
        later(&daemon, 0);
        let whole = format!(
            "{define}BEGIN2 t.c 1 {} #\nSET2 a 5 # A\nSET2 b 5 # A\nEND2\n",
            NOW - 1
        );
        feed(&mut session, &whole).unwrap();
        feed(&mut session, &cut).unwrap();
        session.close();
        assert_eq!(points(&host, "t.c", "a"), [(NOW - 1, 5.0)], "{cut}");
    }
}
