// SPDX-License-Identifier: GPL-3.0-or-later
//! What people are told over a restart.

use crate::messages::MOST_AT_ONCE as AT_ONCE;
use crate::tests::messages::FOR_CRITICAL;
use netdata_health_engine::engine::Status;

use crate::tests::{
    daemon::{Daemon, RAISED, directory, hang, statuses},
    harness::Setup,
};

#[test]
fn people_are_told_once_and_once_more_after_a_restart() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    assert_eq!(daemon.status(), Some(Status::Clear));
    assert_eq!(daemon.told(), []);
    daemon.run(5, 15);
    let warned = ("WARNING".to_owned(), "CLEAR".to_owned());
    assert_eq!(daemon.told(), std::slice::from_ref(&warned));
    let (clock, database) = (daemon.stage.clock.clone(), daemon.stage.database.clone());
    drop(daemon);
    clock.pass(3);
    let again = || Setup {
        clock: clock.clone(),
        database: database.clone(),
        ..Setup::new(directory.path())
    };
    let mut daemon = Daemon::new(again());
    daemon.run(5, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    // As in the reference, whose scenario `restart` has it too: the log is loaded with a removal of each alert, which has the
    // flags of the entry before it, and so passes for the last message.
    let warned = ("WARNING".to_owned(), "UNINITIALIZED".to_owned());
    assert_eq!(daemon.told(), [warned]);
    daemon.stage.health.reload();
    daemon.run(5, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.told(), []);
    daemon.run(5, 1);
    assert_eq!(daemon.told().len(), 1);
    // no number is used twice
    let twice = "SELECT COUNT(*) FROM (SELECT 1 FROM health_log_detail GROUP BY alarm_id, alarm_event_id HAVING COUNT(*) > 1)";
    assert_eq!(daemon.count(twice), 0);
}

/// The status when the scripts start to hang, and then: what is told after a restart.
#[test]
fn what_was_not_told_is_told_after_a_restart() {
    let told = |status: &str| Some(status.to_owned());
    for is_killed in [false, true] {
        for (values, now, expected) in [
            // the scripts work for the first value; the second message waits behind one that hangs
            // nobody knows whether the CLEAR arrived
            ([15, 1, 1], 1, told("CLEAR")),
            ([15, 1, 1], 15, told("WARNING")),
            ([15, 25, 1], 1, told("CLEAR")),
            // the script of the critical one had started
            ([15, 25, 1], 25, None),
            ([1, 15, 25], 25, told("CRITICAL")),
            ([1, 15, 25], 1, told("CLEAR")),
            ([1, 1, 1], 1, None),
            ([1, 1, 1], 15, told("WARNING")),
            // over while the daemon was away
            ([15, 15, 15], 1, told("CLEAR")),
            // still raised: a new daemon says so once more
            ([15, 15, 15], 15, told("WARNING")),
        ] {
            let directory = directory(RAISED);
            let mut daemon = Daemon::of(directory.path());
            daemon.run(3, 1);
            daemon.run(2, values[0]);
            daemon.told();
            hang(&daemon, true);
            daemon.run(2, values[1]);
            daemon.run(2, values[2]);
            let mut daemon = daemon.restart(directory.path(), is_killed);
            daemon.run(4, now);
            let statuses: Vec<_> = daemon
                .told()
                .into_iter()
                .map(|(status, _)| status)
                .collect();
            let expected: Vec<_> = expected.into_iter().collect();
            assert_eq!(
                statuses, expected,
                "{values:?}, then {now}, killed: {is_killed}"
            );
            // once
            let mut daemon = daemon.restart(directory.path(), is_killed);
            daemon.run(4, 1);
            let again = usize::from(now > 10);
            assert_eq!(daemon.told().len(), again, "{values:?}, then {now}, again");
        }
    }
}

#[test]
fn a_resolved_alert_is_told_once_whatever_starts_after_it() {
    for repeat in ["", "repeat: warning 60s\n"] {
        let directory = directory(&RAISED.replace("to: ", &format!("{repeat}to: ")));
        let mut daemon = Daemon::of(directory.path());
        daemon.run(3, 1);
        daemon.run(3, 15);
        daemon.run(3, 1);
        assert_eq!(daemon.told().len(), 2);
        for _ in 0..3 {
            daemon = daemon.restart(directory.path(), false);
            daemon.run(5, 1);
            assert_eq!(daemon.status(), Some(Status::Clear));
            assert_eq!(daemon.told(), []);
            daemon.stage.health.reload();
            daemon.run(5, 1);
            assert_eq!(daemon.told(), []);
        }
    }
}

#[test]
fn many_messages_wait_at_the_end_and_are_told_after_the_start() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let places = AT_ONCE - FOR_CRITICAL;
    let charts = daemon.charts(places + 136);
    daemon.run_charts(3, &charts, 1);
    hang(&daemon, true);
    daemon.run_charts(2, &charts, 15);
    assert_eq!(daemon.started().len(), places);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3 AND flags & 4";
    assert_eq!(daemon.count(sent), places as i64);
    let mut daemon = daemon.restart(directory.path(), false);
    let charts = daemon.charts(places + 136);
    daemon.run_charts(4, &charts, 1);
    // of the raised ones only these were told, so only they are over
    let started = daemon.started();
    assert_eq!(started.len(), places);
    assert!(started.iter().all(|[_, status, _]| status == "CLEAR"));
}

/// It may have done its work before it hung.
#[test]
fn a_clear_whose_script_took_too_long_is_told() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    daemon.told();
    hang(&daemon, true);
    daemon.run(40, 1);
    assert_eq!(statuses(&daemon), ["CLEAR"]);
    let mut daemon = daemon.restart(directory.path(), true);
    daemon.run(4, 1);
    assert_eq!(daemon.told(), []);
}

/// The history that the user wants is shorter than the alert.
#[test]
fn the_end_of_a_long_alert_is_told() {
    let rules = RAISED.replace("to: ", "delay: down 1m\nto: ");
    for is_restarted in [false, true] {
        let directory = directory(&rules);
        let mut daemon = Daemon::of(directory.path());
        daemon.run(3, 1);
        daemon.run(3, 15);
        assert_eq!(statuses(&daemon), ["WARNING"]);
        daemon.stage.clock.pass(10 * 86_400);
        daemon.run(70, 15);
        daemon.stage.health.clean_logs();
        // the message of the end is decided after the delay
        daemon.run(5, 1);
        assert_eq!(daemon.status(), Some(Status::Clear));
        daemon.stage.health.clean_logs();
        let mut daemon = if is_restarted {
            daemon.restart(directory.path(), true)
        } else {
            daemon
        };
        daemon.run(70, 1);
        assert_eq!(statuses(&daemon), ["CLEAR"], "{is_restarted}");
    }
}
