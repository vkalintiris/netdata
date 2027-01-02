// SPDX-License-Identifier: GPL-3.0-or-later
//! A disk that does not work: `alerts.db` is locked or cannot be read.

use nd_alerts::OtherAlerts;
use nd_sqlite::rusqlite::Connection;

use crate::sim::{LOCAL, Sim, usage};

fn other_program(sim: &Sim) -> Connection {
    Connection::open(sim.root.path().join("cache/alerts.db")).unwrap()
}

fn count(connection: &Connection, table: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM {table}");
    connection.query_row(&sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn a_database_that_cannot_be_written_is_still_read() {
    let second = usage().replace("disk_usage", "second");
    let both = format!("{}{}", usage(), &second[second.find("  - name").unwrap()..]).replacen(
        "name: disks",
        "name: first",
        1,
    );
    let mut sim = Sim::new(&both);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.statuses(), ["CRITICAL", "CRITICAL"]);
    sim.alerts.stop();

    let other = other_program(&sim);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // one rule is gone meanwhile
    sim.file("a.yaml", Some(&usage()));
    sim.restart(true);
    sim.run(3, &[(LOCAL, "disk.root", 95.0)]);
    // nothing again, and the end of the rule that is gone
    assert_eq!(sim.statuses(), ["CRITICAL", "CRITICAL", "CLEAR"]);
    other.execute_batch("COMMIT").unwrap();

    sim.run(15, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(count(&other, "alert"), 1);
    sim.restart(false);
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.statuses().len(), 3);
}

/// Nobody else can even read it.
fn lock_all(sim: &Sim) -> Connection {
    let other = other_program(sim);
    other
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT")
        .unwrap();
    other
}

#[test]
fn a_database_that_cannot_be_read_is_waited_for() {
    let mut sim = Sim::with_a_full_disk(&usage());
    sim.alerts.stop();
    let other = lock_all(&sim);
    sim.restart(true);
    sim.run(3, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    drop(other);

    sim.run(15, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    sim.run(15, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(sim.statuses(), ["CRITICAL", "CLEAR"]);
}

#[test]
fn a_database_that_stays_unreadable_keeps_what_it_has() {
    let mut sim = Sim::with_a_full_disk(&usage());
    sim.alerts.stop();
    let other = lock_all(&sim);
    sim.restart(true);
    sim.run(2, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    // past the limit
    sim.state.borrow_mut().uptime += 60;
    sim.run(2, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.statuses(), ["CRITICAL", "CRITICAL"]);
    drop(other);

    sim.run(15, &[(LOCAL, "disk.root", 95.0)]);
    let other = other_program(&sim);
    assert_eq!(count(&other, "alert_unread"), 1);
    assert_eq!(count(&other, "mail_unread"), 1);
    assert_eq!(count(&other, "alert"), 1);
    // the history of both times is there
    assert_eq!(
        sim.log().iter().filter(|one| one.to == "Critical").count(),
        2
    );
}
