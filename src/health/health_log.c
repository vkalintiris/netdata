// SPDX-License-Identifier: GPL-3.0-or-later

// What the log of the alert engine in Rust (src/crates/netdata-health/src/log.rs) needs of the Agent: its logs, its database,
// and the queue for Netdata Cloud. The contract of each function is in src/crates/netdata-health/src/interface.rs.

#include "health_internals.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_metadata.h"

extern __thread bool is_health_thread;

int64_t nd_health_clock(void) {
    return now_realtime_sec();
}

uint64_t nd_health_clock_us(void) {
    return now_realtime_usec();
}

bool nd_health_agent_ends(void) {
    return exit_initiated_get() || nd_thread_signaled_to_cancel();
}

// ----------------------------------------------------------------------------
// the logs of the Agent

static ND_LOG_FIELD_PRIORITY priority_of(netdata_health_severity_t severity) {
    static const ND_LOG_FIELD_PRIORITY priorities[] = {
        [NETDATA_HEALTH_SEVERITY_DEBUG] = NDLP_DEBUG,
        [NETDATA_HEALTH_SEVERITY_INFO] = NDLP_INFO,
        [NETDATA_HEALTH_SEVERITY_NOTICE] = NDLP_NOTICE,
        [NETDATA_HEALTH_SEVERITY_WARNING] = NDLP_WARNING,
        [NETDATA_HEALTH_SEVERITY_ERROR] = NDLP_ERR,
        [NETDATA_HEALTH_SEVERITY_CRITICAL] = NDLP_CRIT,
    };
    return priorities[severity];
}

void nd_health_log(netdata_health_journal_t journal, netdata_health_severity_t severity, netdata_health_bytes_t text) {
    nd_log(journal == NETDATA_HEALTH_JOURNAL_ACCESS ? NDLS_ACCESS : NDLS_DAEMON, priority_of(severity),
           "%.*s", (int)text.len, (const char *)text.data);
}

void nd_health_log_event(const netdata_health_line_t *line) {
    CLEAN_STRING *node = health_string_of(line->node);
    CLEAN_STRING *name = health_string_of(line->name);
    CLEAN_STRING *chart_name = health_string_of(line->chart_name);
    CLEAN_STRING *context = health_string_of(line->context);
    CLEAN_STRING *class = health_string_of(line->class_);
    CLEAN_STRING *component = health_string_of(line->component);
    CLEAN_STRING *type = health_string_of(line->type);
    CLEAN_STRING *recipient = health_string_of(line->recipient);
    CLEAN_STRING *units = health_string_of(line->units);
    CLEAN_STRING *summary = health_string_of(line->summary);
    CLEAN_STRING *info = health_string_of(line->info);
    CLEAN_STRING *status = health_string_of(line->status);
    CLEAN_STRING *old_status = health_string_of(line->old_status);
    const netdata_health_only_of_health_d_t *more = &line->only_of_health_d;
    CLEAN_STRING *exec = health_string_of(more->exec);

    nd_uuid_t transition, hash;
    memcpy(transition, line->transition, sizeof(transition));
    memcpy(hash, more->hash, sizeof(hash));

    ND_LOG_STACK lgs[] = {
        ND_LOG_FIELD_UUID(NDF_MESSAGE_ID, &health_alert_transition_msgid),
        ND_LOG_FIELD_STR(NDF_NIDL_NODE, node),
        ND_LOG_FIELD_STR(NDF_NIDL_INSTANCE, chart_name),
        ND_LOG_FIELD_STR(NDF_NIDL_CONTEXT, context),
        ND_LOG_FIELD_U64(NDF_ALERT_ID, line->alert),
        ND_LOG_FIELD_UUID(NDF_ALERT_TRANSITION_ID, &transition),
        ND_LOG_FIELD_STR(NDF_ALERT_NAME, name),
        ND_LOG_FIELD_STR(NDF_ALERT_CLASS, class),
        ND_LOG_FIELD_STR(NDF_ALERT_COMPONENT, component),
        ND_LOG_FIELD_STR(NDF_ALERT_TYPE, type),
        ND_LOG_FIELD_STR(NDF_ALERT_RECIPIENT, recipient),
        ND_LOG_FIELD_STR(NDF_ALERT_UNITS, units),
        ND_LOG_FIELD_STR(NDF_ALERT_SUMMARY, summary),
        ND_LOG_FIELD_STR(NDF_ALERT_INFO, info),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE, line->value),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE_OLD, line->old_value),
        ND_LOG_FIELD_STR(NDF_ALERT_STATUS, status),
        ND_LOG_FIELD_STR(NDF_ALERT_STATUS_OLD, old_status),
        ND_LOG_FIELD_I64(NDF_ALERT_DURATION, line->duration),
        // a number is written whatever it is, so without the rest the list ends here
        line->is_of_health_d ? ND_LOG_FIELD_U64(NDF_ALERT_UNIQUE_ID, more->number) : ND_LOG_FIELD_END(),
        ND_LOG_FIELD_U64(NDF_ALERT_EVENT_ID, more->event),
        ND_LOG_FIELD_UUID(NDF_ALERT_CONFIG_HASH, &hash),
        ND_LOG_FIELD_STR(NDF_ALERT_EXEC, exec),
        ND_LOG_FIELD_STR(NDF_ALERT_SOURCE, exec),
        ND_LOG_FIELD_I64(NDF_RESPONSE_CODE, more->exit_code),
        ND_LOG_FIELD_U64(NDF_ALERT_NOTIFICATION_REALTIME_USEC, more->due * USEC_PER_SEC),
        ND_LOG_FIELD_END(),
    };
    ND_LOG_STACK_PUSH(lgs);

    errno_clear();
    nd_log(NDLS_HEALTH, priority_of(line->severity), "%.*s", (int)line->text.len, (const char *)line->text.data);
}

// ----------------------------------------------------------------------------
// SQL

#ifdef ENABLE_UNITTESTS
// called before each statement
void (*health_sql_test_hook)(const char *sql) = NULL;
#endif

static int bind_cell(sqlite3_stmt *res, int param, const netdata_health_cell_t *cell) {
    switch(cell->kind) {
        case NETDATA_HEALTH_CELL_KIND_NUMBER:
            return sqlite3_bind_int64(res, param, cell->number);

        case NETDATA_HEALTH_CELL_KIND_REAL:
            return sqlite3_bind_double(res, param, cell->real);

        case NETDATA_HEALTH_CELL_KIND_TEXT:
            return sqlite3_bind_text(res, param, (const char *)cell->text.data, (int)cell->text.len, SQLITE_STATIC);

        case NETDATA_HEALTH_CELL_KIND_BYTES:
            return sqlite3_bind_blob(res, param, cell->text.data, (int)cell->text.len, SQLITE_STATIC);

        case NETDATA_HEALTH_CELL_KIND_NULL:
            break;
    }
    return sqlite3_bind_null(res, param);
}

// A column of numbers can have a text, and SQLite takes the number at its start.
static void read_number_in_text(sqlite3_stmt *res, int column, netdata_health_cell_t *cell) {
    // most texts have none: do not have SQLite look at each
    if(cell->text.len && cell->text.data[0] <= '9') {
        cell->number = sqlite3_column_int64(res, column);
        cell->real = sqlite3_column_double(res, column);
    }
}

static netdata_health_cell_t column_cell(sqlite3_stmt *res, int column) {
    netdata_health_cell_t cell = { .kind = NETDATA_HEALTH_CELL_KIND_NULL };
    switch(sqlite3_column_type(res, column)) {
        case SQLITE_INTEGER:
            cell.kind = NETDATA_HEALTH_CELL_KIND_NUMBER;
            cell.number = sqlite3_column_int64(res, column);
            break;

        case SQLITE_FLOAT:
            cell.kind = NETDATA_HEALTH_CELL_KIND_REAL;
            cell.real = sqlite3_column_double(res, column);
            break;

        case SQLITE_TEXT:
            cell.kind = NETDATA_HEALTH_CELL_KIND_TEXT;
            cell.text.data = sqlite3_column_text(res, column);
            cell.text.len = (size_t)sqlite3_column_bytes(res, column);
            read_number_in_text(res, column, &cell);
            break;

        case SQLITE_BLOB:
            cell.kind = NETDATA_HEALTH_CELL_KIND_BYTES;
            cell.text.data = sqlite3_column_blob(res, column);
            cell.text.len = (size_t)sqlite3_column_bytes(res, column);
            read_number_in_text(res, column, &cell);
            break;

        default:
            break;
    }
    return cell;
}

netdata_health_sql_end_t health_sql_failed(sqlite3 *db, int rc) {
    // a disk that is full would fill the log with one line for each run of the rules
    nd_log_limit_static_global_var(erl, 60, 0);
    nd_log_limit(&erl, NDLS_DAEMON, NDLP_ERR, "ALERT RULES: %s: %s: %s", db == db_meta ? "the copy for Cloud" : "alerts.db",
                 sqlite3_errstr(rc), db ? sqlite3_errmsg(db) : "");
    return rc == SQLITE_CORRUPT || rc == SQLITE_NOTADB ? NETDATA_HEALTH_SQL_END_DAMAGED : NETDATA_HEALTH_SQL_END_FAILED;
}

static netdata_health_sql_end_t run_statement(
    void *connection, sqlite3_stmt *res, const char *sql, const netdata_health_cell_t *values, size_t count,
    netdata_health_row_visitor_t visit, netdata_health_is_over_t is_over, void *context) {
    for(size_t i = 0; i < count; i++) {
        int rc = bind_cell(res, (int)i + 1, &values[i]);
        if(rc != SQLITE_OK) {
            if(connection)
                return health_sql_failed(connection, rc);
            nd_log(NDLS_DAEMON, NDLP_ERR, "HEALTH: Failed to bind parameter %zu, rc = %d, in %s", i + 1, rc, sql);
            return NETDATA_HEALTH_SQL_END_FAILED;
        }
    }

    int rc;
    bool wants_more = true;
    if(is_over)
        sqlite_ask_while_running(is_over, context);
    while((rc = sqlite3_step_monitored(res)) == SQLITE_ROW) {
        netdata_health_cell_t cells[NETDATA_HEALTH_MOST_COLUMNS];
        int columns = sqlite3_column_count(res);
        fatal_assert(columns <= (int)_countof(cells));
        for(int c = 0; c < columns; c++)
            cells[c] = column_cell(res, c);
        wants_more = visit(context, cells, (size_t)columns);
        if(!wants_more)
            break;
    }
    if(is_over)
        sqlite_ask_while_running(NULL, NULL);

    if(!wants_more || rc == SQLITE_DONE || (is_over && rc == SQLITE_INTERRUPT))
        return NETDATA_HEALTH_SQL_END_DONE;
    if(connection)
        return health_sql_failed(connection, rc);
    error_report("HEALTH: Failed to execute, rc = %d, %s", rc, sql);
    return NETDATA_HEALTH_SQL_END_FAILED;
}

netdata_health_sql_end_t nd_health_sql(
    void *connection, netdata_health_bytes_t statement, size_t number, void **place, const netdata_health_cell_t *values,
    size_t count, netdata_health_row_visitor_t visit, netdata_health_is_over_t is_over, void *context) {
    static __thread sqlite3_stmt *kept[NETDATA_HEALTH_MOST_KEPT_STATEMENTS] = { 0 };

    if(!connection && (!REQUIRE_HEALTH_DB_OPEN() || !db_meta))
        return NETDATA_HEALTH_SQL_END_FAILED;

    CLEAN_CHAR_P *sql = strndupz((const char *)statement.data, statement.len);

#ifdef ENABLE_UNITTESTS
    void (*hook)(const char *) = __atomic_load_n(&health_sql_test_hook, __ATOMIC_ACQUIRE);
    if(unlikely(hook))
        hook(sql);
#endif

    bool is_kept = is_health_thread && number;
    sqlite3_stmt *res = place ? *place : NULL;
    if(!res && connection) {
        int rc = simple_prepare_statement(connection, sql, &res);
        if(rc != SQLITE_OK)
            return health_sql_failed(connection, rc);
    }
    else if(!res && !SQLITE_ACQUIRE_STATEMENT(is_kept, db_meta, sql, &kept[number], &res))
        return NETDATA_HEALTH_SQL_END_FAILED;

    // people are told about a row right after it is written, so it has to stay; METASYNC's transaction is on this connection alone
    bool writes = sqlite3_db_handle(res) == db_meta && !sqlite3_stmt_readonly(res);
    if(writes)
        metadata_write_apart_begin();
    netdata_health_sql_end_t end = run_statement(connection, res, sql, values, count, visit, is_over, context);
    if(writes)
        metadata_write_apart_end();

    if(place) {
        SQLITE_RESET(res);
        *place = res;
    }
    else
        SQLITE_RELEASE_STATEMENT(is_kept, res);
    return end;
}

void nd_health_end_sql(void *prepared) {
    sqlite3_stmt *res = prepared;
    SQLITE_FINALIZE(res);
}

netdata_health_saves_t nd_health_saves(void) {
    if(metadata_is_running())
        return NETDATA_HEALTH_SAVES_LATER;

    return is_health_thread && service_running(SERVICE_HEALTH) ? NETDATA_HEALTH_SAVES_NOW : NETDATA_HEALTH_SAVES_NEVER;
}

netdata_health_pin_t nd_health_pin(const uint8_t (*id)[16], netdata_health_id_of_t whose, netdata_health_pinned_t *pinned) {
    nd_uuid_t uuid;
    memcpy(uuid, id, sizeof(uuid));
    netdata_health_pin_t pin = NETDATA_HEALTH_PIN_NOWHERE;

    // by the id, since a child may write its GUID in another way than we do
    RRDHOST *host;
    rrd_rdlock();
    rrdhost_foreach_read(host) {
        if(!uuid_eq(whose == NETDATA_HEALTH_ID_OF_CLOUD ? host->node_id.uuid : host->host_id.uuid, uuid))
            continue;

        if(rrdhost_pin_try(host)) {
            *pinned = (netdata_health_pinned_t){ .host = host, .engine = host->health_engine };
            pin = NETDATA_HEALTH_PIN_KEPT;
            break;
        }
        pin = NETDATA_HEALTH_PIN_BUSY;
    }
    rrd_rdunlock();
    return pin;
}

void nd_health_unpin(RRDHOST *host) {
    rrdhost_pin_release(host);
}
