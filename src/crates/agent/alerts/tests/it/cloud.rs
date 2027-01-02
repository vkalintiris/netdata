// SPDX-License-Identifier: GPL-3.0-or-later
// From tests/health-engine/test_alert_rules_cloud.py of the branch at 5e09cda807: what the crate writes into the tables
// of the daemon, and what it queues. The queues and messages of the daemon are not part of it.
//! The alerts for Cloud, in `netdata-meta.db`.

use crate::sim::{LOCAL, Sim, usage};
use nd_sqlite::rusqlite::types::Value;
use std::ops::ControlFlow;

fn rows(sim: &Sim, sql: &str) -> Vec<Vec<Value>> {
    let database = sim.meta.as_deref().expect("a database").lock().unwrap();
    let mut found = Vec::new();
    database
        .query(sql, [], |row| {
            let columns = (0..).map_while(|at| row.get::<_, Value>(at).ok());
            found.push(columns.collect());
            ControlFlow::Continue(())
        })
        .unwrap();
    found
}

fn numbers(sim: &Sim, sql: &str) -> Vec<i64> {
    let rows = rows(sim, sql);
    let numbers = rows.iter().map(|row| match row[0] {
        Value::Integer(number) => number,
        ref other => panic!("{other:?}"),
    });
    numbers.collect()
}

/// (old status, status) of the entries, in their order.
fn entries(sim: &Sim) -> Vec<(i64, i64)> {
    let sql = "SELECT old_status, new_status FROM health_log_detail ORDER BY unique_id, rowid";
    let rows = rows(sim, sql);
    // the schema keeps statuses as reals
    let number = |value: &Value| match *value {
        Value::Integer(number) => number,
        Value::Real(number) => number as i64,
        ref other => panic!("{other:?}"),
    };
    rows.iter()
        .map(|row| (number(&row[0]), number(&row[1])))
        .collect()
}

fn claimed(text: &str) -> Sim {
    let mut sim = Sim::with_cloud(text, true);
    sim.state.borrow_mut().nodes[0].is_in_cloud = true;
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim
}

fn statuses(sim: &Sim) -> Vec<i32> {
    let state = sim.state.borrow();
    state.queued.iter().map(|change| change.status).collect()
}

#[test]
fn cloud_gets_each_status_of_an_alert_and_its_definition() {
    let mut sim = claimed(&usage());
    for value in [10.0, 85.0, 95.0, 10.0] {
        sim.run(30, &[(LOCAL, "disk.root", value)]);
    }
    // CLEAR, WARNING, CRITICAL, CLEAR
    assert_eq!(statuses(&sim), [1, 3, 4, 1]);
    assert_eq!(numbers(&sim, "SELECT kind FROM health_log"), [1]);
    assert_eq!(numbers(&sim, "SELECT kind FROM alert_hash"), [1]);
    // only the last entry of an alert stays; from CRITICAL to CLEAR
    assert_eq!(entries(&sim), [(4, 1)]);
    let config = rows(
        &sim,
        "SELECT template, on_key, warn, crit, units FROM alert_hash",
    );
    let text = |value: &str| Value::Text(value.into());
    assert_eq!(
        config[0],
        [
            text("disk_usage"),
            text("context.disk"),
            text("above: 80, clear: 70"),
            text("above: 90, clear: 80"),
            text("%")
        ]
    );
}

#[test]
fn an_end_without_the_alert() {
    let mut sim = claimed(&usage());
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    sim.file("a.yaml", Some("groups: []"));
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    // the end first, and the row stays until it left the queue
    assert_eq!(statuses(&sim).last(), Some(&-2));
    assert_eq!(statuses(&sim)[statuses(&sim).len() - 2], 1);
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(numbers(&sim, "SELECT count(*) FROM health_log"), [0]);
}

#[test]
fn an_agent_that_cloud_does_not_know_writes_nothing() {
    let mut sim = Sim::with_cloud(&usage(), true);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(numbers(&sim, "SELECT count(*) FROM health_log"), [0]);
    // and when it is claimed, Cloud hears of what is raised
    sim.state.borrow_mut().nodes[0].is_in_cloud = true;
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim), [4]);
}

#[test]
fn a_restart_queues_nothing_again() {
    let mut sim = claimed(&usage());
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    let queued = statuses(&sim);
    // the daemon writes the version of what it sent
    let database = sim.meta.as_deref().unwrap().lock().unwrap();
    database
        .execute(
            "INSERT INTO alert_version (health_log_id, unique_id, status, version, date_submitted) \
             SELECT h.health_log_id, d.unique_id, d.new_status, 1, 1 FROM health_log h \
             JOIN health_log_detail d ON d.transition_id = h.last_transition_id",
            [],
        )
        .unwrap();
    drop(database);
    sim.restart(false);
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim), queued);
    sim.run(30, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(statuses(&sim), [4, 1]);
    assert_eq!(numbers(&sim, "SELECT count(*) FROM health_log"), [1]);
}
