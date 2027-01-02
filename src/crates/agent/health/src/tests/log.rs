// SPDX-License-Identifier: GPL-3.0-or-later
//! The log of events: how long it is kept, and what is read back from it.

use uuid::Uuid;

use crate::{
    Child,
    busy::Db,
    sql::number,
    tests::daemon::{CHILD, Daemon, RAISED, chart, directory, statuses},
};

#[test]
fn old_entries_are_deleted() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    daemon.run(5, 15);
    daemon.run(5, 1);
    let count = "SELECT COUNT(*) FROM health_log_detail";
    assert_eq!(daemon.count(count), 4);
    daemon.stage.health.clean_logs();
    assert_eq!(daemon.count(count), 4);
    daemon.stage.clock.pass(10 * 86_400);
    daemon.stage.health.clean_logs();
    // the last one of an alert that is still there stays
    assert_eq!(daemon.count(count), 1);
}

/// The host has alerts from before, but nobody has told of the retention of its log since the start.
#[test]
fn old_entries_of_a_child_that_is_away_are_deleted() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    daemon.run(5, 15);
    daemon.run(5, 1);
    let away = Uuid::from_u128(77);
    let guid = away.to_string();
    let spec = crate::tests::harness::host_spec(&guid, "child", 60);
    let stage = &daemon.stage;
    stage
        .hosts
        .define_host(&spec, stage.health.clock())
        .unwrap();
    let id = away.into_bytes();
    crate::sql::run(
        Db::patient(&stage.database.lock().unwrap()),
        "UPDATE health_log SET host_id = @host_id",
        &[crate::sql::Value::Id(&id)],
    )
    .unwrap();
    let count = "SELECT COUNT(*) FROM health_log_detail";
    stage.health.clean_logs();
    assert_eq!(daemon.count(count), 4);
    daemon.stage.clock.pass(10 * 86_400);
    daemon.stage.health.clean_logs();
    assert_eq!(daemon.count(count), 1);
}

/// `health log retention` of `stream.conf`: the daemon itself keeps its log for five days.
#[test]
fn the_log_of_a_child_has_its_own_retention() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 1);
    daemon.run(3, 15);
    daemon.run(3, 1);
    let health = daemon.stage.health.clone();
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
    let child = daemon
        .stage
        .hosts
        .define_host(&spec, health.clock())
        .unwrap();
    child.attach(health.clock()).unwrap();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    let chart = daemon.stage.chart(&child, &chart("test.child"));
    for value in [15, 1] {
        for _ in 0..3 {
            daemon.stage.clock.pass(1);
            daemon.stage.collect(&chart, &[("value", value)]);
            daemon.round();
        }
    }
    let of = |daemon: &Daemon, host: &Uuid| {
        let conn = daemon.stage.database.lock().unwrap();
        let sql = "SELECT COUNT(*) FROM health_log_detail d, health_log l \
                   WHERE d.health_log_id = l.health_log_id AND l.host_id = @host_id";
        let id = host.as_bytes();
        number(Db::patient(&conn), sql, &[crate::sql::Value::Id(id)])
            .unwrap()
            .unwrap_or_default()
    };
    let own = daemon.stage.local.machine_guid;
    let theirs = Uuid::parse_str(CHILD).unwrap();
    let before = (of(&daemon, &own), of(&daemon, &theirs));
    // more than the retention of the child, less than that of the daemon
    daemon.stage.clock.pass(2 * 86_400);
    health.clean_logs();
    assert_eq!(of(&daemon, &own), before.0);
    assert!(of(&daemon, &theirs) < before.1, "{before:?}");
}

#[test]
fn numbers_of_a_damaged_log_do_no_harm() {
    let columns = [
        "unique_id",
        "alarm_event_id",
        "updates_id",
        "when_key",
        "duration",
        "non_clear_duration",
        "delay_up_to_timestamp",
        "delay",
        "exec_run_timestamp",
        "last_repeat",
        "global_id",
    ];
    let numbers = [
        "9223372036854775807",
        "-9223372036854775808",
        "9223372036854775806",
        "4294967295",
        "4294967294",
        "4294967293",
        "4294967290",
        "1e308",
        "-1",
    ];
    for number in numbers {
        for column in columns.iter().copied().chain(["all"]) {
            let directory = directory(RAISED);
            let mut daemon = Daemon::of(directory.path());
            daemon.run(5, 1);
            daemon.run(5, 15);
            let columns = if column == "all" {
                &columns[..]
            } else {
                &[column]
            };
            for column in columns {
                let sql = format!("UPDATE OR REPLACE health_log_detail SET {column} = {number}");
                crate::sql::run(
                    Db::patient(&daemon.stage.database.lock().unwrap()),
                    &sql,
                    &[],
                )
                .unwrap();
            }
            for value in [15, 1] {
                daemon = daemon.restart(directory.path(), false);
                daemon.run(5, value);
                daemon.run(5, 15);
                daemon.run(5, 1);
                let status = daemon.stage.health.alerts_of_host(&daemon.stage.local);
                assert_eq!(status.len(), 1, "{column} = {number}");
                daemon.stage.health.clean_logs();
            }
        }
    }
}

/// Else an alert that is raised again after years would count as told.
#[test]
fn what_was_told_of_an_alert_that_is_over_is_forgotten() {
    let rules = RAISED.replace("to: ", "options: no-clear-notification\nto: ");
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    daemon.run(3, 1);
    assert_eq!(statuses(&daemon), ["WARNING"]);
    daemon.stage.clock.pass(10 * 86_400);
    daemon.run(70, 1);
    daemon.stage.health.clean_logs();
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE flags & 4";
    assert_eq!(daemon.count(sent), 0);
    daemon.run(3, 15);
    assert_eq!(statuses(&daemon), ["WARNING"]);
}
