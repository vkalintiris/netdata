// SPDX-License-Identifier: GPL-3.0-or-later
//! Moves the per-host `health_log_<uuid>` tables of old files into `health_log` and `health_log_detail`
//! (`health_migrate_old_health_log_table()` of sqlite_health.c).

use crate::{conn::Conn, functions::parse_uuid};
use rusqlite::params;
use uuid::Uuid;

const UPDATE_TRANSITION_ID: &str =
    "update health_log_detail set transition_id = uuid_random() where transition_id is null";
const UPDATE_HEALTH_LOG_ID: &str = "update health_log_detail set health_log_id = (select health_log_id from health_log where host_id = ?1 and alarm_id = health_log_detail.alarm_id) where health_log_id is null and host_id = ?2";
const UPDATE_LAST_TRANSITION_ID: &str = "update health_log set last_transition_id = (select transition_id from health_log_detail where health_log_id = health_log.health_log_id and alarm_id = health_log.alarm_id group by (alarm_id) having max(alarm_event_id)) where host_id = ?1";

/// The host of a table name like `health_log_XXXXXXXX_XXXX_XXXX_XXXX_XXXXXXXXXXXX`.
fn host_of(table: &str) -> Option<[u8; 16]> {
    // `health_log_` and 36 characters
    let mut text: [u8; 36] = table.as_bytes().get(11..)?.try_into().ok()?;
    // C overwrites these positions, whatever they hold
    for at in [8, 13, 18, 23] {
        text[at] = b'-';
    }
    parse_uuid(&text).map(Uuid::into_bytes)
}

/// Whether the table was moved, and so can be dropped.
pub(crate) fn migrate_table(conn: &Conn, table: &str) -> bool {
    let Some(host) = host_of(table) else {
        return false;
    };
    let host = host.as_slice();

    let copy_log = format!(
        "INSERT OR IGNORE INTO health_log (host_id, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context) SELECT ?1, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context from {table}"
    );
    let copy_detail = format!(
        "INSERT INTO health_log_detail (unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, host_id) SELECT unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, now_usec(1), ?1 from {table}"
    );

    // Each statement is prepared just before it runs, and one that cannot be prepared leaves the table in place.
    // As in C, one that fails to run does so only for the detail rows and the transition ids.
    let prepares = |sql: &str| {
        conn.raw()
            .prepare(sql)
            .inspect_err(|e| tracing::error!("Failed to prepare health log migration: {e}"))
            .is_ok()
    };
    let run = |result: rusqlite::Result<usize>| {
        result
            .inspect_err(|e| tracing::error!("Failed to migrate {table}: {e}"))
            .is_ok()
    };

    if !prepares(&copy_log) {
        return false;
    }
    run(conn.execute_uncached(&copy_log, params![host]));

    if !prepares(&copy_detail) || !run(conn.execute_uncached(&copy_detail, params![host])) {
        return false;
    }
    if !prepares(UPDATE_TRANSITION_ID) || !run(conn.execute_uncached(UPDATE_TRANSITION_ID, [])) {
        return false;
    }
    if !prepares(UPDATE_HEALTH_LOG_ID) {
        return false;
    }
    run(conn.execute_uncached(UPDATE_HEALTH_LOG_ID, params![host, host]));

    if !prepares(UPDATE_LAST_TRANSITION_ID) {
        return false;
    }
    run(conn.execute_uncached(UPDATE_LAST_TRANSITION_ID, params![host]));
    true
}
