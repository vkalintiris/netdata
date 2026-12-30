// SPDX-License-Identifier: GPL-3.0-or-later
//! What the recorded runs do not reach: replication corners, function results, the end of a connection and hostile
//! input.

#![allow(clippy::unwrap_used)]

mod support;

use nd_ingest::{Outcome, Session, Stop};
use nd_model::ChartFlags;
use support::{Daemon, Noted, points};

const NOW: i64 = 1_700_000_000;

fn feed(session: &mut Session<Noted>, lines: &str) -> Result<String, Stop> {
    let mut reply = Vec::new();
    for line in lines.split_inclusive('\n') {
        session.feed(line.as_bytes(), &mut reply)?;
    }
    Ok(String::from_utf8(reply).unwrap())
}

fn define(session: &mut Session<Noted>) {
    let lines = "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\n";
    assert_eq!(feed(session, lines), Ok(String::new()));
}

#[test]
fn a_child_is_asked_for_what_is_missing() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    let ended = format!("CHART_DEFINITION_END {} {} {NOW}\n", NOW - 10, NOW);
    let asked = feed(&mut session, &ended).unwrap();
    assert_eq!(
        asked,
        format!("REPLAY_CHART \"t.c\" \"true\" {} {NOW}\n", NOW - 10)
    );
    let chart = host.chart_by_id("t.c").unwrap();
    assert!(chart.is_replicating());
    // the child repeats the end of the definition when it adds a dimension
    assert_eq!(feed(&mut session, &ended), Ok(String::new()));

    // an answer with two points, and the state of the collection
    let answer = format!(
        "RBEGIN ''\nRBEGIN '' {a} {b} {NOW}\nRSET a 5 A\nRBEGIN '' {b} {c} {NOW}\nRSET a 6 A\n\
         RDSTATE a {c}000000 6 6 6\nRSSTATE {c}000000 {c}000000\n\
         REND 1 {a} {c} true {a} {NOW} {NOW}\n",
        a = NOW - 2,
        b = NOW - 1,
        c = NOW,
    );
    assert_eq!(feed(&mut session, &answer), Ok(String::new()));
    assert!(!chart.is_replicating());
    assert_eq!(points(&host, "t.c", "a"), [(NOW - 1, 5.0), (NOW, 6.0)]);
}

/// The storage of this host is a ring of 3600 samples.
#[test]
fn no_more_is_asked_for_than_the_host_can_hold() {
    let daemon = Daemon::new();
    let mut session = daemon.child(daemon.child_host(), false);
    define(&mut session);
    let ended = format!("CHART_DEFINITION_END {} {NOW} {NOW}\n", NOW - 20_000);
    assert_eq!(
        feed(&mut session, &ended).unwrap(),
        format!("REPLAY_CHART \"t.c\" \"true\" {} {NOW}\n", NOW - 3600)
    );
    session.close();
}

/// What the lines that did something for replication did, in their order.
fn outcomes(session: &mut Session<Noted>, lines: &str) -> Vec<Outcome> {
    let mut reply = Vec::new();
    let lines = lines.split_inclusive('\n');
    let all = lines.map(|line| session.feed(line.as_bytes(), &mut reply).unwrap());
    all.filter(|outcome| *outcome != Outcome::Nothing).collect()
}

/// A line of a result can look like a line of the protocol.
#[test]
fn only_lines_that_were_applied_count() {
    let daemon = Daemon::new();
    let mut session = daemon.child(daemon.child_host(), false);
    define(&mut session);
    let body = "FUNCTION_RESULT_BEGIN 00000000-0000-0000-0000-000000000001 200 text/plain 0\n\
                REND 1 1 1 true 1 1 1\nCHART_DEFINITION_END 1 1 1\nFUNCTION_RESULT_END\n\
                JSON STREAM_PATH\nREND\nCHART_DEFINITION_END\nJSON_PAYLOAD_END\n";
    assert_eq!(outcomes(&mut session, body), []);
    assert_eq!(session.outward().0.len(), 2);
    let ended = format!("CHART_DEFINITION_END {} {NOW} {NOW}\n", NOW - 10);
    assert_eq!(
        outcomes(&mut session, &ended),
        [Outcome::Defined { asked: true }]
    );
    // the child repeats it when it adds a dimension
    assert_eq!(
        outcomes(&mut session, &ended),
        [Outcome::Defined { asked: false }]
    );
    let answer = |live| format!("RBEGIN t.c\nREND 1 1 1 {live} 1 {NOW} {NOW}\n");
    assert_eq!(
        outcomes(&mut session, &answer(false)),
        [Outcome::Answered { asked: true }]
    );
    assert_eq!(
        outcomes(&mut session, &answer(true)),
        [Outcome::Answered { asked: false }]
    );
    session.close();
}

#[test]
fn values_outside_a_window_are_ignored() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    // a window of the future is refused, and then even an unknown dimension does not matter
    let lines = format!(
        "RBEGIN '' {} {} {NOW}\nRSET nosuch 1 A\n",
        NOW + 100,
        NOW + 101
    );
    assert_eq!(feed(&mut session, &lines), Ok(String::new()));
    let lines = format!("RBEGIN '' {} {NOW} {NOW}\nRSET nosuch 1 A\n", NOW - 1);
    assert!(matches!(feed(&mut session, &lines), Err(Stop::Protocol(_))));
    session.close();
}

#[test]
fn answers_that_bring_nothing_end_after_three() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    let stored = format!("BEGIN2 t.c 1 {NOW} #\nSET2 a 1 # A\nEND2\n");
    feed(&mut session, &stored).unwrap();
    // the child keeps saying that it has more, but nothing that we do not have
    let empty = format!(
        "RBEGIN t.c\nREND 1 {a} {NOW} false {a} {NOW} {NOW}\n",
        a = NOW - 5
    );
    let chart = host.chart_by_id("t.c").unwrap();
    for _ in 0..2 {
        let asked = feed(&mut session, &empty).unwrap();
        assert_eq!(asked, "REPLAY_CHART \"t.c\" \"true\" 0 0\n");
    }
    chart.set_flags(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    feed(&mut session, &empty).unwrap();
    assert!(!chart.is_replicating(), "we let the chart go live");
}

#[test]
fn a_lost_connection_ends_replications() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    let ended = format!("CHART_DEFINITION_END {} {NOW} {NOW}\n", NOW - 10);
    feed(&mut session, &ended).unwrap();
    session.close();
    assert!(!host.chart_by_id("t.c").unwrap().is_replicating());
}

#[test]
fn points_of_a_group_that_does_not_end_stay() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    // nobody will send them again
    let off = nd_ingest::Replication {
        enabled: false,
        ..Default::default()
    };
    let mut session = daemon.child_with(host.clone(), false, off);
    define(&mut session);
    let lines = format!(
        "BEGIN2 t.c 1 {NOW} #\nSET2 a 7 # A\nBEGIN2 t.c 1 {} #\nSET2 a 8 # A\n",
        NOW + 1
    );
    feed(&mut session, &lines).unwrap();
    session.close();
    assert_eq!(points(&host, "t.c", "a"), [(NOW, 7.0), (NOW + 1, 8.0)]);
}

#[test]
fn a_plugin_that_ends_leaves_its_charts_obsolete() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    define(&mut session);
    session.close();
    let chart = daemon.localhost.chart_by_id("t.c").unwrap();
    assert!(chart.flags().contains(ChartFlags::OBSOLETE));
}

#[test]
fn functions_go_out_and_their_results_come_back() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let id = "00000000000000000000000000000001";
    let lines = format!(
        "FUNCTION GLOBAL 'f' 0 'help'\nFUNCTION_PROGRESS {id} 1 2\n\
         FUNCTION_RESULT_BEGIN {id} 200 application/json {}\n{{}}\nFUNCTION_RESULT_END\n\
         FUNCTION_RESULT_BEGIN nonsense 200 text/plain 1\nSET\nFUNCTION_RESULT_END\n\
         FUNCTION_DEL GLOBAL 'f'\nCONFIG a:b delete\n",
        NOW + 60
    );
    feed(&mut session, &lines).unwrap();
    assert_eq!(
        session.outward().0,
        [
            "function local f timeout=10",
            "progress 1/2",
            &format!("result 200 {} \"{{}}\\n\"", NOW + 60),
            "del f",
            "config a:b",
        ]
    );
    assert_eq!(session.collections(), 5);
}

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
    assert!(chart.labels().len() <= 4096 + 2);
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

/// A child that was an hour ahead is right again: what it collected meanwhile is asked for, from the last sample that is
/// not of the future.
#[test]
fn after_a_child_was_ahead_its_history_is_asked_for() {
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    let stored = |at: i64| format!("BEGIN2 t.c 1 {at} #\nSET2 a 1 # A\nEND2\n");
    for at in [NOW - 30, NOW - 29, NOW + 900, NOW + 901] {
        feed(&mut session, &stored(at)).unwrap();
    }
    // it connects again
    define(&mut session);
    let ended = format!("CHART_DEFINITION_END {} {NOW} {NOW}\n", NOW - 100);
    assert_eq!(
        feed(&mut session, &ended).unwrap(),
        format!("REPLAY_CHART \"t.c\" \"true\" {} {NOW}\n", NOW - 29)
    );
    session.close();
}

/// The clock of a child stays an hour ahead. By our clock it lacks the last hour each time it connects, so it is asked for
/// that, and what it sends again must not start its charts again.
#[test]
fn a_child_that_stays_ahead_keeps_its_history_when_it_connects_again() {
    const AHEAD: i64 = NOW + 3600;
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    for at in AHEAD - 100..=AHEAD - 5 {
        let live = format!("BEGIN2 t.c 1 {at} #\nSET2 a 1 # A\nEND2\n");
        feed(&mut session, &live).unwrap();
    }
    session.close();

    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    let first = NOW - 5000;
    let ended = format!("CHART_DEFINITION_END {first} {AHEAD} {AHEAD}\n");
    let asked = feed(&mut session, &ended).unwrap();
    assert_eq!(
        asked,
        format!("REPLAY_CHART \"t.c\" \"true\" {NOW} {NOW}\n")
    );
    let mut answer = String::from("RBEGIN t.c\n");
    for at in NOW + 1..=AHEAD {
        answer += &format!("RBEGIN '' {} {at} {AHEAD}\nRSET a 1 A\n", at - 1);
    }
    answer += &format!("REND 1 {first} {AHEAD} true {NOW} {AHEAD} {AHEAD}\n");
    feed(&mut session, &answer).unwrap();
    session.close();
    let ends: Vec<_> = points(&host, "t.c", "a").iter().map(|p| p.0).collect();
    assert_eq!(ends, (AHEAD - 100..=AHEAD).collect::<Vec<_>>());
}

/// The clock of a child stays an hour ahead, and it gets a dimension while it is connected. Its answer has the last hour
/// again, also what came over this connection.
#[test]
fn a_child_that_stays_ahead_keeps_its_history_when_it_gets_a_dimension() {
    const AHEAD: i64 = NOW + 3600;
    let daemon = Daemon::new();
    let host = daemon.child_host();
    let mut session = daemon.child(host.clone(), false);
    define(&mut session);
    for at in AHEAD - 200..=AHEAD {
        let live = format!("BEGIN2 t.c 1 {at} #\nSET2 a 1 # A\nEND2\n");
        feed(&mut session, &live).unwrap();
    }

    define(&mut session);
    let first = NOW - 5000;
    let more = format!("DIMENSION b\nCHART_DEFINITION_END {first} {AHEAD} {AHEAD}\n");
    let asked = feed(&mut session, &more).unwrap();
    assert!(asked.starts_with("REPLAY_CHART"), "{asked}");
    let mut answer = String::from("RBEGIN t.c\n");
    // the child has lost what is older
    for at in AHEAD - 150..=AHEAD {
        answer += &format!(
            "RBEGIN '' {} {at} {AHEAD}\nRSET a 1 A\nRSET b 1 A\n",
            at - 1
        );
    }
    answer += &format!("REND 1 {first} {AHEAD} true {NOW} {AHEAD} {AHEAD}\n");
    feed(&mut session, &answer).unwrap();
    session.close();
    for (dimension, first) in [("a", AHEAD - 200), ("b", AHEAD - 150)] {
        let ends: Vec<_> = points(&host, "t.c", dimension)
            .iter()
            .map(|p| p.0)
            .collect();
        assert_eq!(ends, (first..=AHEAD).collect::<Vec<_>>(), "{dimension}");
    }
}
