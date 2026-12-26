// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert rules. The contract of each function that Rust calls (nd_alerts_*) is in
// src/crates/netdata-alerts/src/interface.rs.

#include "alert-rules.h"
#include "health_internals.h"
#include "health-trace.h"
#include "netdata-alerts.h"
#include "database/sqlite/sqlite_functions.h"
#include "streaming/stream-control.h"
#include "web/api/promql/api.h"
#include "web/api/promql/operations.h"

#define WORKER_ALERT_RULES_RUN 0

// A computer slept when its clock went on by so much more than its uptime.
#define SLEPT_UT (10 * USEC_PER_SEC)

// In milliseconds. Another thread that loads the files sets it to 0.
static int64_t next_run_ms = 0;

// Only the thread of the rules uses it. 0: they run.
static usec_t paused_until_ut = 0;

static netdata_alerts_bytes_t bytes_of(const char *text) {
    return (netdata_alerts_bytes_t){ .data = (const uint8_t *)text, .len = text ? strlen(text) : 0 };
}

// free with freez()
static char *text_of(netdata_alerts_bytes_t text) {
    return text.len ? strndupz((const char *)text.data, text.len) : strdupz("");
}

// ----------------------------------------------------------------------------
// what Rust asks

// NULL when there is no such node, else release it with rrdhost_pin_release()
static RRDHOST *pin_node(netdata_alerts_bytes_t guid) {
    char text[UUID_STR_LEN] = "";
    if(guid.len >= sizeof(text))
        return NULL;
    memcpy(text, guid.data, guid.len);

    rrd_rdlock();
    RRDHOST *host = rrdhost_find_by_guid(text);
    if(host && !rrdhost_pin_try(host))
        host = NULL;
    rrd_rdunlock();
    return host;
}

bool nd_alerts_is_taken(netdata_alerts_bytes_t name) {
    CLEAN_CHAR_P *text = text_of(name);
    if(health_globals.config.enabled_alerts && !simple_pattern_matches(health_globals.config.enabled_alerts, text))
        return false;

    const DICTIONARY_ITEM *item = dictionary_get_and_acquire_item(health_globals.prototypes.dict, text);
    if(!item)
        return false;

    RRD_ALERT_PROTOTYPE *ap = dictionary_acquired_item_value(item);
    rw_spinlock_read_lock(&ap->_internal.rw_spinlock);
    bool taken = ap->_internal.enabled;
    rw_spinlock_read_unlock(&ap->_internal.rw_spinlock);
    dictionary_acquired_item_release(health_globals.prototypes.dict, item);
    return taken;
}

netdata_alerts_chart_t nd_alerts_chart(netdata_alerts_bytes_t node, netdata_alerts_bytes_t chart) {
    netdata_alerts_chart_t found = { 0 };
    RRDHOST *host = pin_node(node);
    if(!host)
        return found;

    CLEAN_CHAR_P *id = text_of(chart);
    RRDSET_ACQUIRED *rsa = rrdset_find_and_acquire(host, id, true);
    if(rsa) {
        RRDSET *st = rrdset_acquired_to_rrdset(rsa);
        found = (netdata_alerts_chart_t){
            .exists = true,
            .is_obsolete = rrdset_flag_check(st, RRDSET_FLAG_OBSOLETE),
            .every_ms = (int64_t)st->update_every * MSEC_PER_SEC,
            .last_ms = (int64_t)st->last_collected_time.tv_sec * MSEC_PER_SEC,
        };
        rrdset_acquired_release(rsa);
    }
    rrdhost_pin_release(host);
    return found;
}

// ----------------------------------------------------------------------------
// what Rust tells

void nd_alerts_problem(netdata_alerts_bytes_t text) {
    CLEAN_CHAR_P *line = text_of(text);
    HEALTH_TRACE(rule_problem(line));
    nd_log(NDLS_DAEMON, NDLP_ERR, "ALERT RULES: %s", line);
}

static RRDCALC_STATUS status_of(netdata_alerts_level_t level) {
    switch(level) {
        case NETDATA_ALERTS_LEVEL_WARNING:
            return RRDCALC_STATUS_WARNING;
        case NETDATA_ALERTS_LEVEL_CRITICAL:
            return RRDCALC_STATUS_CRITICAL;
        default:
            return RRDCALC_STATUS_CLEAR;
    }
}

static const char *because(netdata_alerts_reason_t reason) {
    switch(reason) {
        case NETDATA_ALERTS_REASON_NO_DATA:
            return ", because its data is missing";
        case NETDATA_ALERTS_REASON_RULE_CHANGED:
            return ", because its rule was changed";
        case NETDATA_ALERTS_REASON_LIMIT:
            return ", because its rule has more alerts than its limit";
        case NETDATA_ALERTS_REASON_REMOVED:
            return ", because what it watched is gone";
        default:
            return "";
    }
}

void nd_alerts_changed(const netdata_alerts_transition_t *t) {
    HEALTH_TRACE(rule_transition(t, because(t->reason)));

    CLEAN_CHAR_P *name = text_of(t->name), *context = text_of(t->context), *chart_name = text_of(t->chart_name),
                 *unit = text_of(t->unit), *summary = text_of(t->summary), *info = text_of(t->info),
                 *recipient = text_of(t->recipient), *classification = text_of(t->class_),
                 *component = text_of(t->component), *type = text_of(t->type);
    RRDCALC_STATUS from = status_of(t->from), to = status_of(t->to);

    RRDHOST *host = pin_node(t->node);
    CLEAN_CHAR_P *node = host ? strdupz(rrdhost_hostname(host)) : text_of(t->node);
    if(host)
        rrdhost_pin_release(host);

    ND_LOG_STACK lgs[] = {
        ND_LOG_FIELD_UUID(NDF_MESSAGE_ID, &health_alert_transition_msgid),
        ND_LOG_FIELD_TXT(NDF_NIDL_NODE, node),
        ND_LOG_FIELD_TXT(NDF_NIDL_INSTANCE, chart_name),
        ND_LOG_FIELD_TXT(NDF_NIDL_CONTEXT, context),
        ND_LOG_FIELD_U64(NDF_ALERT_ID, t->alert),
        ND_LOG_FIELD_UUID(NDF_ALERT_TRANSITION_ID, (const nd_uuid_t *)&t->uuid),
        ND_LOG_FIELD_TXT(NDF_ALERT_NAME, name),
        ND_LOG_FIELD_TXT(NDF_ALERT_CLASS, classification),
        ND_LOG_FIELD_TXT(NDF_ALERT_COMPONENT, component),
        ND_LOG_FIELD_TXT(NDF_ALERT_TYPE, type),
        ND_LOG_FIELD_TXT(NDF_ALERT_RECIPIENT, recipient),
        ND_LOG_FIELD_TXT(NDF_ALERT_UNITS, unit),
        ND_LOG_FIELD_TXT(NDF_ALERT_SUMMARY, summary),
        ND_LOG_FIELD_TXT(NDF_ALERT_INFO, info),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE, t->value),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE_OLD, t->old_value),
        ND_LOG_FIELD_TXT(NDF_ALERT_STATUS, rrdcalc_status2string(to)),
        ND_LOG_FIELD_TXT(NDF_ALERT_STATUS_OLD, rrdcalc_status2string(from)),
        ND_LOG_FIELD_I64(NDF_ALERT_DURATION, t->duration_ms / (int64_t)MSEC_PER_SEC),
        ND_LOG_FIELD_END(),
    };
    ND_LOG_STACK_PUSH(lgs);

    ND_LOG_FIELD_PRIORITY priority = to == RRDCALC_STATUS_CRITICAL                   ? NDLP_CRIT
                                     : to == RRDCALC_STATUS_WARNING && from < to     ? NDLP_WARNING
                                     : to == RRDCALC_STATUS_WARNING                  ? NDLP_INFO
                                                                                     : NDLP_NOTICE;
    errno_clear();
    nd_log(NDLS_HEALTH, priority, "ALERT '%s' of '%s' on node '%s', %s from %s to %s%s.\n%s",
           name, chart_name, node, from < to ? "raised" : "lowered", rrdcalc_status2string(from),
           rrdcalc_status2string(to), because(t->reason), summary);
}

// ----------------------------------------------------------------------------
// the database

// Rust calls these functions with its lock, so one thread at a time uses it.
static sqlite3 *alerts_db = NULL;

static void db_filename(char *filename, size_t size, const char *end) {
    snprintfz(filename, size - 1, "%s/alerts.db%s", netdata_configured_cache_dir, end);
}

static netdata_alerts_db_result_t db_result(int rc) {
    if(rc == SQLITE_OK || rc == SQLITE_DONE)
        return NETDATA_ALERTS_DB_RESULT_DONE;

    nd_log_limit_static_global_var(erl, 60, 0);
    nd_log_limit(&erl, NDLS_DAEMON, NDLP_ERR, "ALERT RULES: alerts.db: %s: %s", sqlite3_errstr(rc),
                 alerts_db ? sqlite3_errmsg(alerts_db) : "");
    return rc == SQLITE_CORRUPT || rc == SQLITE_NOTADB ? NETDATA_ALERTS_DB_RESULT_DAMAGED : NETDATA_ALERTS_DB_RESULT_FAILED;
}

netdata_alerts_db_result_t nd_alerts_db_open(bool create) {
    char filename[FILENAME_MAX + 1];
    db_filename(filename, sizeof(filename), "");
    if(!create && access(filename, F_OK) != 0 && errno == ENOENT)
        return NETDATA_ALERTS_DB_RESULT_MISSING;

    int rc = sqlite3_open(filename, &alerts_db);
    if(rc == SQLITE_OK && configure_sqlite_database(alerts_db, 1, "alert_rules") != 0)
        rc = sqlite3_errcode(alerts_db) == SQLITE_OK ? SQLITE_ERROR : sqlite3_errcode(alerts_db);
    // a power cut must not take back what was told
    if(rc == SQLITE_OK)
        rc = sqlite3_exec(alerts_db, "PRAGMA synchronous=FULL", NULL, NULL, NULL);

    netdata_alerts_db_result_t result = db_result(rc);
    if(result != NETDATA_ALERTS_DB_RESULT_DONE)
        nd_alerts_db_close(false);
    return result;
}

void nd_alerts_db_close(bool set_aside) {
    // what is not committed is lost with the connection
    sqlite3_close_v2(alerts_db);
    alerts_db = NULL;
    if(!set_aside)
        return;

    static const char *ends[] = { "", "-wal", "-shm" };
    for(size_t i = 0; i < _countof(ends); i++) {
        char from[FILENAME_MAX + 1], to[FILENAME_MAX + 1], end[20];
        db_filename(from, sizeof(from), ends[i]);
        snprintfz(end, sizeof(end) - 1, ".bad%s", ends[i]);
        db_filename(to, sizeof(to), end);
        (void)unlink(to);
        if(rename(from, to) != 0 && errno != ENOENT)
            nd_log(NDLS_DAEMON, NDLP_ERR, "ALERT RULES: cannot rename %s to %s", from, to);
    }
}

static int bind_cell(sqlite3_stmt *res, int position, const netdata_alerts_cell_t *cell) {
    if(cell->is_text)
        return sqlite3_bind_text(res, position, (const char *)cell->text.data, (int)cell->text.len, SQLITE_STATIC);
    return sqlite3_bind_int64(res, position, cell->number);
}

netdata_alerts_db_result_t nd_alerts_db_run(netdata_alerts_bytes_t sql, const netdata_alerts_cell_t *cells, size_t columns,
                                            size_t rows, netdata_alerts_row_visitor_t visit, void *context) {
    CLEAN_CHAR_P *text = text_of(sql);
    sqlite3_stmt *res = NULL;
    int rc = simple_prepare_statement(alerts_db, text, &res);
    if(rc != SQLITE_OK)
        return db_result(rc);

    size_t row = 0;
    do {
        for(size_t i = 0; i < columns && rc == SQLITE_OK; i++)
            rc = bind_cell(res, (int)i + 1, &cells[row * columns + i]);
        if(rc != SQLITE_OK)
            break;

        while((rc = sqlite3_step_monitored(res)) == SQLITE_ROW) {
            netdata_alerts_cell_t answer[8] = { 0 };
            int count = MIN(sqlite3_column_count(res), (int)_countof(answer));
            for(int i = 0; i < count; i++) {
                answer[i].is_text = sqlite3_column_type(res, i) == SQLITE_TEXT;
                if(answer[i].is_text) {
                    answer[i].text.data = sqlite3_column_text(res, i);
                    answer[i].text.len = (size_t)sqlite3_column_bytes(res, i);
                }
                else
                    answer[i].number = sqlite3_column_int64(res, i);
            }
            visit(context, answer);
        }
        if(rc == SQLITE_DONE)
            rc = sqlite3_reset(res);
    } while(rc == SQLITE_OK && ++row < rows);

    netdata_alerts_db_result_t result = db_result(rc);
    SQLITE_FINALIZE(res);
    return result;
}

// ----------------------------------------------------------------------------
// runs

struct nodes {
    size_t used, size;
    netdata_alerts_node_t *node;
};

static void add_node(struct nodes *nodes, RRDHOST *host, time_t now) {
    rrdhost_receiver_lock(host);
    time_t connected = host->stream.rcv.status.last_connected;
    rrdhost_receiver_unlock(host);

    bool online = rrdhost_flag_check(host, RRDHOST_FLAG_COLLECTOR_ONLINE) &&
                  !rrdhost_flag_check(host, RRDHOST_FLAG_ORPHAN) &&
                  rrdhost_ingestion_status(host) == RRDHOST_INGEST_STATUS_ONLINE;

    if(nodes->used == nodes->size) {
        nodes->size = nodes->size ? nodes->size * 2 : 16;
        nodes->node = reallocz(nodes->node, nodes->size * sizeof(*nodes->node));
    }
    nodes->node[nodes->used++] = (netdata_alerts_node_t){
        .guid = bytes_of(strdupz(host->machine_guid)),
        .name = bytes_of(strdupz(rrdhost_hostname(host))),
        .has_health = host->health.enabled,
        .runs = online && host->health.enabled && host->health.delay_up_to <= now &&
                __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) == RRD_CONTEXT_LOAD_COMPLETE,
        .is_online = online,
        .online_since_ms = (int64_t)(rrdhost_is_local(host) ? netdata_start_time : connected) * MSEC_PER_SEC,
    };
}

static struct nodes read_nodes(time_t now) {
    struct nodes nodes = { 0 };
    add_node(&nodes, localhost, now);

    RRDHOST *host;
    dfe_start_reentrant(rrdhost_root_index, host) {
        if(host == localhost)
            continue;

        // as in health_event_loop(): the index does not keep the memory of a host
        RRDHOST *pinned = pin_node(bytes_of(host_dfe.name));
        if(!pinned)
            continue;
        add_node(&nodes, pinned, now);
        rrdhost_pin_release(pinned);
    }
    dfe_done(host);
    return nodes;
}

static void free_nodes(struct nodes *nodes) {
    for(size_t i = 0; i < nodes->used; i++) {
        freez((void *)nodes->node[i].guid.data);
        freez((void *)nodes->node[i].name.data);
    }
    freez(nodes->node);
}

void alert_rules_load(void) {
    if(!health_plugin_enabled())
        return;

    char user[FILENAME_MAX + 1], stock[FILENAME_MAX + 1];
    snprintfz(user, FILENAME_MAX, "%s/alerts.d", netdata_configured_user_config_dir);
    snprintfz(stock, FILENAME_MAX, "%s/alerts.d", netdata_configured_stock_config_dir);
    netdata_alerts_options_t options = {
        .user = bytes_of(inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "alerts config", user)),
        .retention_ms = (int64_t)health_globals.config.health_log_retention_s * MSEC_PER_SEC,
        // The numbers of the alerts of health.d start at the clock, those of these alerts far from there.
        .first_number = (1U << 31) | (os_random32() >> 2),
    };
    const char *stock_directory =
        inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock alerts config", stock);
    if(health_globals.config.stock_enabled)
        options.stock = bytes_of(stock_directory);

    netdata_alerts_load(&options, promql_settings());
    __atomic_store_n(&next_run_ms, 0, __ATOMIC_RELEASE);
}

void alert_rules_pause(void) {
    paused_until_ut = now_realtime_usec() +
                      health_globals.config.postpone_alarms_during_hibernation_for_seconds * USEC_PER_SEC;
}

void alert_rules_tick(void) {
    static usec_t last_ut = 0, last_monotonic_ut = 0;

    usec_t now_ut = now_realtime_usec(), monotonic_ut = now_monotonic_usec();
    if(now_ut < last_ut)
        __atomic_store_n(&next_run_ms, 0, __ATOMIC_RELEASE);
    else if(last_ut && now_ut - last_ut > monotonic_ut - last_monotonic_ut + SLEPT_UT)
        alert_rules_pause();
    last_ut = now_ut;
    last_monotonic_ut = monotonic_ut;

    if(now_ut < paused_until_ut)
        return;

    int64_t now_ms = (int64_t)(now_ut / USEC_PER_MS);
    if(paused_until_ut) {
        paused_until_ut = 0;
        netdata_alerts_after_outage(now_ms);
    }

    int64_t due_ms = __atomic_load_n(&next_run_ms, __ATOMIC_ACQUIRE);
    if(now_ms < due_ms)
        return;

    PROMQL_OPERATION operation;
    if(!promql_operation_begin(&operation, -1))
        return;

    worker_is_busy(WORKER_ALERT_RULES_RUN);
    struct nodes nodes = read_nodes((time_t)(now_ut / USEC_PER_SEC));
    int64_t next_ms = netdata_alerts_run(now_ms, nodes.node, nodes.used, &operation.stop);
    free_nodes(&nodes);
    promql_operation_end(&operation);
    worker_is_idle();

    // not when the files were loaded meanwhile
    __atomic_compare_exchange_n(&next_run_ms, &due_ms, next_ms, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
}

void alert_rules_stop(void) {
    netdata_alerts_stop((int64_t)now_realtime_msec());
}

static void alert_rules_main_cleanup(void *pptr) {
    struct netdata_static_thread *static_thread = CLEANUP_FUNCTION_GET_PTR(pptr);
    if(!static_thread)
        return;

    alert_rules_stop();
    worker_unregister();
    static_thread->enabled = NETDATA_MAIN_THREAD_EXITED;
}

void alert_rules_main(void *ptr) {
    CLEANUP_FUNCTION_REGISTER(alert_rules_main_cleanup) cleanup_ptr = ptr;
    worker_register("ALERTRULES");
    worker_register_job_name(WORKER_ALERT_RULES_RUN, "run");

    health_plugin_init();
    if(!health_plugin_enabled())
        return;

    alert_rules_load();
    // until the collectors run and the nodes are back, missing data says nothing
    alert_rules_pause();

    heartbeat_t hb;
    heartbeat_init(&hb, USEC_PER_SEC);
    while(service_running(SERVICE_HEALTH)) {
        if(!stream_control_health_should_be_running()) {
            stream_control_throttle();
            continue;
        }

        heartbeat_next(&hb);
        alert_rules_tick();
    }
}
