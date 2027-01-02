// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon finds or makes when it opens its databases.

use std::fs;

use nd_sqlite::{
    Config, Location, Recovery, Settings, column, init_library, open_context, open_meta, open_ml,
    rusqlite::Connection,
};

use crate::support::{META, close, config, one, rows, script};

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
    assert_eq!(dump, include_str!("../fixtures/expected-fresh.schema"));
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
fn databases_in_memory_work_but_have_no_readers() {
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
fn the_library_limits_its_heap() {
    init_library().unwrap();
    let conn = Connection::open_in_memory().unwrap();
    let limit = |pragma: &str| -> i64 {
        let sql = format!("PRAGMA {pragma}");
        conn.query_row(&sql, [], |row| row.get(0)).unwrap()
    };
    assert_eq!(
        (limit("hard_heap_limit"), limit("soft_heap_limit")),
        (256 << 20, 32 << 20)
    );
}

/// C pastes the bytes of the cache directory into its `ATTACH`. The disks of macOS have no such names.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn the_directory_need_not_be_utf8() {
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
