// SPDX-License-Identifier: GPL-3.0-or-later

#include "sqlite_health.h"
#include "sqlite_functions.h"
#include "sqlite_db_migration.h"
#include "sqlite_metadata.h"
#include "health/health_internals.h"
#include "health/health-trace.h"
#include "database/contexts/api_v2_contexts_alerts.h"

#define MAX_HEALTH_SQL_SIZE 2048

// The tables also have a copy of the alerts of alerts.d, for Netdata Cloud (src/crates/netdata-alerts/src/cloud.rs). Nothing
// here cares for them, but a build without them ends them as its own.
#ifdef ENABLE_PROMQL
#define SQL_NOT_OF_ALERTS_D(table) " AND " table ".kind IS NOT 1 "
#else
#define SQL_NOT_OF_ALERTS_D(table) " "
#endif

#define SQL_DELETE_MISSING_CHART_ALERT                                                                                 \
    "DELETE FROM health_log WHERE host_id = @host_id AND chart NOT IN "                                                \
    "(SELECT type||'.'||id FROM chart WHERE host_id = @host_id)" SQL_NOT_OF_ALERTS_D("health_log")

static void sql_remove_alerts_from_deleted_charts(RRDHOST *host, nd_uuid_t *host_uuid)
{
    sqlite3_stmt *res = NULL;
    int ret;

    nd_uuid_t *actual_uuid = host ? &host->host_id.uuid : host_uuid;
    if (!actual_uuid)
        return;

    if (!PREPARE_STATEMENT(db_meta, SQL_DELETE_MISSING_CHART_ALERT, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, actual_uuid, sizeof(*actual_uuid), SQLITE_STATIC));

    param = 0;
    ret = sqlite3_step_monitored(res);
    if (ret != SQLITE_DONE)
        error_report("Failed to execute command to delete missing charts from health_log");

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
}

#define SQL_HEALTH_CHECK_ALL_HOSTS "SELECT host_id, hostname FROM host"

void sql_alert_cleanup(bool cli)
{
    UNUSED(cli);

    errno_clear();
    if (sql_init_meta_database(DB_CHECK_NONE, 0)) {
        netdata_log_error("Failed to open database");
        return;
    }
    netdata_log_info("Alert cleanup running ...");

    sqlite3_stmt *res = NULL;
    if (!PREPARE_STATEMENT(db_meta, SQL_HEALTH_CHECK_ALL_HOSTS, &res)) {
        netdata_log_error("Failed to check host alerts");
        return;
    }

    int rc;
    while ((rc = sqlite3_step_monitored(res)) == SQLITE_ROW) {
        nd_uuid_t host_uuid;
        if (!sqlite3_column_uuid_copy(res, 0, host_uuid)) {
            error_report("Alert cleanup: skipping host with invalid host_id");
            continue;
        }

        char guid[UUID_STR_LEN];
        uuid_unparse_lower(host_uuid, guid);

        const char *hostname = (const char *) sqlite3_column_text(res, 1);
        netdata_log_info("Checking host %s (%s)", guid, hostname ? hostname : "unknown");
        sql_remove_alerts_from_deleted_charts(NULL, &host_uuid);
    }

    SQLITE_FINALIZE(res);

    if (rc != SQLITE_DONE)
        netdata_log_error("Failed to check host alerts");
    else
        netdata_log_info("Alert cleanup done");
}
/*
 * Store an alert config hash in the database
 */
#define SQL_STORE_ALERT_CONFIG_HASH                                                                                    \
    "INSERT OR REPLACE INTO alert_hash (hash_id, date_updated, alarm, template, "                                      \
    "on_key, class, component, type, lookup, every, units, calc, "                                                     \
    "green, red, warn, crit, exec, to_key, info, delay, options, repeat, host_labels, "                                \
    "p_db_lookup_dimensions, p_db_lookup_method, p_db_lookup_options, p_db_lookup_after, "                             \
    "p_db_lookup_before, p_update_every, source, chart_labels, summary, time_group_condition, "                        \
    "time_group_value, time_group_options, dims_group, data_source) "                                                                      \
    "VALUES (@hash_id,UNIXEPOCH(),@alarm,@template,"                                                                   \
    "@on_key,@class,@component,@type,@lookup,@every,@units,@calc,"                                                     \
    "@green,@red,@warn,@crit,@exec,@to_key,@info,@delay,@options,@repeat,@host_labels,"                                \
    "@p_db_lookup_dimensions,@p_db_lookup_method,@p_db_lookup_options,@p_db_lookup_after,"                             \
    "@p_db_lookup_before,@p_update_every,@source,@chart_labels,@summary, @time_group_condition, "                      \
    "@time_group_value, @time_group_options, @dims_group, @data_source)"

static int bind_text_or_null(sqlite3_stmt *res, int param, netdata_health_bytes_t text)
{
    if (!text.len)
        return sqlite3_bind_null(res, param);
    return sqlite3_bind_text(res, param, (const char *)text.data, (int)text.len, SQLITE_TRANSIENT);
}

// The table has the places of these names as numbers: a new one goes to the end.
static const char *const alert_comparisons[] = { "=", "!=", ">", "<", ">=", "<=" };
static const char *const alert_dimension_groups[] = { "sum", "min", "max", "average", "min2max" };
static const char *const alert_data_sources[] = { "samples", "percentages", "anomalies" };

static int number_of(const char *const *names, size_t count, netdata_health_bytes_t name)
{
    for (size_t i = 0; i < count; i++)
        if (strlen(names[i]) == name.len && memcmp(names[i], name.data, name.len) == 0)
            return (int)i;
    return 0;
}

#define NUMBER_OF(names, name) number_of(names, _countof(names), name)

// bound but not executed, so the unit test can run the same binds against a
// database of its own instead of the metadata thread's
static sqlite3_stmt *alert_config_bind(const netdata_health_definition_t *d)
{
    sqlite3_stmt *res = NULL;
    int param = 0;

    if (!PREPARE_STATEMENT(db_meta, SQL_STORE_ALERT_CONFIG_HASH, &res))
        return NULL;

    CLEAN_BUFFER *buf = buffer_create(128, NULL);
    const netdata_health_bytes_t none = { 0 };

    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, d->hash, sizeof(d->hash), SQLITE_TRANSIENT));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->is_template ? none : d->name));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->is_template ? d->name : none));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->on));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->class_));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->component));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->type));
    SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param)); // lookup
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, d->every));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->units));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->calculation));
    SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param)); // green
    SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param)); // red
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->warning));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->critical));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->exec));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->recipient));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->info));

    if (d->delay_up)
        buffer_sprintf(buf, "up %ds ", d->delay_up);

    if (d->delay_down)
        buffer_sprintf(buf, "down %ds ", d->delay_down);

    if (d->delay_multiplier)
        buffer_sprintf(buf, "multiplier %.1f ", d->delay_multiplier);

    if (d->delay_max)
        buffer_sprintf(buf, "max %ds", d->delay_max);

    // delay
    SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, buffer_tostring(buf), -1, SQLITE_TRANSIENT));

    if (d->no_clear_notification)
        SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, "no-clear-notification", -1, SQLITE_STATIC));
    else
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));

    char repeat[255];
    if (!d->has_own_repeat)
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
    else {
        snprintfz(repeat, sizeof(repeat) - 1, "warning %us critical %us", d->repeat_warning, d->repeat_critical);
        SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, repeat, -1, SQLITE_TRANSIENT));
    }

    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->host_labels));

    if (d->after) {
        SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->dimensions));
        SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->time_group));
        SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, (int) RRDR_OPTIONS_REMOVE_OVERLAPPING(d->options)));
        SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, d->after));
        SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, d->before));
    } else {
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
    }

    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, d->every));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->source));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->chart_labels));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->summary));

    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, NUMBER_OF(alert_comparisons, d->comparison)));
    SQLITE_BIND_FAIL(done, sqlite3_bind_double(res, ++param, d->operand));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->condition));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, NUMBER_OF(alert_dimension_groups, d->dimension_group)));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, NUMBER_OF(alert_data_sources, d->data_source)));

    return res;
done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    return NULL;
}

void sql_alert_store_config(const netdata_health_definition_t *d)
{
    sqlite3_stmt *stmt = alert_config_bind(d);

#ifdef NETDATA_HEALTH_TRACE
    // there is no metadata thread, and the log of a restart is loaded only for alerts that are stored here
    if(health_trace_enabled && !health_trace_has_metasync() && stmt) {
        if(sqlite3_step(stmt) != SQLITE_DONE)
            error_report("HEALTH TRACE: cannot store an alert");
        SQLITE_FINALIZE(stmt);
        return;
    }
#endif

    metadata_execute_store_statement(stmt);
}

#define SQL_COPY_HEALTH_LOG(table) "INSERT OR IGNORE INTO health_log (host_id, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context) SELECT ?1, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context from %s", table
#define SQL_COPY_HEALTH_LOG_DETAIL(table) "INSERT INTO health_log_detail (unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, host_id) SELECT unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, now_usec(1), ?1 from %s", table
#define SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID "update health_log_detail set transition_id = uuid_random() where transition_id is null"
#define SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID "update health_log_detail set health_log_id = (select health_log_id from health_log where host_id = ?1 and alarm_id = health_log_detail.alarm_id) where health_log_id is null and host_id = ?2"
#define SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID "update health_log set last_transition_id = (select transition_id from health_log_detail where health_log_id = health_log.health_log_id and alarm_id = health_log.alarm_id group by (alarm_id) having max(alarm_event_id)) where host_id = ?1"
int health_migrate_old_health_log_table(char *table) {
    if (!table)
        return 0;

    //table should contain guid. We need to
    //keep it in the new table along with it's data
    //health_log_XXXXXXXX_XXXX_XXXX_XXXX_XXXXXXXXXXXX
    if (strnlen(table, 46) != 46) {
        return 0;
    }

    char *uuid_from_table = strdupz(table + 11);
    nd_uuid_t uuid;
    if (uuid_parse_fix(uuid_from_table, uuid)) {
        freez(uuid_from_table);
        return 0;
    }
    freez(uuid_from_table);

    int rc;
    char command[MAX_HEALTH_SQL_SIZE + 1];
    sqlite3_stmt *res = NULL;
    snprintfz(command, sizeof(command) - 1, SQL_COPY_HEALTH_LOG(table));
    rc = sqlite3_prepare_v2(db_meta, command, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to copy health log, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_COPY_HEALTH_LOG, rc = %d", rc);
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //detail
    snprintfz(command, sizeof(command) - 1, SQL_COPY_HEALTH_LOG_DETAIL(table));
    rc = sqlite3_prepare_v2(db_meta, command, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to copy health log detail, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_COPY_HEALTH_LOG_DETAIL, rc = %d", rc);
        SQLITE_FINALIZE(res);
        return 0;
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //update transition ids
    rc = sqlite3_prepare_v2(db_meta, SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to update health log detail with transition ids, rc = %d", rc);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID, rc = %d", rc);
        SQLITE_FINALIZE(res);
        return 0;
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //update health_log_id
    rc = sqlite3_prepare_v2(db_meta, SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to update health log detail with health log ids, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 2, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID, rc = %d", rc);
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //update last transition id
    rc = sqlite3_prepare_v2(db_meta, SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to update health log  with last transition id, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID, rc = %d", rc);
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    return 1;
}

// ----------------------------------------------------------------------------
// unit test: an alert condition has to survive an upgrade

// the alert_hash of the release before the condition was stored as written.
// Kept verbatim rather than derived, so the test still describes the schema
// agents are actually upgrading FROM once sqlite_metadata.c moves on.
#define SQL_CREATE_ALERT_HASH_V18                                                                                      \
    "CREATE TABLE alert_hash(hash_id blob PRIMARY KEY, date_updated int, alarm text, template text, "                  \
    "on_key text, class text, component text, type text, os text, hosts text, lookup text, "                           \
    "every text, units text, calc text, families text, plugin text, module text, charts text, green text, "            \
    "red text, warn text, crit text, exec text, to_key text, info text, delay text, options text, "                    \
    "repeat text, host_labels text, p_db_lookup_dimensions text, p_db_lookup_method text, p_db_lookup_options int, "   \
    "p_db_lookup_after int, p_db_lookup_before int, p_update_every int, source text, chart_labels text, "              \
    "summary text, time_group_condition INT, time_group_value DOUBLE, dims_group INT, data_source INT)"

int sql_alert_config_unittest(void)
{
    sqlite3 *saved_db_meta = db_meta;
    int failed = 0;

    db_meta = NULL;
    if (sqlite3_open(":memory:", &db_meta) != SQLITE_OK) {
        fprintf(stderr, "FAILED [alert config persistence]: cannot open an in-memory database\n");
        if(db_meta)
            sqlite3_close(db_meta);
        db_meta = saved_db_meta;
        return 1;
    }

    fprintf(stderr, "\nStarting alert config persistence unit tests\n");
    fprintf(stderr, "===================================================\n\n");

    // an agent that has been running since before this release
    if (db_execute(db_meta, SQL_CREATE_ALERT_HASH_V18, NULL) ||
        db_execute(db_meta, "PRAGMA user_version = 18", NULL)) {
        fprintf(stderr, "FAILED [alert config persistence]: cannot build the pre-upgrade schema\n");
        failed++;
        goto cleanup;
    }

    if (perform_database_migration(db_meta, DB_METADATA_VERSION) != DB_METADATA_VERSION) {
        fprintf(stderr, "FAILED [upgrade migrates the alert_hash table]: migration did not reach version %d\n",
                DB_METADATA_VERSION);
        failed++;
        goto cleanup;
    }

    // store an alert whose condition only the expression can express
    #define TEXT(s) (netdata_health_bytes_t){ .data = (const uint8_t *)(s), .len = sizeof(s) - 1 }
    netdata_health_definition_t definition = {
        .name = TEXT("unittest"),
        .on = TEXT("chart"),
        .source = TEXT("unittest"),
        .recipient = TEXT("unittest"),
        .every = 1,
        .after = -86400,
        .time_group = TEXT("percentage-of-time"),
        .comparison = TEXT("="),
        // `==gap` compares against no number, so the legacy value stays unset -
        // which sqlite stores as NULL. Asserting a real 0 here would hide a
        // readback that turns the absence of a value into a value.
        .operand = NAN,
        .condition = TEXT("==gap"),
    };
    #undef TEXT
    nd_uuid_t hash_id;
    uuid_generate(hash_id);
    memcpy(definition.hash, hash_id, sizeof(definition.hash));

    sqlite3_stmt *res = alert_config_bind(&definition);
    if (!res || sqlite3_step_monitored(res) != SQLITE_DONE) {
        fprintf(stderr, "FAILED [a migrated database accepts an alert condition]: %s\n", sqlite3_errmsg(db_meta));
        failed++;
    }
    SQLITE_FINALIZE(res);

    // and read it back the way the alert configuration API does
    char uuid_str[UUID_STR_LEN];
    uuid_unparse_lower(hash_id, uuid_str);

    #define DEFINITION_OF(id, wb) \
        netdata_health_definition(health_bytes_of(id), (netdata_health_bytes_t){ 0 }, health_place_in(wb), health_write_text, wb)
    CLEAN_BUFFER *wb = buffer_create(0, NULL);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_MINIFY);

    if (DEFINITION_OF(uuid_str, wb) != NETDATA_HEALTH_FOUND_YES) {
        fprintf(stderr, "FAILED [the stored alert reads back]\n");
        failed++;
    }
    // the condition as it was written, and the older pair, whose value is not a number here
    else if (!strstr(buffer_tostring(wb), "\"time_group_condition\":\"=\",\"time_group_value\":null,"
                                          "\"time_group_options\":\"==gap\"")) {
        fprintf(stderr, "FAILED [the condition reads back as written]: got %s\n", buffer_tostring(wb));
        failed++;
    }

    if (DEFINITION_OF("zzz", wb) != NETDATA_HEALTH_FOUND_NO) {
        fprintf(stderr, "FAILED [a config hash ID that is not a UUID is not found]\n");
        failed++;
    }
    #undef DEFINITION_OF

cleanup:
    fprintf(stderr, "\n===================================================\n");
    fprintf(stderr, "Alert config persistence tests: %s\n\n", failed ? "FAILED" : "passed");

    sql_close_database(db_meta, "META-UNITTEST");
    db_meta = saved_db_meta;
    return failed;
}
