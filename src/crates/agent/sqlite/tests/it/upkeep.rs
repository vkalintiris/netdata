// SPDX-License-Identifier: GPL-3.0-or-later
//! The log and the free pages.

use std::{
    fs,
    time::{Duration, Instant},
};

use nd_sqlite::{Database, Vacuum, open_meta, open_ml};

use crate::support::{close, config};

#[test]
fn the_wal_is_acceptable_up_to_ten_times_the_journal_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let meta = open_meta(&config(dir.path())).unwrap();
    let size = fs::metadata(dir.path().join("netdata-meta.db-wal"))
        .unwrap()
        .len() as i64;
    assert!(meta.wal_size_acceptable(size / 10 + 1));
    assert!(!meta.wal_size_acceptable(size / 10 - 1));
}

/// The counts follow `vacuum_database()` of sqlite_metadata.c: above 5% free, a tenth of the free pages, once a
/// minute.
#[test]
fn free_pages_are_returned_a_tenth_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let ml = open_ml(&config(dir.path())).unwrap();
    let conn = ml.lock().unwrap();
    let free = || conn.free_page_count().unwrap();
    conn.execute_batch(
        "CREATE TABLE t(x);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
         INSERT INTO t SELECT zeroblob(4000) FROM n",
    )
    .unwrap();

    let start = Instant::now();
    let mut vacuum = Vacuum::default();
    conn.execute_batch("DELETE FROM t WHERE rowid <= 20")
        .unwrap();
    let below = free();
    assert!(below > 0 && below <= conn.page_count().unwrap() * 5 / 100);
    vacuum.run(&conn, "ML", start);
    assert_eq!(free(), below);

    conn.execute_batch("DELETE FROM t WHERE rowid <= 500")
        .unwrap();
    let before = free();
    // the check above counted as a run
    vacuum.run(&conn, "ML", start + Duration::from_secs(59));
    assert_eq!(free(), before);
    vacuum.run(&conn, "ML", start + Duration::from_secs(60));
    assert_eq!(free(), before - before / 10);
}

/// How many pages the log has, and how many of them are in the database.
fn log_pages(database: &Database) -> (i64, i64) {
    let db = database.lock().unwrap();
    db.query_first("PRAGMA wal_checkpoint(NOOP)", [], |row| {
        (row.get(1).unwrap(), row.get(2).unwrap())
    })
    .unwrap()
    .unwrap()
}

#[test]
fn commits_leave_the_log_to_the_connection_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let database = open_meta(&config(dir.path())).unwrap();
    database.checkpoint().unwrap();
    database.checkpoint_apart().unwrap();
    // far more than SQLite waits for by itself
    let fill = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
                INSERT INTO agent_event_log (version) SELECT hex(randomblob(2000)) FROM n";
    for _ in 0..2 {
        database.lock().unwrap().execute_batch(fill).unwrap();
    }
    let (pages, copied) = log_pages(&database);
    assert!(pages > 2000 && copied < pages, "{copied} of {pages}");

    // it needs nothing from who holds the database
    let held = database.lock().unwrap();
    database.checkpoint().unwrap();
    drop(held);
    let (pages, copied) = log_pages(&database);
    assert_eq!(copied, pages);
    close(database);
    assert!(!dir.path().join("netdata-meta.db-wal").exists());
}
