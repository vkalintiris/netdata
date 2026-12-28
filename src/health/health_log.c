// SPDX-License-Identifier: GPL-3.0-or-later

// What the log of the alert engine in Rust (src/crates/netdata-health/src/log.rs) needs of the Agent: its logs, its database,
// and the queue for Netdata Cloud. The contract of each function is in src/crates/netdata-health/src/interface.rs.

#include "health_internals.h"
#include "health-trace.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_health.h"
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

static void log_transition(STRING *hostname, const netdata_health_entry_t *entry) {
    CLEAN_STRING *name = health_string_of(entry->name);
    CLEAN_STRING *chart = health_string_of(entry->chart);
    CLEAN_STRING *chart_name = health_string_of(entry->chart_name);
    CLEAN_STRING *context = health_string_of(entry->context);
    CLEAN_STRING *class = health_string_of(entry->class_);
    CLEAN_STRING *component = health_string_of(entry->component);
    CLEAN_STRING *type = health_string_of(entry->type);
    CLEAN_STRING *exec = health_string_of(entry->exec);
    CLEAN_STRING *recipient = health_string_of(entry->recipient);
    CLEAN_STRING *units = health_string_of(entry->units);
    CLEAN_STRING *summary = health_string_of(entry->summary);
    CLEAN_STRING *info = health_string_of(entry->info);

    nd_uuid_t hash, transition;
    memcpy(hash, entry->hash, sizeof(hash));
    memcpy(transition, entry->transition, sizeof(transition));

    ND_LOG_STACK lgs[] = {
        ND_LOG_FIELD_UUID(NDF_MESSAGE_ID, &health_alert_transition_msgid),
        ND_LOG_FIELD_STR(NDF_NIDL_NODE, hostname),
        ND_LOG_FIELD_STR(NDF_NIDL_INSTANCE, chart_name),
        ND_LOG_FIELD_STR(NDF_NIDL_CONTEXT, context),
        ND_LOG_FIELD_U64(NDF_ALERT_ID, entry->alert),
        ND_LOG_FIELD_U64(NDF_ALERT_UNIQUE_ID, entry->number),
        ND_LOG_FIELD_U64(NDF_ALERT_EVENT_ID, entry->event),
        ND_LOG_FIELD_UUID(NDF_ALERT_CONFIG_HASH, &hash),
        ND_LOG_FIELD_UUID(NDF_ALERT_TRANSITION_ID, &transition),
        ND_LOG_FIELD_STR(NDF_ALERT_NAME, name),
        ND_LOG_FIELD_STR(NDF_ALERT_CLASS, class),
        ND_LOG_FIELD_STR(NDF_ALERT_COMPONENT, component),
        ND_LOG_FIELD_STR(NDF_ALERT_TYPE, type),
        ND_LOG_FIELD_STR(NDF_ALERT_EXEC, exec),
        ND_LOG_FIELD_STR(NDF_ALERT_RECIPIENT, recipient),
        ND_LOG_FIELD_STR(NDF_ALERT_SOURCE, exec),
        ND_LOG_FIELD_STR(NDF_ALERT_UNITS, units),
        ND_LOG_FIELD_STR(NDF_ALERT_SUMMARY, summary),
        ND_LOG_FIELD_STR(NDF_ALERT_INFO, info),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE, entry->value),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE_OLD, entry->old_value),
        ND_LOG_FIELD_TXT(NDF_ALERT_STATUS, rrdcalc_status2string(entry->status)),
        ND_LOG_FIELD_TXT(NDF_ALERT_STATUS_OLD, rrdcalc_status2string(entry->old_status)),
        ND_LOG_FIELD_I64(NDF_ALERT_DURATION, entry->duration),
        ND_LOG_FIELD_I64(NDF_RESPONSE_CODE, entry->exit_code),
        ND_LOG_FIELD_U64(NDF_ALERT_NOTIFICATION_REALTIME_USEC, entry->due * USEC_PER_SEC),
        ND_LOG_FIELD_END(),
    };
    ND_LOG_STACK_PUSH(lgs);

    errno_clear();

    ND_LOG_FIELD_PRIORITY priority = NDLP_INFO;
    const char *emoji = "🌀";
    const char *transitioned = (entry->old_status < entry->status) ? "raised" : "lowered";

    switch(entry->status) {
        case RRDCALC_STATUS_UNDEFINED:
            emoji = "❓";
            if(entry->old_status >= RRDCALC_STATUS_CLEAR)
                priority = NDLP_NOTICE;
            else
                priority = NDLP_DEBUG;
            break;

        default:
        case RRDCALC_STATUS_UNINITIALIZED:
            emoji = "⏳";
            priority = NDLP_DEBUG;
            break;

        case RRDCALC_STATUS_REMOVED:
            emoji = "🚫";
            priority = NDLP_DEBUG;
            break;

        case RRDCALC_STATUS_CLEAR:
            if(entry->old_status == RRDCALC_STATUS_UNINITIALIZED) {
                emoji = "💚";
                priority = NDLP_DEBUG;
            }
            else if(entry->old_status <= RRDCALC_STATUS_CLEAR) {
                emoji = "✅";
                priority = NDLP_INFO;
            }
            else {
                emoji = "💚";
                priority = NDLP_NOTICE;
            }
            break;

        case RRDCALC_STATUS_WARNING:
            if(entry->old_status <= RRDCALC_STATUS_WARNING) {
                emoji = "⚠️";
                priority = NDLP_WARNING;
            }
            else {
                emoji = "🔶";
                priority = NDLP_INFO;
            }
            break;

        case RRDCALC_STATUS_CRITICAL:
            emoji = "🔴";
            priority = NDLP_CRIT;
            break;
    }

    netdata_logger(NDLS_HEALTH, priority, __FILE__, __FUNCTION__, __LINE__,
                   "ALERT '%s' of '%s' on node '%s', %s from %s to %s.\n"
                   "%s %s on %s.\n"
                   "%s:%s:%s value got from %f %s, to %f %s.",
                   string2str(name), string2str(chart), string2str(hostname),
                   transitioned, rrdcalc_status2string(entry->old_status), rrdcalc_status2string(entry->status),
                   emoji, string2str(info), string2str(hostname),
                   string2str(hostname), string2str(chart), string2str(name),
                   entry->old_value, string2str(units),
                   entry->value, string2str(units));
}

void nd_health_tell(RRDHOST *host, netdata_health_event_kind_t kind, const netdata_health_entry_t *entry) {
    // the thread that makes or deletes a chart has no such jobs
    bool in_pass = kind != NETDATA_HEALTH_EVENT_KIND_OUTSIDE;
    if(in_pass)
        worker_is_busy(NETDATA_HEALTH_JOB_ENTRY);

    HEALTH_TRACE(entry(entry));
    // a child that connects again can change its name meanwhile
    RRDHOST_IDENTITY identity = rrdhost_identity_acquire(host);
    log_transition(identity.hostname, entry);

    if(kind == NETDATA_HEALTH_EVENT_KIND_IN_PASS) {
        CLEAN_STRING *name = health_string_of(entry->name), *chart = health_string_of(entry->chart);
        CLEAN_STRING *units = health_string_of(entry->units);
        char value[HEALTH_VALUE_SIZE];
        nd_log(NDLS_DAEMON, NDLP_DEBUG,
               "[%s]: Alert event for [%s.%s], value [%s], status [%s].",
               string2str(identity.hostname), string2str(chart), string2str(name),
               format_value_and_unit(value, sizeof(value) - 1, entry->value, string2str(units), -1),
               rrdcalc_status2string(entry->status));
    }
    rrdhost_identity_release(&identity);

    if(in_pass)
        worker_is_busy(NETDATA_HEALTH_JOB_EVALUATION);
}

// ----------------------------------------------------------------------------
// the database of the Agent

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

static bool run_statement(sqlite3_stmt *res, const char *sql, const netdata_health_cell_t *values, size_t count,
                          netdata_health_row_visitor_t visit, netdata_health_is_over_t is_over, void *context) {
    for(size_t i = 0; i < count; i++) {
        int rc = bind_cell(res, (int)i + 1, &values[i]);
        if(rc != SQLITE_OK) {
            nd_log(NDLS_DAEMON, NDLP_ERR, "HEALTH: Failed to bind parameter %zu, rc = %d, in %s", i + 1, rc, sql);
            return false;
        }
    }

    int rc;
    bool wants_more = true;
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
    sqlite_ask_while_running(NULL, NULL);

    bool ok = !wants_more || rc == SQLITE_DONE || (is_over && rc == SQLITE_INTERRUPT);
    if(!ok)
        error_report("HEALTH: Failed to execute, rc = %d, %s", rc, sql);
    return ok;
}

bool nd_health_sql(netdata_health_bytes_t statement, size_t number, void **place, const netdata_health_cell_t *values, size_t count,
                   netdata_health_row_visitor_t visit, netdata_health_is_over_t is_over, void *context) {
    static __thread sqlite3_stmt *kept[NETDATA_HEALTH_MOST_KEPT_STATEMENTS] = { 0 };

    if(!REQUIRE_HEALTH_DB_OPEN() || !db_meta)
        return false;

    CLEAN_CHAR_P *sql = strndupz((const char *)statement.data, statement.len);

#ifdef ENABLE_UNITTESTS
    void (*hook)(const char *) = __atomic_load_n(&health_sql_test_hook, __ATOMIC_ACQUIRE);
    if(unlikely(hook))
        hook(sql);
#endif

    bool is_kept = is_health_thread && number;
    sqlite3_stmt *res = place ? *place : NULL;
    if(!res && !SQLITE_ACQUIRE_STATEMENT(is_kept, db_meta, sql, &kept[number], &res))
        return false;

    bool ok = run_statement(res, sql, values, count, visit, is_over, context);
    if(place) {
        SQLITE_RESET(res);
        *place = res;
    }
    else
        SQLITE_RELEASE_STATEMENT(is_kept, res);
    return ok;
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
