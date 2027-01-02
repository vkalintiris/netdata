// SPDX-License-Identifier: GPL-3.0-or-later
//! Every migration, against what the C daemon makes of the same file.
//!
//! `fixtures/vN.sql` is a metadata database of schema version N: the `CREATE` statements of the last C revision
//! with that `DB_METADATA_VERSION` (from git history, with the per-host `health_log_<uuid>` and `aclk_alert_<uuid>`
//! tables of that time) and a few rows. The `expected-*.schema` files are dumps of those files after the C daemon of
//! revision 5e09cda807 started on them; `expected-fresh.schema` of the files it makes in an empty directory. The
//! expected rows come from runs of 6b3acfe8ab.

use crate::support::{META, config, meta_schema, one, rows, script};
use nd_sqlite::*;
use std::time::Duration;

const HOST: &str = "x'0a1b2c3d111122223333444455556666'";
const HOST_TABLE: &str = "0a1b2c3d_1111_2222_3333_444455556666";

/// (version, fixture, expected schema)
const VERSIONS: &[(u32, &str, &str)] = &[
    (
        0,
        include_str!("../fixtures/v0.sql"),
        include_str!("../fixtures/expected-from-v0.schema"),
    ),
    (
        1,
        include_str!("../fixtures/v1.sql"),
        include_str!("../fixtures/expected-from-v0.schema"),
    ),
    (
        2,
        include_str!("../fixtures/v2.sql"),
        include_str!("../fixtures/expected-from-v2.schema"),
    ),
    (
        3,
        include_str!("../fixtures/v3.sql"),
        include_str!("../fixtures/expected-from-v3.schema"),
    ),
    (
        4,
        include_str!("../fixtures/v4.sql"),
        include_str!("../fixtures/expected-from-v3.schema"),
    ),
    (
        5,
        include_str!("../fixtures/v5.sql"),
        include_str!("../fixtures/expected-from-v3.schema"),
    ),
    (
        6,
        include_str!("../fixtures/v6.sql"),
        include_str!("../fixtures/expected-from-v3.schema"),
    ),
    (
        7,
        include_str!("../fixtures/v7.sql"),
        include_str!("../fixtures/expected-from-v3.schema"),
    ),
    (
        8,
        include_str!("../fixtures/v8.sql"),
        include_str!("../fixtures/expected-from-v3.schema"),
    ),
    (
        9,
        include_str!("../fixtures/v9.sql"),
        include_str!("../fixtures/expected-from-v9.schema"),
    ),
    (
        10,
        include_str!("../fixtures/v10.sql"),
        include_str!("../fixtures/expected-from-v10.schema"),
    ),
    (
        11,
        include_str!("../fixtures/v11.sql"),
        include_str!("../fixtures/expected-from-v11.schema"),
    ),
    (
        12,
        include_str!("../fixtures/v12.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
    (
        13,
        include_str!("../fixtures/v13.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
    (
        14,
        include_str!("../fixtures/v14.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
    (
        15,
        include_str!("../fixtures/v15.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
    (
        16,
        include_str!("../fixtures/v16.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
    (
        17,
        include_str!("../fixtures/v17.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
    (
        18,
        include_str!("../fixtures/v18.sql"),
        include_str!("../fixtures/expected-from-v12.schema"),
    ),
];

fn migrate(dir: &std::path::Path) {
    let meta = open_meta(&config(dir)).unwrap();
    assert!(meta.close(Duration::from_secs(1)));
}

#[test]
fn every_version_migrates_to_what_c_makes_of_it() {
    for &(version, fixture, expected) in VERSIONS {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(META);
        script(&path, fixture);
        migrate(dir.path());
        assert_eq!(meta_schema(&path), expected, "from version {version}");
        assert_eq!(one(&path, "PRAGMA integrity_check"), "ok");
        // the host, its chart and its dimension survive the cleanup
        for table in ["host", "chart", "dimension", "alert_hash"] {
            let count = one(&path, &format!("select count(*) from {table}"));
            assert_eq!(count, "1", "{table} of version {version}");
        }
        // a second start changes nothing
        migrate(dir.path());
        assert_eq!(meta_schema(&path), expected, "again from version {version}");
    }
}

#[test]
fn per_host_health_logs_move_into_the_shared_tables() {
    for &(version, fixture, _) in VERSIONS.iter().filter(|v| v.0 <= 8) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(META);
        script(&path, fixture);
        migrate(dir.path());
        let log = format!(
            "select alarm_id, chart, chart_context, chart_name, exec, family, health_log_id, name, recipient, units \
             from health_log where host_id = {HOST}"
        );
        // before version 4 the old table had no chart_context
        let context = if version < 4 && !fixture.contains("chart_context text") {
            ""
        } else {
            "system.ram"
        };
        assert_eq!(
            one(&path, &log),
            format!("7|system.ram|{context}||e|ram|1|ram|r|%"),
            "version {version}"
        );
        assert_eq!(
            rows(
                &path,
                "select alarm_event_id, health_log_id, unique_id, when_key, new_value, new_status, summary \
                 from health_log_detail order by unique_id"
            ),
            ["1|1|101|1001|1.5|1.0|ram", "2|1|102|1002|2.5|1.0|ram"],
            "version {version}"
        );
        assert_eq!(
            one(
                &path,
                "select count(distinct transition_id), count(distinct global_id) > 0 from health_log_detail"
            ),
            "2|1"
        );
        assert_eq!(
            one(
                &path,
                "select last_transition_id = (select transition_id from health_log_detail where unique_id = 102) \
                 from health_log"
            ),
            "1"
        );
        assert_eq!(
            one(
                &path,
                "select count(*) from sqlite_schema where name like 'health_log\\_0a%' escape '\\'"
            ),
            "0"
        );
    }
}

#[test]
fn old_alert_queues_are_prepared_and_analyzed() {
    for &(version, fixture, _) in VERSIONS {
        if !fixture.contains("aclk_alert_") {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(META);
        script(&path, fixture);
        migrate(dir.path());
        let table = format!("aclk_alert_{HOST_TABLE}");
        // v6 to v7 copies the id into the new column
        let filtered = if version <= 6 { "101" } else { "99" };
        if fixture.contains("filtered_alert_unique_id") || version <= 6 {
            assert_eq!(
                one(
                    &path,
                    &format!("select filtered_alert_unique_id from {table}")
                ),
                filtered,
                "version {version}"
            );
        }
        if version <= 14 {
            let indexes = "select count(*) from sqlite_schema where name like 'aclk_alert_index@_%' escape '@'";
            assert_eq!(one(&path, indexes), "0", "version {version}");
        }
        if version <= 15 {
            let analyzed = format!("select count(*) > 0 from sqlite_stat1 where tbl = '{table}'");
            assert_eq!(one(&path, &analyzed), "1", "version {version}");
        }
    }
}

#[test]
fn a_newer_file_runs_no_step_and_gets_the_current_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(META);
    script(
        &path,
        "create table host(host_id blob primary key, hostname text); PRAGMA user_version=99;",
    );
    // the schema then misses columns, but nothing that the start needs
    migrate(dir.path());
    assert_eq!(one(&path, "PRAGMA user_version"), "20");
    assert_eq!(
        one(&path, "select count(*) from pragma_table_info('host')"),
        "2"
    );
}

#[test]
fn a_failed_step_is_where_the_next_start_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(META);
    // no room for another column: the step from version 1 fails
    let columns: Vec<_> = (0..1999).map(|i| format!("c{i}")).collect();
    script(
        &path,
        &format!(
            "create table host(host_id blob primary key, {}); PRAGMA user_version=1;",
            columns.join(",")
        ),
    );
    migrate(dir.path());
    assert_eq!(one(&path, "PRAGMA user_version"), "1");
}

#[test]
fn a_file_without_tables_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(META);
    script(&path, "PRAGMA user_version=0;");
    migrate(dir.path());
    assert_eq!(one(&path, "PRAGMA user_version"), "20");
}
