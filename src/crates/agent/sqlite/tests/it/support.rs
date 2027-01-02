// SPDX-License-Identifier: GPL-3.0-or-later
//! Files and rows, without netdata code between.

use nd_sqlite::{
    Config, Database, Location, Settings, rusqlite::Connection, rusqlite::types::Value,
};
use std::path::Path;

pub const META: &str = "netdata-meta.db";

pub fn config(dir: &Path) -> Config {
    Config::new(Location::Directory(dir.to_path_buf()), Settings::default())
}

/// Makes a file from a script, with a connection that has no netdata code in it.
pub fn script(path: &Path, sql: &str) {
    Connection::open(path).unwrap().execute_batch(sql).unwrap();
}

/// The rows of a query as `sqlite3` would print them, columns joined by `|`.
pub fn rows(path: &Path, sql: &str) -> Vec<String> {
    let db = Connection::open(path).unwrap();
    let mut statement = db.prepare(sql).unwrap();
    let columns = statement.column_count();
    let mut found = statement.query([]).unwrap();
    let mut rows = Vec::new();
    while let Some(row) = found.next().unwrap() {
        let row: Vec<String> = (0..columns)
            .map(|i| match row.get::<_, Value>(i).unwrap() {
                Value::Null => String::new(),
                Value::Integer(n) => n.to_string(),
                Value::Real(r) => format!("{r:?}"),
                Value::Text(t) => t,
                Value::Blob(b) => b.iter().map(|b| format!("{b:02X}")).collect(),
            })
            .collect();
        rows.push(row.join("|"));
    }
    rows
}

pub fn one(path: &Path, sql: &str) -> String {
    rows(path, sql).join("\n")
}

/// The version and schema of a metadata database, in the format of the expected files. The `aclk_alert_` tables are
/// left out: the C daemon that made the expected files drops them after the start.
pub fn meta_schema(path: &Path) -> String {
    let version = one(path, "PRAGMA user_version");
    let schema = one(
        path,
        "select type||' '||name||' '||ifnull(sql,'-') from sqlite_schema where name not like 'sqlite_stat%' and \
         tbl_name not like 'aclk\\_alert\\_%' escape '\\' order by type, name",
    );
    format!("user_version={version}\n{schema}\n")
}

#[track_caller]
pub fn close(database: Database) {
    assert!(database.close(nd_test::LIMIT));
}
