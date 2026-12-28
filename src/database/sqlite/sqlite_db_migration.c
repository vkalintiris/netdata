// SPDX-License-Identifier: GPL-3.0-or-later

#include "sqlite_db_migration.h"
#include "sqlite_metadata.h"

static int return_int_cb(void *data, int argc, char **argv, char **column)
{
    int *status = data;
    UNUSED(argc);
    UNUSED(column);
    *status = (int) str2uint32_t(argv[0], NULL);
    return 0;
}

static int get_auto_vaccum(sqlite3 *database)
{
    char *err_msg = NULL;
    char sql[128];

    int exists = 0;

    snprintf(sql, sizeof(sql) - 1, "PRAGMA auto_vacuum");

    int rc = sqlite3_exec_monitored(database, sql, return_int_cb, (void *) &exists, &err_msg);
    if (rc != SQLITE_OK) {
        netdata_log_info("Error checking database auto vacuum setting; %s", err_msg);
        sqlite3_free(err_msg);
    }

    return exists;
}

int db_table_count(sqlite3 *database)
{
    char *err_msg = NULL;
    char sql[128];

    int count = 0;
    snprintf(sql, sizeof(sql) - 1, "select count(1) from sqlite_schema where type = 'table'");
    int rc = sqlite3_exec_monitored(database, sql, return_int_cb, (void *) &count, &err_msg);
    if (rc != SQLITE_OK) {
        netdata_log_info("Error checking database table count; %s", err_msg);
        sqlite3_free(err_msg);
    }
    return count;
}

int table_exists_in_database(sqlite3 *database, const char *table)
{
    char *err_msg = NULL;

    int exists = 0;

    char *sql = sqlite3_mprintf("select 1 from sqlite_schema where type = 'table' and name = %Q", table);
    if (unlikely(!sql)) {
        netdata_log_info("Error checking table existence; failed to allocate SQL statement");
        return 0;
    }

    int rc = sqlite3_exec_monitored(database, sql, return_int_cb, (void *) &exists, &err_msg);
    sqlite3_free(sql);
    if (rc != SQLITE_OK) {
        netdata_log_info("Error checking table existence; %s", err_msg);
        sqlite3_free(err_msg);
    }

    return exists;
}

static int column_exists_in_table(sqlite3 *database, const char *table, const char *column)
{
    char *err_msg = NULL;

    int exists = 0;

    char *sql = sqlite3_mprintf("SELECT 1 FROM pragma_table_info(%Q) where name = %Q", table, column);
    if (unlikely(!sql)) {
        netdata_log_info("Error checking column existence; failed to allocate SQL statement");
        return 0;
    }

    int rc = sqlite3_exec_monitored(database, sql, return_int_cb, (void *) &exists, &err_msg);
    sqlite3_free(sql);
    if (rc != SQLITE_OK) {
        netdata_log_info("Error checking column existence; %s", err_msg);
        sqlite3_free(err_msg);
    }

    return exists;
}

static int get_database_user_version(sqlite3 *database)
{
    int user_version = 0;

    int rc = sqlite3_exec_monitored(database, "PRAGMA user_version", return_int_cb, (void *)&user_version, NULL);
    if (rc != SQLITE_OK)
        netdata_log_error("Failed to get user version for database");

    return user_version;
}

const char *database_migrate_v1_v2[] = {
    "ALTER TABLE host ADD hops INTEGER NOT NULL DEFAULT 0",
    NULL
};

const char *database_migrate_v2_v3[] = {
    "ALTER TABLE host ADD memory_mode INT NOT NULL DEFAULT 0",
    "ALTER TABLE host ADD abbrev_timezone TEXT NOT NULL DEFAULT ''",
    "ALTER TABLE host ADD utc_offset INT NOT NULL DEFAULT 0",
    "ALTER TABLE host ADD program_name TEXT NOT NULL DEFAULT 'unknown'",
    "ALTER TABLE host ADD program_version TEXT NOT NULL DEFAULT 'unknown'",
    "ALTER TABLE host ADD entries INT NOT NULL DEFAULT 0",
    "ALTER TABLE host ADD health_enabled INT NOT NULL DEFAULT 0",
    NULL
};

const char *database_migrate_v4_v5[] = {
    "DROP TABLE IF EXISTS chart_active",
    "DROP TABLE IF EXISTS dimension_active",
    "DROP TABLE IF EXISTS chart_hash",
    "DROP TABLE IF EXISTS chart_hash_map",
    "DROP VIEW IF EXISTS v_chart_hash",
    NULL
};

const char *database_migrate_v5_v6[] = {
    "DROP TRIGGER IF EXISTS tr_dim_del",
    "DROP TABLE IF EXISTS dimension_delete",
    NULL
};

const char *database_migrate_v9_v10[] = {
    "ALTER TABLE alert_hash ADD chart_labels TEXT",
    NULL
};

const char *database_migrate_v10_v11[] = {
    "ALTER TABLE health_log ADD chart_name TEXT",
    NULL
};

const char *database_migrate_v11_v12[] = {
    "ALTER TABLE health_log_detail ADD summary TEXT",
    "ALTER TABLE alert_hash ADD summary TEXT",
    NULL
};

const char *database_migrate_v12_v13_detail[] = {
    "ALTER TABLE health_log_detail ADD summary TEXT",
    NULL
};

const char *database_migrate_v12_v13_hash[] = {
    "ALTER TABLE alert_hash ADD summary TEXT",
    NULL
};

const char *database_migrate_v13_v14[] = {
    "ALTER TABLE host ADD last_connected INT NOT NULL DEFAULT 0",
    NULL
};

const char *database_migrate_v16_v17[] = {
    "ALTER TABLE alert_hash ADD time_group_condition INT",
    "ALTER TABLE alert_hash ADD time_group_value DOUBLE",
    "ALTER TABLE alert_hash ADD dims_group INT",
    "ALTER TABLE alert_hash ADD data_source INT",
    NULL
};

// Note: Same as database_migrate_v16_v17. This is not wrong
//       Do additional migration to handle agents that created wrong alert_hash table
const char *database_migrate_v17_v18[] = {
    "ALTER TABLE alert_hash ADD time_group_condition INT",
    "ALTER TABLE alert_hash ADD time_group_value DOUBLE",
    "ALTER TABLE alert_hash ADD dims_group INT",
    "ALTER TABLE alert_hash ADD data_source INT",
    NULL
};

// adds the alert lookup condition as written, so gap tokens and the
// predecessor keyword survive a restart
const char *database_migrate_v18_v19[] = {
    "ALTER TABLE alert_hash ADD time_group_options text",
    NULL
};

const char *database_migrate_v19_v20_log[] = {
    "ALTER TABLE health_log ADD kind INT",
    NULL
};

const char *database_migrate_v19_v20_hash[] = {
    "ALTER TABLE alert_hash ADD kind INT",
    NULL
};


static int do_migration_v1_v2(sqlite3 *database)
{
    if (table_exists_in_database(database, "host") && !column_exists_in_table(database, "host", "hops"))
        return init_database_batch(database, &database_migrate_v1_v2[0], "meta_migrate");
    return 0;
}

static int do_migration_v2_v3(sqlite3 *database)
{
    if (table_exists_in_database(database, "host") && !column_exists_in_table(database, "host", "memory_mode"))
        return init_database_batch(database, &database_migrate_v2_v3[0], "meta_migrate");
    return 0;
}

// For every table whose name matches 'like_pattern' and is missing 'column',
// run each SQLite-formatted statement in 'stmts_fmt' (one '%w' conversion inside double quotes).
static int add_column_to_matching_tables(
    sqlite3 *database, const char *like_pattern, const char *column,
    const char *const *stmts_fmt, size_t stmt_count, const char *err_context)
{
    char *sql = sqlite3_mprintf(
        "SELECT name FROM sqlite_schema WHERE type ='table' AND name LIKE %Q", like_pattern);
    if (unlikely(!sql)) {
        error_report("Failed to allocate statement to alter %s tables", err_context);
        return 1;
    }

    sqlite3_stmt *res = NULL;
    int rc = sqlite3_prepare_v2(database, sql, -1, &res, 0);
    sqlite3_free(sql);
    if (rc != SQLITE_OK) {
        error_report("Failed to prepare statement to alter %s tables", err_context);
        return 1;
    }

    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        const char *name = (const char *) sqlite3_column_text(res, 0);
        if (unlikely(!name))
            continue;
        char *table = strdupz(name);
        if (!column_exists_in_table(database, table, column)) {
            for (size_t i = 0; i < stmt_count; i++) {
                sql = sqlite3_mprintf(stmts_fmt[i], table);
                if (unlikely(!sql)) {
                    error_report("Failed to allocate statement to alter %s tables", err_context);
                    freez(table);
                    SQLITE_FINALIZE(res);
                    return 1;
                }
                sqlite3_exec_monitored(database, sql, 0, 0, NULL);
                sqlite3_free(sql);
            }
        }
        freez(table);
    }

    SQLITE_FINALIZE(res);

    return 0;
}

static int do_migration_v3_v4(sqlite3 *database)
{
    const char *stmts[] = { "ALTER TABLE \"%w\" ADD chart_context text" };
    return add_column_to_matching_tables(database, "health_log_%", "chart_context", stmts, 1, "health_log");
}

static int do_migration_v4_v5(sqlite3 *database)
{
    return init_database_batch(database, &database_migrate_v4_v5[0], "meta_migrate");
}

static int do_migration_v5_v6(sqlite3 *database)
{
    return init_database_batch(database, &database_migrate_v5_v6[0], "meta_migrate");
}

static int do_migration_v6_v7(sqlite3 *database)
{
    const char *stmts[] = {
        "ALTER TABLE \"%w\" ADD filtered_alert_unique_id",
        "UPDATE \"%w\" SET filtered_alert_unique_id = alert_unique_id",
    };
    return add_column_to_matching_tables(database, "aclk_alert_%", "filtered_alert_unique_id", stmts, 2, "aclk_alert");
}

static int do_migration_v7_v8(sqlite3 *database)
{
    const char *stmts[] = { "ALTER TABLE \"%w\" ADD transition_id blob" };
    return add_column_to_matching_tables(database, "health_log_%", "transition_id", stmts, 1, "health_log");
}

#define SQL_COPY_HEALTH_LOG(table) "INSERT OR IGNORE INTO health_log (host_id, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context) SELECT ?1, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context from %s", table
#define SQL_COPY_HEALTH_LOG_DETAIL(table) "INSERT INTO health_log_detail (unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, host_id) SELECT unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, now_usec(1), ?1 from %s", table
#define SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID "update health_log_detail set transition_id = uuid_random() where transition_id is null"
#define SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID "update health_log_detail set health_log_id = (select health_log_id from health_log where host_id = ?1 and alarm_id = health_log_detail.alarm_id) where health_log_id is null and host_id = ?2"
#define SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID "update health_log set last_transition_id = (select transition_id from health_log_detail where health_log_id = health_log.health_log_id and alarm_id = health_log.alarm_id group by (alarm_id) having max(alarm_event_id)) where host_id = ?1"

// Gives each parameter of the statement the node. The caller goes on after one that `can_fail`, unless SQLite does not take it at all.
static bool run_for_node(sqlite3 *database, const char *sql, const nd_uuid_t *node, const char *what, bool can_fail)
{
    sqlite3_stmt *res = NULL;
    int rc = sqlite3_prepare_v2(database, sql, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to %s, rc = %d", what, rc);
        return false;
    }

    for (int i = 1; i <= sqlite3_bind_parameter_count(res); i++) {
        rc = sqlite3_bind_blob(res, i, node, sizeof(*node), SQLITE_STATIC);
        if (unlikely(rc != SQLITE_OK)) {
            SQLITE_FINALIZE(res);
            return false;
        }
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE))
        error_report("Failed to execute statement to %s, rc = %d", what, rc);
    SQLITE_FINALIZE(res);
    return rc == SQLITE_DONE || can_fail;
}

// Moves the events of a node from its table, health_log_XXXXXXXX_XXXX_XXXX_XXXX_XXXXXXXXXXXX, to those that all nodes share.
// false: they cannot be moved.
static bool move_old_health_log_table(sqlite3 *database, const char *table)
{
    if (strnlen(table, 46) != 46)
        return false;

    CLEAN_CHAR_P *guid = strdupz(table + 11);
    nd_uuid_t node;
    if (uuid_parse_fix(guid, node))
        return false;

    char copy_alerts[2048], copy_events[2048];
    snprintfz(copy_alerts, sizeof(copy_alerts) - 1, SQL_COPY_HEALTH_LOG(table));
    snprintfz(copy_events, sizeof(copy_events) - 1, SQL_COPY_HEALTH_LOG_DETAIL(table));

    return run_for_node(database, copy_alerts, &node, "copy health log", true) &&
           run_for_node(database, copy_events, &node, "copy health log detail", false) &&
           run_for_node(database, SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID, &node,
                        "update health log detail with transition ids", false) &&
           run_for_node(database, SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID, &node,
                        "update health log detail with health log ids", true) &&
           run_for_node(database, SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID, &node,
                        "update health log with last transition id", true);
}

static int do_migration_v8_v9(sqlite3 *database)
{
    char sql[2048];
    int rc;
    sqlite3_stmt *res = NULL;

    //create the health_log table and it's index
    snprintfz(sql, sizeof(sql) - 1, "CREATE TABLE IF NOT EXISTS health_log (health_log_id INTEGER PRIMARY KEY, host_id blob, alarm_id int, " \
              "config_hash_id blob, name text, chart text, family text, recipient text, units text, exec text, " \
              "chart_context text, last_transition_id blob, UNIQUE (host_id, alarm_id))");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    //TODO indexes
    snprintfz(sql, sizeof(sql) - 1, "CREATE INDEX IF NOT EXISTS health_log_ind_1 ON health_log (host_id)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    snprintfz(sql, sizeof(sql) - 1, "CREATE TABLE IF NOT EXISTS health_log_detail (health_log_id int, unique_id int, alarm_id int, alarm_event_id int, " \
              "updated_by_id int, updates_id int, when_key int, duration int, non_clear_duration int, " \
              "flags int, exec_run_timestamp int, delay_up_to_timestamp int, " \
              "info text, exec_code int, new_status real, old_status real, delay int, " \
              "new_value double, old_value double, last_repeat int, transition_id blob, global_id int, summary text, host_id blob)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    snprintfz(sql, sizeof(sql) - 1, "CREATE INDEX IF NOT EXISTS health_log_d_ind_1 ON health_log_detail (unique_id)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);
    snprintfz(sql, sizeof(sql) - 1, "CREATE INDEX IF NOT EXISTS health_log_d_ind_2 ON health_log_detail (global_id)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);
    snprintfz(sql, sizeof(sql) - 1, "CREATE INDEX IF NOT EXISTS health_log_d_ind_3 ON health_log_detail (transition_id)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);
    snprintfz(sql, sizeof(sql) - 1, "CREATE INDEX IF NOT EXISTS health_log_d_ind_4 ON health_log_detail (health_log_id)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    snprintfz(sql, sizeof(sql) - 1, "ALTER TABLE alert_hash ADD source text");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    snprintfz(sql, sizeof(sql) - 1, "CREATE INDEX IF NOT EXISTS alert_hash_index ON alert_hash (hash_id)");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    snprintfz(sql, sizeof(sql) - 1, "SELECT name FROM sqlite_schema WHERE type ='table' AND name LIKE 'health_log_%%' AND name <> 'health_log_detail'");
    rc = sqlite3_prepare_v2(database, sql, -1, &res, 0);
    if (rc != SQLITE_OK) {
        error_report("Failed to prepare statement to alter health_log tables");
        return 1;
    }

    DICTIONARY *dict_tables = dictionary_create(DICT_OPTION_NONE);

    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        const char *name = (const char *) sqlite3_column_text(res, 0);
        if (likely(name))
            dictionary_set(dict_tables, name, NULL, 0);
    }

    SQLITE_FINALIZE(res);

    char *table = NULL;
    dfe_start_read(dict_tables, table) {
        // all or nothing: after a crash in between, the next start would copy the events again
        (void)db_execute(database, "BEGIN TRANSACTION", NULL);
        bool is_moved = move_old_health_log_table(database, table_dfe.name);
        if (is_moved)
            sql_drop_table(table_dfe.name);
        (void)db_execute(database, is_moved ? "COMMIT TRANSACTION" : "ROLLBACK TRANSACTION", NULL);
    }
    dfe_done(table);
    dictionary_destroy(dict_tables);

    snprintfz(sql, sizeof(sql) - 1, "ALTER TABLE health_log_detail DROP COLUMN host_id");
    sqlite3_exec_monitored(database, sql, 0, 0, NULL);

    return 0;
}

static int do_migration_v9_v10(sqlite3 *database)
{
    if (table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "chart_labels"))
        return init_database_batch(database, &database_migrate_v9_v10[0], "meta_migrate");
    return 0;
}

static int do_migration_v10_v11(sqlite3 *database)
{
    if (table_exists_in_database(database, "health_log") && !column_exists_in_table(database, "health_log", "chart_name"))
        return init_database_batch(database, &database_migrate_v10_v11[0], "meta_migrate");

    return 0;
}

#define MIGR_11_12_UPD_HEALTH_LOG_DETAIL "UPDATE health_log_detail SET summary = (select name from health_log where health_log_id = health_log_detail.health_log_id)"
static int do_migration_v11_v12(sqlite3 *database)
{
    int rc = 0;

    if (table_exists_in_database(database, "health_log_detail") && !column_exists_in_table(database, "health_log_detail", "summary") &&
        table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "summary"))
        rc = init_database_batch(database, &database_migrate_v11_v12[0], "meta_migrate");

    if (!rc)
        sqlite3_exec_monitored(database, MIGR_11_12_UPD_HEALTH_LOG_DETAIL, 0, 0, NULL);

    return rc;
}

// Run 'stmt_fmt' (one '%w' conversion inside double quotes) against every name returned
// by 'select_sql', batched into a single execution.
static int execute_on_matching_names(
    sqlite3 *database, const char *select_sql, const char *stmt_fmt, const char *err_context)
{
    sqlite3_stmt *res = NULL;
    if (sqlite3_prepare_v2(database, select_sql, -1, &res, 0) != SQLITE_OK) {
        error_report("Failed to prepare statement to %s", err_context);
        return 1;
    }

    BUFFER *wb = buffer_create(128, NULL);
    size_t count = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        const char *name = (const char *) sqlite3_column_text(res, 0);
        if (unlikely(!name))
            continue;
        char *sql = sqlite3_mprintf(stmt_fmt, name);
        if (unlikely(!sql)) {
            error_report("Failed to allocate statement to %s", err_context);
            SQLITE_FINALIZE(res);
            buffer_free(wb);
            return 1;
        }
        buffer_strcat(wb, sql);
        sqlite3_free(sql);
        count++;
    }

    SQLITE_FINALIZE(res);

    if (count)
        (void)db_execute(database, buffer_tostring(wb), NULL);

    buffer_free(wb);
    return 0;
}

static int do_migration_v14_v15(sqlite3 *database)
{
    return execute_on_matching_names(
        database,
        "SELECT name FROM sqlite_schema WHERE type = 'index' AND name LIKE 'aclk_alert_index@_%' ESCAPE '@'",
        "DROP INDEX IF EXISTS \"%w\"; ",
        "drop unused indices");
}

static int do_migration_v15_v16(sqlite3 *database)
{
    return execute_on_matching_names(
        database,
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'aclk_alert_%'",
        "ANALYZE \"%w\"; ",
        "analyze aclk_alert tables");
}

static int do_migration_v16_v17(sqlite3 *database)
{
    if (table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "time_group_condition"))
        return init_database_batch(database, &database_migrate_v16_v17[0], "meta_migrate");

    return 0;
}

static int do_migration_v17_v18(sqlite3 *database)
{
    if (table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "time_group_condition"))
        return init_database_batch(database, &database_migrate_v17_v18[0], "meta_migrate");

    return 0;
}

static int do_migration_v18_v19(sqlite3 *database)
{
    if (table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "time_group_options"))
        return init_database_batch(database, &database_migrate_v18_v19[0], "meta_migrate");

    return 0;
}

static int do_migration_v19_v20(sqlite3 *database)
{
    int rc = 0;

    if (table_exists_in_database(database, "health_log") && !column_exists_in_table(database, "health_log", "kind"))
        rc = init_database_batch(database, &database_migrate_v19_v20_log[0], "meta_migrate");

    if (!rc && table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "kind"))
        rc = init_database_batch(database, &database_migrate_v19_v20_hash[0], "meta_migrate");

    return rc;
}


static int do_migration_v12_v13(sqlite3 *database)
{
    int rc = 0;

    if (table_exists_in_database(database, "health_log_detail") && !column_exists_in_table(database, "health_log_detail", "summary")) {
        rc = init_database_batch(database, &database_migrate_v12_v13_detail[0], "meta_migrate");
        sqlite3_exec_monitored(database, MIGR_11_12_UPD_HEALTH_LOG_DETAIL, 0, 0, NULL);
    }

    if (table_exists_in_database(database, "alert_hash") && !column_exists_in_table(database, "alert_hash", "summary"))
        rc = init_database_batch(database, &database_migrate_v12_v13_hash[0], "meta_migrate");

    return rc;
}

static int do_migration_v13_v14(sqlite3 *database)
{
    if (table_exists_in_database(database, "host") && !column_exists_in_table(database, "host", "last_connected"))
        return init_database_batch(database, &database_migrate_v13_v14[0], "meta_migrate");

    return 0;
}


// Actions for ML migration
const char *database_ml_migrate_v1_v2[] = {
    "PRAGMA journal_mode=delete",
    "PRAGMA journal_mode=WAL",
    "PRAGMA auto_vacuum=2",
    "VACUUM",
    NULL
};

static int do_ml_migration_v1_v2(sqlite3 *database)
{
    if (get_auto_vaccum(database) != 2)
        return init_database_batch(database, &database_ml_migrate_v1_v2[0], "ml_migrate");
    return 0;
}

static int do_migration_noop(sqlite3 *database)
{
    UNUSED(database);
    return 0;
}

typedef struct database_func_migration_list {
    char *name;
    int (*func)(sqlite3 *database);
} DATABASE_FUNC_MIGRATION_LIST;


static int migrate_database(sqlite3 *database, int target_version, char *db_name, DATABASE_FUNC_MIGRATION_LIST *migration_list)
{
    int user_version = 0;
    char *err_msg = NULL;

    int rc = sqlite3_exec_monitored(database, "PRAGMA user_version", return_int_cb, (void *) &user_version, &err_msg);
    if (rc != SQLITE_OK) {
        netdata_log_info("Error checking the %s database version; %s", db_name, err_msg);
        sqlite3_free(err_msg);
    }

    if (likely(user_version == target_version)) {
        errno_clear();
        netdata_log_info("%s database version is %d (no migration needed)", db_name, target_version);
        return target_version;
    }

    netdata_log_info("Database version is %d, current version is %d. Running migration for %s ...", user_version, target_version, db_name);
    for (int i = user_version; i < target_version && migration_list[i].func; i++) {
        netdata_log_info("Running database \"%s\" migration %s", db_name, migration_list[i].name);
        rc = (migration_list[i].func)(database);
        if (unlikely(rc)) {
            error_report("Database %s migration from version %d to version %d failed", db_name, i, i + 1);
            return i;
        }
    }
    return target_version;
}

DATABASE_FUNC_MIGRATION_LIST migration_action[] = {
    {.name = "v0 to v1",  .func = do_migration_noop},
    {.name = "v1 to v2",  .func = do_migration_v1_v2},
    {.name = "v2 to v3",  .func = do_migration_v2_v3},
    {.name = "v3 to v4",  .func = do_migration_v3_v4},
    {.name = "v4 to v5",  .func = do_migration_v4_v5},
    {.name = "v5 to v6",  .func = do_migration_v5_v6},
    {.name = "v6 to v7",  .func = do_migration_v6_v7},
    {.name = "v7 to v8",  .func = do_migration_v7_v8},
    {.name = "v8 to v9",  .func = do_migration_v8_v9},
    {.name = "v9 to v10",  .func = do_migration_v9_v10},
    {.name = "v10 to v11",  .func = do_migration_v10_v11},
    {.name = "v11 to v12",  .func = do_migration_v11_v12},
    {.name = "v12 to v13",  .func = do_migration_v12_v13},
    {.name = "v13 to v14",  .func = do_migration_v13_v14},
    {.name = "v14 to v15",  .func = do_migration_v14_v15},
    {.name = "v15 to v16",  .func = do_migration_v15_v16},
    {.name = "v16 to v17",  .func = do_migration_v16_v17},
    {.name = "v17 to v18",  .func = do_migration_v17_v18},
    {.name = "v18 to v19",  .func = do_migration_v18_v19},
    {.name = "v19 to v20",  .func = do_migration_v19_v20},
    // the terminator of this array
    {.name = NULL, .func = NULL}
};

DATABASE_FUNC_MIGRATION_LIST context_migration_action[] = {
    {.name = "v0 to v1",  .func = do_migration_noop},
    // the terminator of this array
    {.name = NULL, .func = NULL}
};

DATABASE_FUNC_MIGRATION_LIST ml_migration_action[] = {
    {.name = "v0 to v1",  .func = do_migration_noop},
    {.name = "v1 to v2",  .func = do_ml_migration_v1_v2},
    // the terminator of this array
    {.name = NULL, .func = NULL}
};

int perform_database_migration(sqlite3 *database, int target_version)
{
    int user_version = get_database_user_version(database);

    if (!user_version && !db_table_count(database))
        return target_version;

    return migrate_database(database, target_version, "metadata", migration_action);
}

int perform_context_database_migration(sqlite3 *database, int target_version)
{
    int user_version = get_database_user_version(database);

    if (!user_version && !table_exists_in_database(database, "context"))
        return target_version;

    return migrate_database(database, target_version, "context", context_migration_action);
}

int perform_ml_database_migration(sqlite3 *database, int target_version)
{
    return migrate_database(database, target_version, "ml", ml_migration_action);
}

// Run a query that returns one integer, on a connection without double-quoted string literals.
static int64_t dqs_unittest_query_int(sqlite3 *database, const char *sql)
{
    sqlite3_stmt *res = NULL;
    int64_t value = -1;

    if (sqlite3_prepare_v2(database, sql, -1, &res, 0) != SQLITE_OK)
        return -1;
    if (sqlite3_step(res) == SQLITE_ROW)
        value = sqlite3_column_int64(res, 0);
    sqlite3_finalize(res);
    return value;
}

// The v14->v16 migrations must work on an SQLite built with SQLITE_DQS=0, which rejects "x" as a string literal.
int sql_migration_dqs_unittest(void)
{
    int errors = 0;

    // aclk_alert_indexz1 only matches if the escaped '_' in the v14->v15 pattern is lost
    sqlite3 *database = sqlite_unittest_open_without_dqs(
        "MIGRATION DQS TEST",
        "CREATE TABLE aclk_alert_x(id INT); INSERT INTO aclk_alert_x VALUES (1), (2); "
        "CREATE INDEX aclk_alert_index_1 ON aclk_alert_x(id); "
        "CREATE INDEX aclk_alert_indexz1 ON aclk_alert_x(id);");
    if (!database)
        return 1;

    if (do_migration_v14_v15(database)) {
        fprintf(stderr, "MIGRATION DQS TEST: v14->v15 failed: %s\n", sqlite3_errmsg(database));
        errors++;
    }
    else if (
        dqs_unittest_query_int(database, "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'aclk_alert_index_1'") != 0 ||
        dqs_unittest_query_int(database, "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'aclk_alert_indexz1'") != 1) {
        fprintf(stderr, "MIGRATION DQS TEST: v14->v15 dropped the wrong indexes\n");
        errors++;
    }

    if (do_migration_v15_v16(database)) {
        fprintf(stderr, "MIGRATION DQS TEST: v15->v16 failed: %s\n", sqlite3_errmsg(database));
        errors++;
    }
    else if (dqs_unittest_query_int(database, "SELECT COUNT(*) FROM sqlite_stat1 WHERE tbl = 'aclk_alert_x'") <= 0) {
        fprintf(stderr, "MIGRATION DQS TEST: v15->v16 did not analyze aclk_alert_x\n");
        errors++;
    }

    sqlite3_close_v2(database);
    fprintf(stderr, "MIGRATION DQS TEST: %s\n", errors ? "FAILED" : "passed");
    return errors ? 1 : 0;
}

// The alert_hash of the release before the condition of an alert was stored as it was written. Kept as it was there, so that the test
// still describes what Agents are upgraded from once sqlite_metadata.c moves on.
#define SQL_CREATE_ALERT_HASH_V18                                                                                      \
    "CREATE TABLE alert_hash(hash_id blob PRIMARY KEY, date_updated int, alarm text, template text, "                  \
    "on_key text, class text, component text, type text, os text, hosts text, lookup text, "                           \
    "every text, units text, calc text, families text, plugin text, module text, charts text, green text, "            \
    "red text, warn text, crit text, exec text, to_key text, info text, delay text, options text, "                    \
    "repeat text, host_labels text, p_db_lookup_dimensions text, p_db_lookup_method text, p_db_lookup_options int, "   \
    "p_db_lookup_after int, p_db_lookup_before int, p_update_every int, source text, chart_labels text, "              \
    "summary text, time_group_condition INT, time_group_value DOUBLE, dims_group INT, data_source INT)"

// The definitions of alerts are stored in the columns that came later.
int sql_migration_alert_hash_unittest(void)
{
    sqlite3 *database = sqlite_unittest_open_without_dqs(
        "MIGRATION ALERT_HASH TEST", SQL_CREATE_ALERT_HASH_V18 "; PRAGMA user_version = 18");
    if (!database)
        return 1;

    int errors = 0;
    int version = perform_database_migration(database, DB_METADATA_VERSION);
    if (version != DB_METADATA_VERSION) {
        fprintf(stderr, "MIGRATION ALERT_HASH TEST: it ended at version %d\n", version);
        errors++;
    }

    static const char *columns[] = { "time_group_options", "kind" };
    for (size_t i = 0; i < _countof(columns); i++)
        if (!column_exists_in_table(database, "alert_hash", columns[i])) {
            fprintf(stderr, "MIGRATION ALERT_HASH TEST: there is no column %s\n", columns[i]);
            errors++;
        }

    sqlite3_close_v2(database);
    fprintf(stderr, "MIGRATION ALERT_HASH TEST: %s\n", errors ? "FAILED" : "passed");
    return errors ? 1 : 0;
}
