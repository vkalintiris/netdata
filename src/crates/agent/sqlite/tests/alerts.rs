// SPDX-License-Identifier: GPL-3.0-or-later
//! The opener of `alerts.db`.

use nd_sqlite::{Config, Location, Settings, open_alerts, rusqlite::types::Value};
use std::{fs, path::Path};
use tempfile::TempDir;

const TABLES: [&str; 1] = ["CREATE TABLE IF NOT EXISTS state (name TEXT)"];

fn config(dir: &Path) -> Config {
    Config::new(Location::Directory(dir.into()), Settings::default())
}

#[cfg(unix)]
fn names(conn: &nd_sqlite::Conn) -> Vec<String> {
    let mut found = Vec::new();
    conn.query("SELECT name FROM state", [], |row| {
        found.push(row.get(0).unwrap());
        std::ops::ControlFlow::Continue(())
    })
    .unwrap();
    found
}

#[test]
fn it_has_the_settings_and_counts() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path());
    let database = open_alerts(&config, &TABLES).unwrap();
    let conn = database.lock().unwrap();
    let pragma = |name: &str| {
        conn.query_first(&format!("PRAGMA {name}"), [], |row| {
            row.get::<_, Value>(0).unwrap()
        })
        .unwrap()
        .unwrap()
    };
    assert_eq!(pragma("synchronous"), Value::Integer(2));
    assert_eq!(pragma("user_version"), Value::Integer(1));
    assert_eq!(pragma("journal_mode"), Value::Text("wal".into()));
    assert!(config.counters.snapshot().queries > 0);
}

#[test]
fn a_damaged_file_is_marked_and_the_next_open_sets_it_aside() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path());
    fs::write(dir.path().join("alerts.db"), [7_u8; 4096]).unwrap();
    assert!(open_alerts(&config, &TABLES).is_err());
    assert!(dir.path().join(".alerts.db.delete").exists());
    open_alerts(&config, &TABLES).unwrap();
    assert!(dir.path().join("alerts.db.bad").exists());
    assert!(!dir.path().join(".alerts.db.delete").exists());
}

#[cfg(unix)]
#[test]
fn a_reader_reads_what_nobody_can_write() {
    use nd_sqlite::{open_alerts_reader, rusqlite::Connection};
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let config = config(dir.path());
    let database = open_alerts(&config, &TABLES).unwrap();
    database
        .lock()
        .unwrap()
        .execute("INSERT INTO state VALUES ('one')", [])
        .unwrap();

    // another program writes
    let other = Connection::open(dir.path().join("alerts.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(names(&open_alerts_reader(&config).unwrap()), ["one"]);
    drop(other);

    // closed in order, and then neither the file nor its directory can be written
    assert!(database.close(std::time::Duration::from_secs(1)));
    drop(database);
    let set = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
    set(&dir.path().join("alerts.db"), 0o400).unwrap();
    set(dir.path(), 0o500).unwrap();
    let read = open_alerts_reader(&config).map(|conn| names(&conn));
    set(dir.path(), 0o700).unwrap();
    assert_eq!(read.unwrap(), ["one"]);
}
