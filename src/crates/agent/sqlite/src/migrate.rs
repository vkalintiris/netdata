// SPDX-License-Identifier: GPL-3.0-or-later
//! `sqlite_db_migration.c`. Every step looks at what is there before changing it, so it is safe to repeat.

use crate::{conn::Conn, health_log};
use rusqlite::params;
use std::ops::ControlFlow;

/// Returns false when the step failed: its index then stays the version, and the next start resumes there.
type Step = fn(&Conn) -> bool;

/// `meta_migrate` steps; entry `n` takes a file from version `n` to `n + 1`.
const META: &[Step] = &[
    |_| true,
    v1_v2,
    v2_v3,
    v3_v4,
    v4_v5,
    v5_v6,
    v6_v7,
    v7_v8,
    v8_v9,
    v9_v10,
    v10_v11,
    v11_v12,
    v12_v13,
    v13_v14,
    v14_v15,
    v15_v16,
    v16_v17,
    // the same as the step before: some agents wrote a wrong alert_hash table
    v16_v17,
    v18_v19,
    v19_v20,
];
const CONTEXT: &[Step] = &[|_| true];
const ML: &[Step] = &[|_| true, ml_v1_v2];

/// Returns the version that the file is to be given.
pub(crate) fn meta(conn: &Conn, target: u32) -> u32 {
    // a file without tables is new: nothing to migrate
    if user_version(conn) == 0
        && conn.exec_integer(
            "select count(1) from sqlite_schema where type = 'table'",
            [],
        ) == 0
    {
        return target;
    }
    run(conn, target, "metadata", META)
}

pub(crate) fn context(conn: &Conn, target: u32) -> u32 {
    if user_version(conn) == 0 && !table_exists(conn, "context") {
        return target;
    }
    run(conn, target, "context", CONTEXT)
}

pub(crate) fn ml(conn: &Conn, target: u32) -> u32 {
    run(conn, target, "ml", ML)
}

fn user_version(conn: &Conn) -> u32 {
    // C reads a negative version as 0
    u32::try_from(conn.exec_integer("PRAGMA user_version", [])).unwrap_or(0)
}

fn run(conn: &Conn, target: u32, name: &str, steps: &[Step]) -> u32 {
    let version = user_version(conn);
    if version == target {
        tracing::info!("{name} database version is {target} (no migration needed)");
        return target;
    }
    tracing::info!(
        "Database version is {version}, current version is {target}. Running migration for {name} ..."
    );
    // a newer file runs no step and is given the current version
    for from in version..target {
        let Some(step) = steps.get(from as usize) else {
            break;
        };
        tracing::info!(
            "Running database \"{name}\" migration v{from} to v{}",
            from + 1
        );
        if !step(conn) {
            tracing::error!(
                "Database {name} migration from version {from} to version {} failed",
                from + 1
            );
            return from;
        }
    }
    target
}

fn table_exists(conn: &Conn, table: &str) -> bool {
    conn.exec_integer(
        "select 1 from sqlite_schema where type = 'table' and name = ?1",
        params![table],
    ) != 0
}

fn column_exists(conn: &Conn, table: &str, column: &str) -> bool {
    conn.exec_integer(
        "SELECT 1 FROM pragma_table_info(?1) where name = ?2",
        params![table, column],
    ) != 0
}

/// A table that exists and lacks a column.
fn lacks(conn: &Conn, table: &str, column: &str) -> bool {
    table_exists(conn, table) && !column_exists(conn, table, column)
}

fn batch(conn: &Conn, statements: &[&str]) -> bool {
    conn.init_batch(statements, "meta_migrate").is_ok()
}

/// A statement whose failure C ignores.
fn ignore(conn: &Conn, sql: &str) {
    if let Err(error) = conn.exec(sql) {
        tracing::debug!("Migration statement '{sql}' failed: {error}");
    }
}

/// The names that `select` answers with; None when it cannot be run.
fn names(conn: &Conn, select: &str) -> Option<Vec<String>> {
    if let Err(error) = conn.raw().prepare_cached(select) {
        tracing::error!("Failed to prepare a migration statement: {error}");
        return None;
    }
    let mut names = Vec::new();
    // C goes on with what it got before a failing step
    let _ = conn.query(select, [], |row| {
        names.extend(crate::column::text(row, 0));
        ControlFlow::Continue(())
    });
    Some(names)
}

fn quoted(name: &str) -> String {
    name.replace('"', "\"\"")
}

fn v1_v2(conn: &Conn) -> bool {
    !lacks(conn, "host", "hops")
        || batch(
            conn,
            &["ALTER TABLE host ADD hops INTEGER NOT NULL DEFAULT 0"],
        )
}

fn v2_v3(conn: &Conn) -> bool {
    !lacks(conn, "host", "memory_mode")
        || batch(
            conn,
            &[
                "ALTER TABLE host ADD memory_mode INT NOT NULL DEFAULT 0",
                "ALTER TABLE host ADD abbrev_timezone TEXT NOT NULL DEFAULT ''",
                "ALTER TABLE host ADD utc_offset INT NOT NULL DEFAULT 0",
                "ALTER TABLE host ADD program_name TEXT NOT NULL DEFAULT 'unknown'",
                "ALTER TABLE host ADD program_version TEXT NOT NULL DEFAULT 'unknown'",
                "ALTER TABLE host ADD entries INT NOT NULL DEFAULT 0",
                "ALTER TABLE host ADD health_enabled INT NOT NULL DEFAULT 0",
            ],
        )
}

/// For every table that matches `like` and lacks `column`, runs `statements` with the table name for `{}`.
fn add_column_to_tables(conn: &Conn, like: &str, column: &str, statements: &[&str]) -> bool {
    let select =
        format!("SELECT name FROM sqlite_schema WHERE type ='table' AND name LIKE '{like}'");
    let Some(tables) = names(conn, &select) else {
        return false;
    };
    for table in tables {
        if !column_exists(conn, &table, column) {
            for statement in statements {
                ignore(conn, &statement.replace("{}", &quoted(&table)));
            }
        }
    }
    true
}

fn v3_v4(conn: &Conn) -> bool {
    add_column_to_tables(
        conn,
        "health_log_%",
        "chart_context",
        &["ALTER TABLE \"{}\" ADD chart_context text"],
    )
}

fn v4_v5(conn: &Conn) -> bool {
    batch(
        conn,
        &[
            "DROP TABLE IF EXISTS chart_active",
            "DROP TABLE IF EXISTS dimension_active",
            "DROP TABLE IF EXISTS chart_hash",
            "DROP TABLE IF EXISTS chart_hash_map",
            "DROP VIEW IF EXISTS v_chart_hash",
        ],
    )
}

fn v5_v6(conn: &Conn) -> bool {
    batch(
        conn,
        &[
            "DROP TRIGGER IF EXISTS tr_dim_del",
            "DROP TABLE IF EXISTS dimension_delete",
        ],
    )
}

fn v6_v7(conn: &Conn) -> bool {
    add_column_to_tables(
        conn,
        "aclk_alert_%",
        "filtered_alert_unique_id",
        &[
            "ALTER TABLE \"{}\" ADD filtered_alert_unique_id",
            "UPDATE \"{}\" SET filtered_alert_unique_id = alert_unique_id",
        ],
    )
}

fn v7_v8(conn: &Conn) -> bool {
    add_column_to_tables(
        conn,
        "health_log_%",
        "transition_id",
        &["ALTER TABLE \"{}\" ADD transition_id blob"],
    )
}

fn v8_v9(conn: &Conn) -> bool {
    for sql in [
        "CREATE TABLE IF NOT EXISTS health_log (health_log_id INTEGER PRIMARY KEY, host_id blob, alarm_id int, config_hash_id blob, name text, chart text, family text, recipient text, units text, exec text, chart_context text, last_transition_id blob, UNIQUE (host_id, alarm_id))",
        "CREATE INDEX IF NOT EXISTS health_log_ind_1 ON health_log (host_id)",
        "CREATE TABLE IF NOT EXISTS health_log_detail (health_log_id int, unique_id int, alarm_id int, alarm_event_id int, updated_by_id int, updates_id int, when_key int, duration int, non_clear_duration int, flags int, exec_run_timestamp int, delay_up_to_timestamp int, info text, exec_code int, new_status real, old_status real, delay int, new_value double, old_value double, last_repeat int, transition_id blob, global_id int, summary text, host_id blob)",
        "CREATE INDEX IF NOT EXISTS health_log_d_ind_1 ON health_log_detail (unique_id)",
        "CREATE INDEX IF NOT EXISTS health_log_d_ind_2 ON health_log_detail (global_id)",
        "CREATE INDEX IF NOT EXISTS health_log_d_ind_3 ON health_log_detail (transition_id)",
        "CREATE INDEX IF NOT EXISTS health_log_d_ind_4 ON health_log_detail (health_log_id)",
        "ALTER TABLE alert_hash ADD source text",
        "CREATE INDEX IF NOT EXISTS alert_hash_index ON alert_hash (hash_id)",
    ] {
        ignore(conn, sql);
    }

    let Some(tables) = names(
        conn,
        "SELECT name FROM sqlite_schema WHERE type ='table' AND name LIKE 'health_log_%' AND name <> 'health_log_detail'",
    ) else {
        return false;
    };
    let moved: Vec<_> = tables
        .into_iter()
        .filter(|table| health_log::migrate_table(conn, table))
        .collect();
    for table in moved {
        ignore(conn, &format!("DROP table {table}"));
    }
    ignore(conn, "ALTER TABLE health_log_detail DROP COLUMN host_id");
    true
}

fn v9_v10(conn: &Conn) -> bool {
    !lacks(conn, "alert_hash", "chart_labels")
        || batch(conn, &["ALTER TABLE alert_hash ADD chart_labels TEXT"])
}

fn v10_v11(conn: &Conn) -> bool {
    !lacks(conn, "health_log", "chart_name")
        || batch(conn, &["ALTER TABLE health_log ADD chart_name TEXT"])
}

const FILL_SUMMARY: &str = "UPDATE health_log_detail SET summary = (select name from health_log where health_log_id = health_log_detail.health_log_id)";

fn v11_v12(conn: &Conn) -> bool {
    let done = !(lacks(conn, "health_log_detail", "summary")
        && lacks(conn, "alert_hash", "summary"))
        || batch(
            conn,
            &[
                "ALTER TABLE health_log_detail ADD summary TEXT",
                "ALTER TABLE alert_hash ADD summary TEXT",
            ],
        );
    if done {
        ignore(conn, FILL_SUMMARY);
    }
    done
}

fn v12_v13(conn: &Conn) -> bool {
    let mut done = true;
    if lacks(conn, "health_log_detail", "summary") {
        done = batch(conn, &["ALTER TABLE health_log_detail ADD summary TEXT"]);
        ignore(conn, FILL_SUMMARY);
    }
    // as in C, this result replaces the one above
    if lacks(conn, "alert_hash", "summary") {
        done = batch(conn, &["ALTER TABLE alert_hash ADD summary TEXT"]);
    }
    done
}

fn v13_v14(conn: &Conn) -> bool {
    !lacks(conn, "host", "last_connected")
        || batch(
            conn,
            &["ALTER TABLE host ADD last_connected INT NOT NULL DEFAULT 0"],
        )
}

/// Runs `statement`, with each name for `{}`, as one script whose failure C ignores.
fn on_names(conn: &Conn, select: &str, statement: &str) -> bool {
    let Some(found) = names(conn, select) else {
        return false;
    };
    let script: String = found
        .iter()
        .map(|name| statement.replace("{}", &quoted(name)))
        .collect();
    if !script.is_empty() {
        let _ = conn.execute_batch(&script);
    }
    true
}

fn v14_v15(conn: &Conn) -> bool {
    on_names(
        conn,
        "SELECT name FROM sqlite_schema WHERE type = 'index' AND name LIKE 'aclk_alert_index@_%' ESCAPE '@'",
        "DROP INDEX IF EXISTS \"{}\"; ",
    )
}

fn v15_v16(conn: &Conn) -> bool {
    on_names(
        conn,
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'aclk_alert_%'",
        "ANALYZE \"{}\"; ",
    )
}

fn v16_v17(conn: &Conn) -> bool {
    !lacks(conn, "alert_hash", "time_group_condition")
        || batch(
            conn,
            &[
                "ALTER TABLE alert_hash ADD time_group_condition INT",
                "ALTER TABLE alert_hash ADD time_group_value DOUBLE",
                "ALTER TABLE alert_hash ADD dims_group INT",
                "ALTER TABLE alert_hash ADD data_source INT",
            ],
        )
}

fn v18_v19(conn: &Conn) -> bool {
    !lacks(conn, "alert_hash", "time_group_options")
        || batch(
            conn,
            &["ALTER TABLE alert_hash ADD time_group_options text"],
        )
}

/// Alerts of a second kind share these tables.
fn v19_v20(conn: &Conn) -> bool {
    [
        ("health_log", "ALTER TABLE health_log ADD kind INT"),
        ("alert_hash", "ALTER TABLE alert_hash ADD kind INT"),
    ]
    .into_iter()
    .all(|(table, statement)| !lacks(conn, table, "kind") || batch(conn, &[statement]))
}

fn ml_v1_v2(conn: &Conn) -> bool {
    conn.exec_integer("PRAGMA auto_vacuum", []) == 2
        || conn
            .init_batch(
                &[
                    "PRAGMA journal_mode=delete",
                    "PRAGMA journal_mode=WAL",
                    "PRAGMA auto_vacuum=2",
                    "VACUUM",
                ],
                "ml_migrate",
            )
            .is_ok()
}
