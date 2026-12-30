// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    interface::Care,
    meta::{Meta, care},
    settings,
    told::listener::{ERRORS, WARNINGS},
};
use rusqlite::Connection;
use std::path::PathBuf;
use tempfile::TempDir;

/// Netdata 2.0 to 2.12 had these two so, and 1.47 too.
const OF_VERSION_18: &str = "
    CREATE TABLE alert_hash(hash_id blob PRIMARY KEY, date_updated int, alarm text, data_source INT);
    CREATE TABLE health_log (health_log_id INTEGER PRIMARY KEY, host_id blob, alarm_id int, name text, chart text,
        UNIQUE (host_id, alarm_id));
    INSERT INTO alert_hash VALUES (x'01', 1, 'an alert', 7);
    INSERT INTO health_log VALUES (3, x'02', 4, 'a name', 'a chart');
    PRAGMA user_version = 18;
";

struct Test {
    directory: TempDir,
}

impl Test {
    fn new() -> Self {
        settings::set_usual();
        let directory = TempDir::new().unwrap();
        Self { directory }
    }

    fn with(sql: &str) -> Self {
        let test = Self::new();
        test.sql(sql);
        test
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn sql(&self, sql: &str) {
        let file = Connection::open(self.path("netdata-meta.db")).unwrap();
        file.execute_batch(sql).unwrap();
    }

    fn number(&self, sql: &str) -> i64 {
        let file = Connection::open(self.path("netdata-meta.db")).unwrap();
        file.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn open(&self) -> Result<Meta, Trouble> {
        Meta::open(Some(self.directory.path()))
    }

    /// Why it does not open.
    fn trouble(&self) -> Trouble {
        self.open().err().expect("it does not open")
    }

    fn has_columns(&self) -> bool {
        self.number(
            "SELECT (SELECT count(*) FROM pragma_table_info('alert_hash') WHERE name IN ('time_group_options', 'kind')) \
             + (SELECT count(*) FROM pragma_table_info('health_log') WHERE name = 'kind')",
        ) == 3
    }
}

#[test]
fn a_new_file_has_all_tables() {
    let test = Test::new();
    drop(test.open().unwrap());
    let count = |kind| {
        test.number(&format!(
            "SELECT count(*) FROM sqlite_schema WHERE type = '{kind}' AND name NOT LIKE 'sqlite_%'"
        ))
    };
    assert_eq!(
        (count("table"), count("index"), count("trigger")),
        (17, 10, 3)
    );
    assert_eq!(test.number("PRAGMA user_version"), 20);
    assert_eq!(test.number("PRAGMA auto_vacuum"), 2);
    // and a second time
    drop(test.open().unwrap());
    assert!(ERRORS.take().is_empty());
}

#[test]
fn an_older_file_gets_what_is_new_and_loses_nothing() {
    let only_one = "ALTER TABLE alert_hash ADD time_group_options text;";
    let version_19 = format!("{only_one} PRAGMA user_version = 19");
    for more in ["", only_one, &version_19] {
        let test = Test::with(OF_VERSION_18);
        test.sql(more);
        drop(test.open().unwrap());
        assert!(test.has_columns());
        assert_eq!(test.number("PRAGMA user_version"), 20);
        assert_eq!(
            test.number("SELECT data_source FROM alert_hash WHERE kind IS NULL"),
            7
        );
        assert_eq!(
            test.number("SELECT alarm_id FROM health_log WHERE kind IS NULL"),
            4
        );
        assert!(ERRORS.take().is_empty());
    }
}

#[test]
fn a_step_leaves_out_what_is_done_or_not_there() {
    // the column is there but not the last one, and there is no health_log
    let test = Test::with(
        "CREATE TABLE alert_hash(hash_id blob PRIMARY KEY, time_group_options text, alarm text, data_source INT);
         PRAGMA user_version = 18",
    );
    drop(test.open().unwrap());
    assert!(ERRORS.take().is_empty());
    assert!(test.has_columns());
    assert_eq!(test.number("PRAGMA user_version"), 20);
}

/// As after `sqlite3 old .dump | sqlite3 new`.
#[test]
fn a_file_without_its_number_opens() {
    let test = Test::with(
        "CREATE TABLE alert_hash (hash_id, time_group_condition, dims_group, data_source); INSERT INTO alert_hash (hash_id) VALUES (7)",
    );
    drop(test.open().unwrap());
    assert_eq!(test.number("PRAGMA user_version"), 20);
    assert_eq!(test.number("SELECT hash_id FROM alert_hash"), 7);

    // as after damage in the first page
    test.sql("PRAGMA user_version = 0");
    fs::write(test.path(RECOVER), "").unwrap();
    drop(test.open().unwrap());
    assert!(!test.path(RECOVER).exists());
    assert_eq!(test.number("PRAGMA user_version"), 20);
    assert_eq!(test.number("SELECT hash_id FROM alert_hash"), 7);

    let test = Test::with("CREATE TABLE alert_hash (hash_id, time_group_condition, dims_group)");
    assert!(test.trouble().is_too_old());
}

#[test]
fn a_newer_file_opens() {
    let test = Test::with(OF_VERSION_18);
    drop(test.open().unwrap());
    test.sql("ALTER TABLE health_log ADD of_the_future; PRAGMA user_version = 21");
    drop(test.open().unwrap());
    assert_eq!(test.number("PRAGMA user_version"), 20);
    assert_eq!(
        test.number("SELECT count(of_the_future) FROM health_log"),
        0
    );
}

#[test]
fn a_step_that_fails_leaves_the_version() {
    let test = Test::with(
        "CREATE TABLE t (hash_id); CREATE VIEW alert_hash AS SELECT hash_id FROM t; PRAGMA user_version = 18",
    );
    drop(test.open().unwrap());
    assert_eq!(test.number("PRAGMA user_version"), 18);
    let errors = ERRORS.take();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("stays at version 18"))
    );
}

/// Also what is only in the log yet, as after a kill.
#[test]
fn a_file_that_is_too_old_stays_as_it_is() {
    for version in [17, 0] {
        let first = Test::new();
        let source = Connection::open(first.path("netdata-meta.db")).unwrap();
        source.pragma_update(None, "journal_mode", "WAL").unwrap();
        source.execute_batch("CREATE TABLE host (host_id)").unwrap();
        source.pragma_update(None, "user_version", version).unwrap();
        let test = Test::new();
        let names = ["netdata-meta.db", "netdata-meta.db-wal"];
        for name in names {
            fs::copy(first.path(name), test.path(name)).unwrap();
        }
        // its own Agent wanted it repaired
        fs::write(test.path(RECOVER), "").unwrap();
        let trouble = test.trouble();
        assert!(trouble.is_too_old());
        assert_eq!(trouble.errno(), 0);
        assert!(
            trouble
                .to_string()
                .contains(&format!("its version is {version}, the oldest"))
        );
        assert!(!care(test.directory.path(), Care::Compact));
        for name in names {
            assert!(fs::read(first.path(name)).unwrap() == fs::read(test.path(name)).unwrap());
        }
        assert!(test.path(RECOVER).exists() && !test.path(DELETE).exists());
    }
}

#[test]
fn a_file_that_is_no_database_is_set_aside_by_the_next_start() {
    let test = Test::new();
    let text = "this is no database ".repeat(500);
    fs::write(test.path("netdata-meta.db"), &text).unwrap();
    let trouble = test.trouble();
    assert_eq!(
        trouble.to_string(),
        "meta_version failed: SQLite rc 26, extended 26 (file is not a database), OS errno 0; reset requested for the next start"
    );
    assert!(!trouble.is_too_old() && test.path(DELETE).exists());
    drop(test.open().unwrap());
    assert!(!test.path(DELETE).exists());
    assert_eq!(
        fs::read_to_string(test.path("netdata-meta.bad")).unwrap(),
        text
    );
    assert!(WARNINGS.take()[0].contains("netdata-meta.bad"));
}

#[test]
fn a_damaged_file_is_marked() {
    let test = Test::with(OF_VERSION_18);
    let path = test.path("netdata-meta.db");
    let mut bytes = fs::read(&path).unwrap();
    // behind the header, the first page has the names of all tables
    bytes[100..200].fill(0xff);
    fs::write(&path, bytes).unwrap();
    let said = test.trouble().to_string();
    assert!(
        said.starts_with(
            "meta_config PRAGMA auto_vacuum failed: SQLite rc 11, extended 11 (database disk image is malformed), "
        ),
        "{said}"
    );
    assert!(said.ends_with("; recovery requested for the next start"));
    assert!(test.path(RECOVER).exists());
    // once it is there, nobody can make a mark
    fs::remove_file(test.path(RECOVER)).unwrap();
    fs::create_dir(test.path(RECOVER)).unwrap();
    let said = test.trouble().to_string();
    assert!(
        said.ends_with("; recovery could not be requested"),
        "{said}"
    );
}

/// The crate alone has an SQLite without the extension. The Agent has a test with it.
#[cfg(not(feature = "recover"))]
#[test]
fn without_the_extension_the_file_is_used_as_it_is() {
    let test = Test::with(OF_VERSION_18);
    fs::write(test.path(RECOVER), "").unwrap();
    drop(test.open().unwrap());
    assert!(!test.path(RECOVER).exists());
    assert!(ERRORS.take()[0].contains("without its extension"));
    assert!(!care(test.directory.path(), Care::Repair));
}

#[test]
fn the_system_says_why_it_does_not_open() {
    let test = Test::new();
    fs::create_dir(test.path("netdata-meta.db")).unwrap();
    let trouble = test.trouble();
    assert_ne!(trouble.errno(), 0);
    let said = trouble.to_string();
    assert!(
        said.starts_with(
            "meta_open failed: SQLite rc 14, extended 14 (unable to open database file), "
        ),
        "{said}"
    );
}

#[test]
fn the_reason_names_the_statement() {
    let test = Test::with("CREATE TABLE ind_d2 (a); PRAGMA user_version = 20");
    assert_eq!(
        test.trouble().to_string(),
        "meta_init #14 failed: SQLite rc 1, extended 1 (SQL logic error), OS errno 0"
    );
}

#[test]
fn what_belongs_to_nothing_goes() {
    let test = Test::new();
    drop(test.open().unwrap());
    // the node 2 has no chart
    test.sql(
        "INSERT INTO host (host_id, hostname) VALUES (x'01', 'one'), (x'02', 'two');
         INSERT INTO chart (chart_id, host_id) VALUES (x'11', x'01');
         INSERT INTO host_info (host_id, system_key, system_value) VALUES (x'01', 'a', 'b'), (x'02', 'a', 'b');
         INSERT INTO host_label (host_id, label_key, label_value) VALUES (x'01', 'a', 'b'), (x'02', 'a', 'b');
         INSERT INTO ctx_metadata_cleanup (host_id, context, date_created) VALUES (x'01', 'a', 1), (x'02', 'a', 1);
         INSERT INTO alert_hash (hash_id) VALUES (x'21');
         INSERT INTO alert_hash_cloud VALUES (x'21'), (x'22');
         CREATE INDEX health_log_d_ind_7 ON health_log_detail (alarm_id);",
    );
    drop(test.open().unwrap());
    for table in [
        "host",
        "node_instance",
        "host_info",
        "host_label",
        "ctx_metadata_cleanup",
    ] {
        let sql = format!("SELECT count(*) * 10 + (min(host_id) = x'01') FROM {table}");
        assert_eq!(test.number(&sql), 11, "{table}");
    }
    assert_eq!(
        test.number("SELECT count(*) FROM alert_hash_cloud WHERE hash_id = x'21'"),
        1
    );
    assert_eq!(test.number("SELECT count(*) FROM alert_hash_cloud"), 1);
    let index = "SELECT count(*) FROM sqlite_schema WHERE name = 'health_log_d_ind_7'";
    assert_eq!(test.number(index), 0);
}

#[test]
fn a_user_can_make_it_smaller_and_have_it_counted() {
    let test = Test::with(
        "CREATE TABLE t (a); CREATE INDEX i ON t (a);
         INSERT INTO t WITH RECURSIVE n (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM n WHERE n < 9999) SELECT n FROM n;
         DELETE FROM t WHERE a > 9; PRAGMA user_version = 20",
    );
    assert!(test.number("PRAGMA freelist_count") > 0);
    assert!(care(test.directory.path(), Care::Compact));
    assert_eq!(test.number("PRAGMA freelist_count"), 0);
    assert!(care(test.directory.path(), Care::Analyze));
    assert_eq!(test.number("SELECT stat = '9 1' FROM sqlite_stat1"), 1);
}

/// The names are those of nodes, some with a dash.
#[test]
fn the_alert_tables_of_old_agents_go() {
    let test = Test::new();
    drop(test.open().unwrap());
    test.sql(
        "CREATE TABLE \"aclk_alert_a-1\" (a); CREATE INDEX \"aclk_alert_index_a-1\" ON \"aclk_alert_a-1\" (a);
         CREATE TABLE \"aclk_alert_\"\"b\" (a); INSERT INTO \"aclk_alert_a-1\" VALUES (1);
         CREATE TRIGGER aclk_alert_t AFTER INSERT ON alert_queue BEGIN DELETE FROM alert_queue; END;
         CREATE INDEX aclk_alert_i ON alert_queue (status); CREATE TABLE aclk_alert (a);",
    );
    drop(test.open().unwrap());
    let old = "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'aclk_alert%'";
    assert_eq!(test.number(old), 1);
    assert_eq!(
        test.number(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('aclk_alert', 'alert_queue')"
        ),
        2
    );
    assert!(ERRORS.take().is_empty());
}

#[test]
fn a_file_opens_with_an_alert_table_that_cannot_go() {
    let test = Test::new();
    drop(test.open().unwrap());
    test.sql(
        "PRAGMA writable_schema = ON; INSERT INTO sqlite_schema VALUES \
         ('table', 'aclk_alert_a', 'aclk_alert_a', 0, 'CREATE VIRTUAL TABLE aclk_alert_a USING gone (a)')",
    );
    drop(test.open().unwrap());
    let errors = ERRORS.take();
    assert!(
        errors[0].contains("no such module: gone")
            && errors[1].contains("Failed to drop unused ACLK tables")
    );
}
