// SPDX-License-Identifier: GPL-3.0-or-later
//! A database that is locked, refuses or rolls back.

use crate::tests::cloud::{NODE, Server};
use std::sync::{Arc, Mutex};

use nd_base::lock;
use nd_sqlite::{Database, Location, rusqlite};
use netdata_health_engine::engine::Status;

use crate::{
    Health,
    busy::{Access, Busy, Db},
    log::MOST_REFUSED,
    tests::{
        daemon::{Daemon, RAISED, directory},
        harness::{Setup, TestClock},
    },
};

fn refuse(database: &Database, is_refused: bool) {
    let conn = database.lock().unwrap();
    let sql = format!("PRAGMA query_only = {}", i32::from(is_refused));
    conn.execute_batch(&sql).unwrap();
}

#[test]
fn what_the_database_refuses_is_saved_later() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    refuse(&daemon.stage.database, true);
    daemon.run(5, 1);
    daemon.run(5, 15);
    // people do not wait for the disk
    assert_eq!(daemon.told().len(), 1);
    assert_eq!(daemon.count("SELECT COUNT(*) FROM health_log_detail"), 0);
    refuse(&daemon.stage.database, false);
    daemon.run(2, 15);
    assert_eq!(daemon.count("SELECT COUNT(*) FROM health_log_detail"), 3);
    // definitions are not tried each second
    daemon.run(60, 15);
    assert_eq!(daemon.count("SELECT COUNT(*) FROM alert_hash"), 1);
    // the entry of the message knows that it was sent
    assert_eq!(
        daemon.count("SELECT COUNT(*) FROM health_log_detail WHERE exec_run_timestamp <> 0"),
        1
    );
}

#[test]
fn a_database_that_refuses_for_long_does_not_take_all_memory() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    refuse(&daemon.stage.database, true);
    for _ in 0..MOST_REFUSED / 2 + 10 {
        daemon.run(1, 1);
        daemon.run(1, 15);
    }
    refuse(&daemon.stage.database, false);
    daemon.run(2, 15);
    let saved = daemon.count("SELECT COUNT(*) FROM health_log_detail");
    assert!((1..=MOST_REFUSED as i64 + 2).contains(&saved), "{saved}");
}

/// The database does not say whether people were told that the alert was raised.
#[test]
fn a_clear_waits_until_the_database_can_be_read() {
    let gone = |daemon: &Daemon, is_gone: bool| {
        let (from, to) = if is_gone { ("", "_x") } else { ("_x", "") };
        let sql = format!("ALTER TABLE health_log_detail{from} RENAME TO health_log_detail{to}");
        daemon
            .stage
            .database
            .lock()
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
    };
    for (before, after, expected) in [
        (15, 1, &["CLEAR"][..]),
        // nobody was told of anything
        (1, 1, &[]),
        // raised again: the CLEAR is not needed any more
        (15, 15, &["WARNING"]),
    ] {
        let directory = directory(RAISED);
        let mut daemon = Daemon::of(directory.path());
        daemon.run(3, 1);
        daemon.run(3, before);
        daemon.told();
        let mut daemon = daemon.restart(directory.path(), false);
        // the log is loaded
        daemon.round();
        gone(&daemon, true);
        daemon.run(3, 1);
        assert_eq!(daemon.started(), [] as [[String; 3]; 0]);
        daemon.run(3, after);
        gone(&daemon, false);
        daemon.run(5, after);
        let statuses: Vec<_> = daemon
            .told()
            .into_iter()
            .map(|(status, _)| status)
            .collect();
        assert_eq!(statuses, expected, "{before}, then {after}");
    }
}

#[test]
fn others_write_while_a_log_is_read() {
    let directory = directory(RAISED);
    let database =
        crate::tests::harness::database(nd_sqlite::Location::Directory(directory.path().into()));
    let mut daemon = Daemon::new(Setup {
        database: database.clone(),
        ..Setup::new(directory.path())
    });
    daemon.run(3, 1);
    let clock = daemon.stage.clock.clone();
    drop(daemon);
    let mut daemon = Daemon::new(Setup {
        clock,
        database: database.clone(),
        ..Setup::new(directory.path())
    });
    let is_free = Arc::new(Mutex::new(None));
    let answer = is_free.clone();
    let look = move |_: &Health| {
        let (tell, told) = std::sync::mpsc::channel();
        let database = database.clone();
        std::thread::spawn(move || tell.send(database.lock().is_ok()));
        let is_free = told.recv_timeout(nd_test::LIMIT).unwrap_or(false);
        *lock(&answer) = Some(is_free);
    };
    assert!(
        daemon
            .stage
            .health
            .probe
            .loading
            .set(Box::new(look))
            .is_ok()
    );
    daemon.run(1, 1);
    assert_eq!(*lock(&is_free), Some(true));
}

#[test]
fn a_locked_database_does_not_hold_up_the_alerts() {
    let directory = directory(RAISED);
    let location = Location::Directory(directory.path().into());
    let config = nd_sqlite::Config::new(location, nd_sqlite::Settings::default());
    let mut daemon = Daemon::new(Setup {
        database: Arc::new(nd_sqlite::open_meta(&config).unwrap()),
        ..Setup::new(directory.path())
    });
    let refused = || config.counters.snapshot().failed_busy;
    let charts = daemon.charts(20);
    daemon.run_charts(3, &charts, 1);
    let events = "SELECT COUNT(*) FROM health_log_detail";
    let before = daemon.count(events);
    let other = rusqlite::Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let refused_before = refused();
    daemon.run_charts(3, &charts, 15);
    // One statement is tried, and is refused after about 4 seconds. Each of the alerts has several.
    assert_eq!(refused() - refused_before, 1);
    assert_eq!(daemon.started().len(), charts.len());
    assert_eq!(daemon.count(events), before);
    other.execute_batch("ROLLBACK").unwrap();
    // the end does not wait for the next attempt
    daemon.stage.health.stop();
    daemon.stage.health.run();
    assert_eq!(daemon.count(events), before + charts.len() as i64);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3 AND flags & 4";
    assert_eq!(daemon.count(sent), charts.len() as i64);
}

#[test]
fn a_database_that_refuses_gets_rest() {
    let clock = TestClock::at(1_700_000_000);
    let busy = Busy::new(clock.clone());
    let locked = || {
        let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
        Err::<(), _>(rusqlite::Error::SqliteFailure(code, None))
    };
    let database = crate::tests::harness::database(Location::Memory);
    let conn = database.lock().unwrap();
    let db = Db::new(&conn, &busy);
    let tries = std::cell::Cell::new(0);
    let try_for = |seconds: u32, access: Access, is_locked: bool| {
        tries.set(0);
        for _ in 0..seconds {
            clock.pass(1);
            let _ = db.with(access, |_| {
                tries.set(tries.get() + 1);
                if is_locked { locked() } else { Ok(()) }
            });
        }
        tries.get()
    };
    // after 5, 10, 20, 40 and then 60 seconds
    assert_eq!(try_for(600, Access::Write, true), 13);
    assert!(!busy.is_for_now());
    // who writes does not hold up who reads
    assert_eq!(try_for(10, Access::Read, false), 10);
    clock.pass(60);
    assert_eq!(try_for(10, Access::Write, false), 10);
    assert_eq!(try_for(4, Access::Write, true), 1);
    assert!(busy.is_for_now());
    busy.end();
    assert_eq!(try_for(600, Access::Write, true), 1);
    // what is wrong with one statement does not count for the others
    let busy = Busy::new(clock.clone());
    let db = Db::new(&conn, &busy);
    assert!(crate::sql::run(db, "DELETE FROM nothing", &[]).is_err());
    assert!(!db.rests(Access::Write));
}

/// While the database is locked at the start, a host waits for its log. It would have new alerts otherwise.
#[test]
fn a_host_does_not_begin_without_its_log() {
    let directory = directory(RAISED);
    let file = || crate::tests::harness::database(Location::Directory(directory.path().into()));
    let mut daemon = Daemon::new(Setup {
        database: file(),
        ..Setup::new(directory.path())
    });
    daemon.run(4, 15);
    let clock = daemon.stage.clock.clone();
    drop(daemon);
    clock.pass(3);
    let mut daemon = Daemon::new(Setup {
        database: file(),
        clock,
        ..Setup::new(directory.path())
    });
    // so that the log is the first thing that is refused
    daemon.stage.health.save_waiting();
    let other = rusqlite::Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    daemon.run(3, 15);
    assert_eq!(daemon.status(), None);
    other.execute_batch("ROLLBACK").unwrap();
    daemon.run(10, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.count("SELECT COUNT(*) FROM health_log"), 1);
    let removed = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    assert_eq!(daemon.count(removed), 1);
}

fn run_sql(database: &Database, sql: &str) {
    database.lock().unwrap().execute_batch(sql).unwrap();
}

#[test]
fn events_that_wait_together_get_one_row_each_with_what_changed_since() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let health = daemon.stage.health.clone();
    // the second reload changes events of the first that are not in the database yet
    health.reload();
    health.reload();
    health.save_waiting();
    let entries = health.of_host(&daemon.stage.local).log.entries();
    let twice = "SELECT COUNT(*) - COUNT(DISTINCT unique_id) FROM health_log_detail";
    assert_eq!(daemon.count(twice), 0);
    assert!(entries.len() >= 5);
    for entry in entries {
        let found = format!(
            "SELECT COUNT(*) FROM health_log_detail WHERE unique_id = {} AND updated_by_id = {}",
            entry.event.number,
            entry.now().updated_by
        );
        assert_eq!(daemon.count(&found), 1, "{}", entry.event.number);
    }
}

#[test]
fn an_event_that_the_database_refuses_does_not_keep_others_of_its_batch_out() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let health = daemon.stage.health.clone();
    run_sql(
        &daemon.stage.database,
        "CREATE TEMP TRIGGER no_end BEFORE INSERT ON health_log_detail WHEN new.new_status = -2 \
         BEGIN SELECT RAISE(ABORT, 'no'); END",
    );
    let ends = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    let all = "SELECT COUNT(*) FROM health_log_detail";
    let before = daemon.count(all);
    health.reload();
    health.save_waiting();
    assert_eq!(daemon.count(ends), 0);
    assert!(daemon.count(all) > before);
    run_sql(&daemon.stage.database, "DROP TRIGGER no_end");
    daemon.run(2, 15);
    assert_eq!(daemon.count(ends), 1);
}

/// The trigger rolls the whole transaction back, as SQLite does by itself on a full disk.
#[test]
fn a_transaction_that_the_database_rolls_back_stores_no_event_twice() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::new(Setup {
        cloud: Arc::new(Server::default()),
        ..Setup::new(directory.path())
    });
    daemon.stage.local.node_id.store(Some(Arc::new(NODE)));
    daemon.run(3, 15);
    let health = daemon.stage.health.clone();
    run_sql(
        &daemon.stage.database,
        "CREATE TEMP TRIGGER full BEFORE INSERT ON alert_queue WHEN new.status = -2 \
         BEGIN SELECT RAISE(ROLLBACK, 'full'); END",
    );
    health.reload();
    health.save_waiting();
    run_sql(&daemon.stage.database, "DROP TRIGGER full");
    daemon.run(2, 15);
    let twice = "SELECT COUNT(*) - COUNT(DISTINCT unique_id) FROM health_log_detail";
    assert_eq!(daemon.count(twice), 0);
    let ends = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    assert_eq!(daemon.count(ends), 1);
}
