// SPDX-License-Identifier: GPL-3.0-or-later
//! Statements, transactions, readers and the turns of who writes.

use std::{
    ops::ControlFlow,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use nd_sqlite::{
    CacheStat, Config, Location, Settings, Unavailable, column, open_meta, rusqlite::params,
};
use nd_test::LIMIT;

use crate::support::{META, config, one};

#[test]
fn statements_are_counted_as_c_counts_them() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let meta = open_meta(&config).unwrap();
    let conn = meta.lock().unwrap();
    let before = config.counters.snapshot();
    let sql = "INSERT INTO agent_event_log (version, event_type) VALUES (?1, ?2)";
    assert_eq!(conn.execute(sql, params!["v", 1]).unwrap(), 1);
    assert_eq!(conn.execute(sql, params!["v", 2]).unwrap(), 1);
    conn.query("SELECT id FROM agent_event_log", [], |_| {
        ControlFlow::Continue(())
    })
    .unwrap();
    assert!(
        conn.execute("INSERT INTO host(host_id) VALUES (1)", [])
            .is_err()
    );
    let after = config.counters.snapshot();
    assert_eq!(after.queries - before.queries, 4);
    assert_eq!(after.ok - before.ok, 3);
    assert_eq!(after.failed - before.failed, 1);
    assert_eq!(after.rows - before.rows, 2);
    assert!(conn.cache_stat(CacheStat::Hit).unwrap() > 0);
}

#[test]
fn a_busy_database_is_retried_then_reported() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let meta = open_meta(&config).unwrap();
    let path = dir.path().join(META);
    let other = rusqlite::Connection::open(&path).unwrap();
    let conn = meta.lock().unwrap();
    let insert = "INSERT INTO agent_event_log (event_type) VALUES (1)";

    // released while the statement is being retried
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        other.execute_batch("COMMIT").unwrap();
        other
    });
    assert_eq!(conn.execute(insert, []).unwrap(), 1);
    let other = release.join().unwrap();

    // never released: 100 tries, each with the busy timeout of 30 ms and 10 ms of sleep
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let before = config.counters.snapshot();
    let error = conn.execute(insert, []).unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    let after = config.counters.snapshot();
    assert_eq!(after.failed_busy - before.failed_busy, 1);
    assert_eq!(after.queries - before.queries, 1);
}

#[test]
fn a_transaction_is_all_or_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let meta = Arc::new(open_meta(&config(dir.path())).unwrap());
    let insert = "INSERT INTO agent_event_log (event_type) VALUES (1)";
    let path = dir.path().join(META);
    let count = || one(&path, "select count(*) from agent_event_log");

    let failed: Result<(), rusqlite::Error> = meta.lock().unwrap().transaction(|conn| {
        conn.execute(insert, [])?;
        Err(rusqlite::Error::QueryReturnedNoRows)
    });
    assert!(failed.is_err());
    assert_eq!(count(), "0");

    let shared = Arc::clone(&meta);
    let panicked = thread::spawn(move || {
        let conn = shared.lock().unwrap();
        let _: Result<(), rusqlite::Error> = conn.transaction(|conn| {
            conn.execute(insert, [])?;
            panic!("in a transaction");
        });
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(count(), "0");

    let done: Result<(), rusqlite::Error> = meta.lock().unwrap().transaction(|conn| {
        conn.execute(insert, [])?;
        Ok(())
    });
    done.unwrap();
    assert_eq!(count(), "1");
}

#[test]
fn readers_see_what_is_committed_and_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let meta = open_meta(&config(dir.path())).unwrap();
    let writer = meta.lock().unwrap();
    let reader = meta.open_reader().unwrap();
    writer
        .execute("INSERT INTO agent_event_log (event_type) VALUES (1)", [])
        .unwrap();
    let count = reader.query_first("SELECT count(*) FROM agent_event_log", [], |row| {
        column::int(row, 0)
    });
    assert_eq!(count.unwrap(), Some(1));
    assert!(reader.execute("DELETE FROM agent_event_log", []).is_err());
}

#[test]
fn closing_waits_and_then_leaves_a_held_database_open() {
    let dir = tempfile::tempdir().unwrap();
    let meta = Arc::new(open_meta(&config(dir.path())).unwrap());
    let shared = Arc::clone(&meta);
    let (held, wait_held) = mpsc::channel();
    let (release, wait_release) = mpsc::channel::<()>();
    let holder = thread::spawn(move || {
        let _conn = shared.lock().unwrap();
        held.send(()).unwrap();
        wait_release.recv().unwrap();
    });
    wait_held.recv().unwrap();
    assert!(!meta.close(Duration::from_millis(50)));
    assert_eq!(meta.lock().err(), Some(Unavailable::Closed));
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(meta.close(LIMIT));
    assert!(meta.open_reader().is_err());
}

#[test]
fn statistics_do_not_wait_for_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let meta = Arc::new(open_meta(&config(dir.path())).unwrap());

    let writer = meta.lock().unwrap();
    writer
        .transaction(|conn| {
            conn.execute_batch("CREATE TABLE t(x)")?;
            let (send, receive) = mpsc::channel();
            let other = Arc::clone(&meta);
            thread::spawn(move || send.send(other.cache_stat(CacheStat::Hit)));
            assert!(receive.recv_timeout(LIMIT).unwrap().is_some());
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    drop(writer);

    assert!(meta.close(LIMIT));
    assert_eq!(meta.cache_stat(CacheStat::Hit), None);
}

#[test]
fn who_waits_goes_before_who_can_wait() {
    let database = open_meta(&Config::new(Location::Memory, Settings::default())).unwrap();
    let order = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        let held = database.lock_last().unwrap();
        assert!(!database.is_wanted());
        scope.spawn(|| {
            let _guard = database.lock().unwrap();
            order.lock().unwrap().push("urgent");
        });
        nd_test::wait_until("the other one to want it", || database.is_wanted());
        drop(held);
        let _guard = database.lock_last().unwrap();
        order.lock().unwrap().push("last");
    });
    assert_eq!(order.into_inner().unwrap(), ["urgent", "last"]);
}
