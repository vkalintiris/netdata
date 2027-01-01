// SPDX-License-Identifier: GPL-3.0-or-later
//! Opening, recovery and use. The behaviour was compared with the C daemon of revision 6b3acfe8ab: a file that is
//! no database, a damaged page, the markers and what the next start does with them.

mod common;

use common::*;
use nd_sqlite::{
    rusqlite::{self, params},
    *,
};
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    ops::ControlFlow,
    path::Path,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(1);
const RECOVER: &str = ".netdata-meta.db.recover";
const DELETE: &str = ".netdata-meta.db.delete";

fn close(database: Database) {
    assert!(database.close(WAIT));
}

#[test]
fn a_new_directory_gets_what_c_makes_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let meta = open_meta(&config).unwrap();
    let context = open_context(&config).unwrap();
    let ml = open_ml(&config).unwrap();
    close(context);
    close(meta);
    close(ml);

    let mut dump = String::new();
    for (file, name) in [
        (META, "netdata-meta"),
        ("context-meta.db", "context-meta"),
        ("ml.db", "ml"),
    ] {
        let path = dir.path().join(file);
        dump += &format!(
            "== {name} user_version={} auto_vacuum={} journal={}\n",
            one(&path, "PRAGMA user_version"),
            one(&path, "PRAGMA auto_vacuum"),
            one(&path, "PRAGMA journal_mode"),
        );
        for row in rows(
            &path,
            "select type||' '||name||' '||ifnull(sql,'-') from sqlite_schema where name not like 'sqlite_stat%' \
             order by type, name",
        ) {
            dump += &row;
            dump.push('\n');
        }
    }
    assert_eq!(dump, include_str!("fixtures/expected-fresh.schema"));
}

#[test]
fn the_context_database_has_the_metadata_attached() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let meta = open_meta(&config).unwrap();
    let context = open_context(&config).unwrap();
    let conn = context.lock().unwrap();
    let count = conn.query_first("SELECT count(*) FROM meta.chart_label", [], |row| {
        column::int64(row, 0)
    });
    assert_eq!(count.unwrap(), Some(0));
    drop(conn);
    drop(meta);
}

#[test]
fn databases_in_memory() {
    let config = Config::new(Location::Memory, Settings::default());
    let meta = open_meta(&config).unwrap();
    let context = open_context(&config).unwrap();
    let ml = open_ml(&config).unwrap();
    assert!(meta.open_reader().is_err());
    assert!(meta.lock().unwrap().size() > 0);
    assert!(context.lock().unwrap().size() > 0);
    assert!(ml.lock().unwrap().size() > 0);
    assert!(meta.wal_size_acceptable(0));
}

#[test]
fn the_start_removes_orphans_and_obsolete_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(META);
    close(open_meta(&config(dir.path())).unwrap());
    script(
        &path,
        "insert into host(host_id, hostname) values(x'01', 'no charts');
         insert into host(host_id, hostname) values(x'02', 'with a chart');
         insert into chart(chart_id, host_id) values(x'0a', x'02');
         insert into host_label values(x'01', 1, 'k', 'v', 0);
         insert into host_label values(x'02', 1, 'k', 'v', 0);
         insert into alert_hash_cloud values(x'0b');
         create index health_log_d_ind_7 on health_log_detail (alarm_id);",
    );
    close(open_meta(&config(dir.path())).unwrap());
    assert_eq!(one(&path, "select hostname from host"), "with a chart");
    assert_eq!(one(&path, "select count(*) from node_instance"), "1");
    assert_eq!(one(&path, "select count(*) from host_label"), "1");
    assert_eq!(one(&path, "select count(*) from alert_hash_cloud"), "0");
    let index = "select count(*) from sqlite_schema where name = 'health_log_d_ind_7'";
    assert_eq!(one(&path, index), "0");
}

#[test]
fn the_settings_become_pragmas() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.settings = Settings {
        auto_vacuum: "FULL".into(),
        synchronous: "FULL".into(),
        journal_mode: "DELETE".into(),
        temp_store: "FILE".into(),
        journal_size_limit: 4096,
        cache_size: -100,
    };
    let meta = open_meta(&config).unwrap();
    let conn = meta.lock().unwrap();
    for (pragma, value) in [
        ("synchronous", 2),
        ("temp_store", 1),
        ("journal_size_limit", 4096),
        ("cache_size", -100),
        ("busy_timeout", 30),
        ("foreign_keys", 0),
    ] {
        let read = conn.query_first(&format!("PRAGMA {pragma}"), [], |row| column::int64(row, 0));
        assert_eq!(read.unwrap(), Some(value), "{pragma}");
    }
    drop(conn);
    close(meta);
    let path = dir.path().join(META);
    assert_eq!(one(&path, "PRAGMA journal_mode"), "delete");
    assert_eq!(one(&path, "PRAGMA auto_vacuum"), "1");
}

#[test]
fn a_bad_setting_fails_the_open_and_names_the_pragma() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.settings.synchronous = "NORMAL; nonsense".into();
    let failure = open_meta(&config).err().unwrap();
    assert_eq!(
        (failure.stage, failure.statement.as_str()),
        ("meta_config", "PRAGMA synchronous")
    );
    assert_eq!(failure.recovery, Recovery::None);
}

#[test]
fn a_missing_directory_is_reported_with_the_os_error() {
    let dir = tempfile::tempdir().unwrap();
    let failure = open_meta(&config(&dir.path().join("nothing")))
        .err()
        .unwrap();
    // SQLITE_CANTOPEN, and what the system says of such a path: ENOENT on Unix
    let missing = fs::File::create(dir.path().join("nothing").join(META)).unwrap_err();
    assert_eq!(
        (failure.stage, failure.code, Some(failure.os_errno)),
        ("meta_open", 14, missing.raw_os_error())
    );
}

#[test]
fn a_file_that_is_no_database_is_replaced_by_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(META);
    let garbage = [0x5a_u8; 8192];
    fs::write(&path, garbage).unwrap();
    let failure = open_meta(&config(dir.path())).err().unwrap();
    assert_eq!(
        (failure.stage, failure.statement.as_str(), failure.code),
        ("meta_config", "PRAGMA auto_vacuum", 26)
    );
    assert_eq!(failure.recovery, Recovery::Requested);
    assert!(dir.path().join(DELETE).exists());

    close(open_meta(&config(dir.path())).unwrap());
    assert!(!dir.path().join(DELETE).exists());
    assert_eq!(
        fs::read(dir.path().join("netdata-meta.bad")).unwrap(),
        garbage
    );
    assert_eq!(one(&path, "PRAGMA user_version"), "20");
}

/// Makes a metadata database with many charts and overwrites one leaf page of their table.
fn damaged(dir: &Path) -> std::path::PathBuf {
    let path = dir.join(META);
    close(open_meta(&config(dir)).unwrap());
    script(
        &path,
        "insert into host(host_id, hostname) values(x'01', 'h');
         with recursive n(i) as (select 1 union all select i+1 from n where i < 3000)
         insert into chart(chart_id, host_id, type, title)
         select randomblob(16), x'01', 't', hex(randomblob(40)) from n;
         PRAGMA wal_checkpoint(TRUNCATE);",
    );
    let page: u64 = one(
        &path,
        "select pageno from dbstat where name = 'chart' and pagetype = 'leaf' limit 1 offset 20",
    )
    .parse()
    .unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start((page - 1) * 4096)).unwrap();
    file.write_all(&[0x5a; 4096]).unwrap();
    path
}

#[test]
fn a_damaged_page_is_marked_by_the_statement_that_meets_it_and_recovered_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = damaged(dir.path());
    let meta = open_meta(&config(dir.path()));
    // the start itself may or may not read the damaged page
    if let Ok(meta) = meta {
        let conn = meta.lock().unwrap();
        let read = conn.query("SELECT title FROM chart", [], |_| ControlFlow::Continue(()));
        assert!(read.is_err());
        drop(conn);
        close(meta);
    }
    assert!(dir.path().join(RECOVER).exists());

    let meta = open_meta(&config(dir.path())).unwrap();
    close(meta);
    assert!(!dir.path().join(RECOVER).exists());
    assert_eq!(one(&path, "PRAGMA integrity_check"), "ok");
    assert_eq!(one(&path, "PRAGMA user_version"), "20");
    let charts: u32 = one(&path, "select count(*) from chart").parse().unwrap();
    assert!((2000..=3000).contains(&charts), "{charts}");
}

#[test]
fn the_command_line_recovers_compacts_and_analyzes() {
    let dir = tempfile::tempdir().unwrap();
    let path = damaged(dir.path());
    recover_meta(dir.path());
    assert_eq!(one(&path, "PRAGMA integrity_check"), "ok");
    assert!(!dir.path().join("netdata-meta-recover.db").exists());

    script(&path, "delete from chart where rowid > 10");
    let before = fs::metadata(&path).unwrap().len();
    compact_meta(&config(dir.path())).unwrap();
    assert!(fs::metadata(&path).unwrap().len() < before);
    analyze_meta(&config(dir.path())).unwrap();
    assert_eq!(one(&path, "select count(*) > 0 from sqlite_stat1"), "1");
}

#[test]
fn a_damaged_ml_database_is_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ml.db");
    let marker = dir.path().join(".ml.db.delete");
    fs::write(&path, [0x5a_u8; 8192]).unwrap();
    assert!(matches!(
        open_ml(&config(dir.path())),
        Err(MlInitError::Failed(_))
    ));
    assert!(marker.exists());

    let ml = open_ml(&config(dir.path())).unwrap();
    assert!(!marker.exists());
    let quarantined = fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("ml.db.bad.")
        })
        .count();
    assert_eq!(quarantined, 1);
    close(ml);
    assert_eq!(one(&path, "PRAGMA user_version"), "2");
}

#[test]
fn a_marker_that_cannot_be_removed_keeps_ml_closed() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".ml.db.delete")).unwrap();
    assert!(matches!(
        open_ml(&config(dir.path())),
        Err(MlInitError::MarkerStuck(_))
    ));
}

#[test]
fn an_old_ml_database_is_switched_to_incremental_vacuum() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ml.db");
    script(
        &path,
        "create table models(dim_id BLOB, after INT, before INT, PRIMARY KEY(dim_id, after));
         insert into models values(x'01', 1, 2);
         PRAGMA user_version=1;",
    );
    assert_eq!(one(&path, "PRAGMA auto_vacuum"), "0");
    close(open_ml(&config(dir.path())).unwrap());
    assert_eq!(one(&path, "PRAGMA auto_vacuum"), "2");
    assert_eq!(one(&path, "PRAGMA user_version"), "2");
    assert_eq!(one(&path, "select count(*) from models"), "1");
}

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
    assert!(meta.close(WAIT));
    assert!(meta.open_reader().is_err());
}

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

#[test]
fn the_library_limits_its_heap() {
    init_library().unwrap();
}

/// C pastes the bytes of the cache directory into its `ATTACH`. The disks of macOS have no such names.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_directory_that_is_not_utf8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join(OsStr::from_bytes(b"cache-\xff"));
    fs::create_dir(&dir).unwrap();
    let config = config(&dir);
    let meta = open_meta(&config).unwrap();
    let context = open_context(&config).unwrap();
    let attached: i64 = context
        .lock()
        .unwrap()
        .query_first("SELECT count(*) FROM meta.sqlite_schema", [], |row| {
            row.get(0).unwrap()
        })
        .unwrap()
        .unwrap();
    assert!(attached > 0);
    close(context);
    close(meta);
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
            assert!(receive.recv_timeout(WAIT).unwrap().is_some());
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();
    drop(writer);

    assert!(meta.close(WAIT));
    assert_eq!(meta.cache_stat(CacheStat::Hit), None);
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
        while !database.is_wanted() {
            std::thread::yield_now();
        }
        drop(held);
        let _guard = database.lock_last().unwrap();
        order.lock().unwrap().push("last");
    });
    assert_eq!(order.into_inner().unwrap(), ["urgent", "last"]);
}
