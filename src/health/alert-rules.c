// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert rules. The contract of each function that Rust calls (nd_alerts_*) is in
// src/crates/netdata-alerts/src/interface.rs.

#include "alert-rules.h"
#include "health_internals.h"
#include "health-configuration.h"
#include "health-trace.h"
#include "netdata-alerts.h"
#include "netdata-health-engine.h"
#include "database/sqlite/sqlite_functions.h"
#include "streaming/stream-control.h"
#include "web/api/promql/api.h"
#include "web/api/promql/operations.h"

#define WORKER_ALERT_RULES_RUN 0

// free with freez()
static char *text_of(netdata_health_bytes_t text) {
    return text.len ? strndupz((const char *)text.data, text.len) : strdupz("");
}

bool nd_alerts_query(bool is_run, netdata_alerts_work_t work, void *context) {
    PROMQL_OPERATION operation;
    if(!promql_operation_begin(&operation, -1))
        return false;

    if(is_run)
        worker_is_busy(WORKER_ALERT_RULES_RUN);
    work(context, &operation.stop);
    promql_operation_end(&operation);
    if(is_run)
        worker_is_idle();
    return true;
}

// ----------------------------------------------------------------------------
// tests

#ifdef NETDATA_RUST_AGENT_TESTS
void nd_alerts_trace_problem(netdata_health_bytes_t text __maybe_unused) {
#ifdef NETDATA_HEALTH_TRACE
    CLEAN_CHAR_P *line = text_of(text);
    HEALTH_TRACE(rule_problem(line));
#endif
}

void nd_alerts_trace_transition(const netdata_alerts_transition_t *transition __maybe_unused,
                                netdata_health_bytes_t because __maybe_unused) {
    HEALTH_TRACE(rule_transition(transition, because));
}

void nd_alerts_trace_message(netdata_health_bytes_t command __maybe_unused) {
    HEALTH_TRACE(rule_message(command));
}

bool nd_alerts_has_test_clock(void) {
#ifdef NETDATA_HEALTH_TRACE
    return health_trace_enabled && !health_trace_is_real();
#else
    return false;
#endif
}
#endif

// ----------------------------------------------------------------------------
// what the API shows

static int respond(struct web_client *w, bool wants_rules) {
    const char *query = strchr(buffer_tostring(w->url_as_received), '?');
    BUFFER *wb = w->response.data;
    buffer_flush(wb);
    wb->content_type = CT_APPLICATION_JSON;
    buffer_no_cacheable(wb);
    // of all nodes, unless the path names one
    return netdata_alerts_respond(wants_rules, health_bytes_of(w->promql_scoped ? w->promql_host_guid : ""),
                                  health_bytes_of(query ? query + 1 : ""), health_write_text, wb);
}

int api_v1_rules(RRDHOST *host __maybe_unused, struct web_client *w, char *url __maybe_unused) {
    return respond(w, true);
}

int api_v1_alerts(RRDHOST *host __maybe_unused, struct web_client *w, char *url __maybe_unused) {
    return respond(w, false);
}

// ----------------------------------------------------------------------------
// the database

void *nd_alerts_db_of_agent(void) {
    return db_meta;
}

netdata_health_sql_end_t nd_alerts_db_open(const char *filename, bool is_reader, void **connection) {
    sqlite3 *db = NULL;
    int rc;
    if(is_reader) {
        rc = sqlite3_open_v2(filename, &db, SQLITE_OPEN_READONLY, NULL);
        if(rc == SQLITE_OK)
            rc = sqlite3_busy_timeout(db, SQLITE_BUSY_DELAY_MS);
    }
    else {
        rc = sqlite3_open(filename, &db);
        if(rc == SQLITE_OK && configure_sqlite_database(db, 1, "alert_rules") != 0)
            rc = sqlite3_errcode(db) == SQLITE_OK ? SQLITE_ERROR : sqlite3_errcode(db);
        // a power cut must not take back what was told
        if(rc == SQLITE_OK)
            rc = sqlite3_exec(db, "PRAGMA synchronous=FULL", NULL, NULL, NULL);
    }

    *connection = NULL;
    if(rc != SQLITE_OK) {
        netdata_health_sql_end_t end = health_sql_failed(db, rc);
        sqlite3_close_v2(db);
        return end;
    }
    *connection = db;
    return NETDATA_HEALTH_SQL_END_DONE;
}

// ----------------------------------------------------------------------------
// dynamic configuration

#define DYNCFG_ALERT_RULES "health:alert:rule"

// free with freez()
static char *dyncfg_id_of(const char *alert) {
    size_t size = strlen(DYNCFG_ALERT_RULES ":") + strlen(alert) + 1;
    char *id = mallocz(size);
    snprintfz(id, size, DYNCFG_ALERT_RULES ":%s", alert);
    return id;
}

static int alert_rules_dyncfg_cb(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name,
                                 BUFFER *payload, usec_t *stop_monotonic_ut, bool *cancelled, BUFFER *result,
                                 HTTP_ACCESS access, const char *source, void *data);

static void list_alert(const char *alert, const char *source, DYNCFG_SOURCE_TYPE source_type) {
    CLEAN_CHAR_P *id = dyncfg_id_of(alert);
    dyncfg_add(&(struct dyncfg_add_inline_spec) {
        .host = localhost,
        .id = id,
        .path = "/alerts/rules",
        // not `disabled`, which DynCfg takes for the user's wish at the next start
        .status = DYNCFG_STATUS_ACCEPTED,
        .type = DYNCFG_TYPE_JOB,
        .source_type = source_type,
        .source = source,
        .cmds = DYNCFG_CMD_SCHEMA | DYNCFG_CMD_GET | DYNCFG_CMD_UPDATE | DYNCFG_CMD_TEST | DYNCFG_CMD_ENABLE |
                DYNCFG_CMD_DISABLE | DYNCFG_CMD_USERCONFIG |
                (source_type == DYNCFG_SOURCE_TYPE_DYNCFG ? DYNCFG_CMD_REMOVE : 0),
        .view_access = HTTP_ACCESS_NONE,
        .edit_access = HTTP_ACCESS_NONE,
        .cb = alert_rules_dyncfg_cb,
    });
}

static int alert_rules_dyncfg_cb(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name,
                                 BUFFER *payload, usec_t *stop_monotonic_ut __maybe_unused, bool *cancelled __maybe_unused,
                                 BUFFER *result, HTTP_ACCESS access __maybe_unused, const char *source, void *data __maybe_unused) {
    // the alert is the end of the id, or the added name when the id is that of the place for all
    const char *alert = id + strlen(DYNCFG_ALERT_RULES);
    alert = *alert == ':' ? alert + 1 : add_name;
    netdata_health_bytes_t name = health_bytes_of(alert), json = { 0 };
    if(payload)
        json = (netdata_health_bytes_t){ .data = (const uint8_t *)buffer_tostring(payload), .len = buffer_strlen(payload) };

    netdata_alerts_command_t command = NETDATA_ALERTS_COMMAND_SCHEMA;
    bool is_change = true;
    switch(cmd) {
        case DYNCFG_CMD_ADD:
        case DYNCFG_CMD_UPDATE:
            command = dyncfg_transaction_is_echo(transaction) ? NETDATA_ALERTS_COMMAND_RESTORE : NETDATA_ALERTS_COMMAND_CHANGE;
            break;
        case DYNCFG_CMD_REMOVE:
            command = NETDATA_ALERTS_COMMAND_REMOVE;
            break;
        case DYNCFG_CMD_ENABLE:
            command = NETDATA_ALERTS_COMMAND_ENABLE;
            break;
        case DYNCFG_CMD_DISABLE:
            command = NETDATA_ALERTS_COMMAND_DISABLE;
            break;
        case DYNCFG_CMD_SCHEMA:
            is_change = false;
            break;
        case DYNCFG_CMD_GET:
            command = NETDATA_ALERTS_COMMAND_GET;
            is_change = false;
            break;
        case DYNCFG_CMD_USERCONFIG:
            command = NETDATA_ALERTS_COMMAND_TO_FILE;
            is_change = false;
            break;
        case DYNCFG_CMD_TEST:
            break;
        default:
            return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, "alerts do not have this command");
    }

    if(cmd & (DYNCFG_CMD_ADD | DYNCFG_CMD_UPDATE | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE) &&
        !dyncfg_transaction_is_echo(transaction)) {
        CLEAN_CHAR_P *whole_id = dyncfg_id_of(alert);
        if(!health_dyncfg_can_store(whole_id))
            return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, "the name of the alert is too long");
    }

    CLEAN_BUFFER *answer = buffer_create(0, NULL);
    int status = cmd == DYNCFG_CMD_TEST ? netdata_alerts_try(name, json, health_write_text, answer)
                                        : netdata_alerts_configure(command, name, json, health_write_text, answer);
    if(is_change || !DYNCFG_RESP_SUCCESS(status)) {
        if(cmd == DYNCFG_CMD_ADD && DYNCFG_RESP_SUCCESS(status)) {
            list_alert(alert, source, DYNCFG_SOURCE_TYPE_DYNCFG);
            // DynCfg has switched it off meanwhile, when the user wants that for this one or for all
            buffer_flush(answer);
            status = netdata_alerts_configure(NETDATA_ALERTS_COMMAND_STATE, name, json, health_write_text, answer);
        }
        if((cmd == DYNCFG_CMD_ENABLE || cmd == DYNCFG_CMD_DISABLE) && DYNCFG_RESP_SUCCESS(status))
            dyncfg_status(localhost, id, status == DYNCFG_RESP_ACCEPTED_DISABLED ? DYNCFG_STATUS_DISABLED : DYNCFG_STATUS_RUNNING);
        return dyncfg_default_response(result, status, buffer_tostring(answer));
    }

    buffer_flush(result);
    buffer_memcat(result, buffer_tostring(answer), buffer_strlen(answer));
    result->content_type = cmd == DYNCFG_CMD_USERCONFIG ? CT_APPLICATION_YAML : CT_APPLICATION_JSON;
    result->expires = now_realtime_sec();
    return status;
}

bool nd_alerts_is_listed(netdata_health_bytes_t name) {
    CLEAN_CHAR_P *alert = text_of(name), *id = dyncfg_id_of(alert);
    return dyncfg_exists(id);
}

void nd_alerts_list(netdata_health_bytes_t name, netdata_health_bytes_t place, netdata_alerts_listing_t listing) {
    if(listing == NETDATA_ALERTS_LISTING_ALL) {
        dyncfg_add(&(struct dyncfg_add_inline_spec) {
            .host = localhost,
            .id = DYNCFG_ALERT_RULES,
            .path = "/alerts/rules",
            .status = DYNCFG_STATUS_ACCEPTED,
            .type = DYNCFG_TYPE_TEMPLATE,
            .source_type = DYNCFG_SOURCE_TYPE_INTERNAL,
            .source = "internal",
            .cmds = DYNCFG_CMD_SCHEMA | DYNCFG_CMD_ADD | DYNCFG_CMD_TEST | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE |
                    DYNCFG_CMD_USERCONFIG,
            .view_access = HTTP_ACCESS_NONE,
            .edit_access = HTTP_ACCESS_NONE,
            .cb = alert_rules_dyncfg_cb,
        });
        return;
    }

    CLEAN_CHAR_P *alert = text_of(name), *source = text_of(place);
    DYNCFG_SOURCE_TYPE source_type = listing == NETDATA_ALERTS_LISTING_STOCK ? DYNCFG_SOURCE_TYPE_STOCK :
                                     listing == NETDATA_ALERTS_LISTING_USER  ? DYNCFG_SOURCE_TYPE_USER :
                                                                               DYNCFG_SOURCE_TYPE_DYNCFG;
    list_alert(alert, source, source_type);
}

void nd_alerts_unlist(netdata_health_bytes_t name) {
    CLEAN_CHAR_P *alert = text_of(name), *id = dyncfg_id_of(alert);
    dyncfg_del(localhost, id);
}

// ----------------------------------------------------------------------------
// files

static void forget_text(void *context __maybe_unused, netdata_health_bytes_t text __maybe_unused) { }

void alert_rules_load(BUFFER *problems) {
    if(!netdata_health_is_on()) {
        if(problems)
            buffer_strcat(problems, "The alerts are disabled in netdata.conf.");
        return;
    }

    char user[FILENAME_MAX + 1], stock[FILENAME_MAX + 1];
    snprintfz(user, FILENAME_MAX, "%s/alerts.d", netdata_configured_user_config_dir);
    snprintfz(stock, FILENAME_MAX, "%s/alerts.d", netdata_configured_stock_config_dir);
    netdata_alerts_options_t options = {
        .user = health_bytes_of(inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "alerts config", user)),
        .stock = health_bytes_of(inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock alerts config", stock)),
        .cache = health_bytes_of(netdata_configured_cache_dir),
    };

    netdata_alerts_load(&options, promql_settings(), problems ? health_write_text : forget_text, problems);
}

static void alert_rules_main_cleanup(void *pptr) {
    struct netdata_static_thread *static_thread = CLEANUP_FUNCTION_GET_PTR(pptr);
    if(!static_thread)
        return;

    netdata_alerts_stop();
    worker_unregister();
    static_thread->enabled = NETDATA_MAIN_THREAD_EXITED;
}

void alert_rules_main(void *ptr) {
    CLEANUP_FUNCTION_REGISTER(alert_rules_main_cleanup) cleanup_ptr = ptr;
    worker_register("ALERTRULES");
    worker_register_job_name(WORKER_ALERT_RULES_RUN, "run");

    health_plugin_init();
    if(!netdata_health_is_on())
        return;

    alert_rules_load(NULL);
    // until the collectors run and the nodes are back, missing data says nothing
    netdata_alerts_pause();

    heartbeat_t hb;
    heartbeat_init(&hb, USEC_PER_SEC);
    while(service_running(SERVICE_HEALTH)) {
        if(!stream_control_health_should_be_running()) {
            stream_control_throttle();
            continue;
        }

        heartbeat_next(&hb);
        netdata_alerts_tick();
    }
}
