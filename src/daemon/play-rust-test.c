// SPDX-License-Identifier: GPL-3.0-or-later

// What the tests in Rust have other parts of the Agent do. The contract of each function is in
// src/crates/netdata-agent/src/sys/play.rs. The player of the scenarios is in src/crates/netdata-health/src/player.rs.

#include "common.h"

#ifdef NETDATA_RUST_AGENT_TESTS

#include "aclk/aclk.h"
#include "aclk/aclk_rx_msgs.h"
#include "aclk/mqtt_websockets/mqtt_wss_client.h"
#include "claim/claim_id.h"
#include "database/contexts/rrdcontext-internal.h"
#include "database/sqlite/sqlite_aclk.h"
#include "database/sqlite/sqlite_metadata.h"
#include "health/health_internals.h"
#include "netdata-agent.h"
#include "nrpc/nrpc.h"
#include "rust-bytes.h"
#include "streaming/stream-control.h"
#include "streaming/stream-receiver-internals.h"
#include "web/api/http_auth.h"
#include "web/api/promql/operations.h"
#include "web/api/web_api.h"
#include "web/api/web_api_v1.h"
#include "web/mcp/mcp-tools.h"
#include "web/server/web_client.h"
#ifdef ENABLE_PROMQL
#include "netdata-promql.h"
#include "web/api/promql/api.h"
#endif

_Static_assert(ND_AGENT_PLAY_CANNOT_SEND == MQTT_WSS_ERR_CANT_DO, "the same number");
_Static_assert(ND_AGENT_PLAY_TOO_LARGE == MQTT_WSS_ERR_MSG_TOO_BIG, "the same number");
_Static_assert(ND_AGENT_PLAY_NOT_CONNECTED == MQTT_WSS_ERR_CONN_DROP, "the same number");

// ----------------------------------------------------------------------------
// the Agent

void nd_agent_play_begin(int32_t history) {
    netdata_start_time = now_realtime_sec();
    default_rrd_history_entries = history;
    // a build without DBengine reads it again
    inicfg_set_duration_seconds(&netdata_config, CONFIG_SECTION_DB, "retention", history);
}

static bool set_directory(const char *directory, const char *name, const char *option) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/%s", directory, name);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, option, filename);
    return access(filename, F_OK) == 0;
}

void nd_agent_play_prepare(const char *directory) {
    set_directory(directory, "health.d", "health config");
    set_directory(directory, "alerts.d", "alerts config");
    bool has_stock = set_directory(directory, "stock.d", "stock health config");
    inicfg_set(&netdata_config, CONFIG_SECTION_HEALTH, "enable stock health configuration", has_stock ? "yes" : "no");
    if(!inicfg_exists(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm"))
        inicfg_set(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm", "/bin/true");

    nd_web_api_init();
    nrpc_inflight_calls_create();
    // what an earlier run of the scenario in this directory changed
    dyncfg_init(true);
    health_set_silencers_file();
    aclk_init_rx_msg_handlers();

    // the common code of the unit tests sets this; health has to run as it does in the Agent
    unittest_running = false;
    // until then the API refuses some questions
    netdata_ready_store(true);
}

void nd_agent_play_finish(void) {
    dyncfg_shutdown();
    unittest_running = true;
}

bool nd_agent_play_load_alerts_d(nd_agent_play_text_visitor_t visit __maybe_unused, void *context __maybe_unused) {
#ifdef ENABLE_PROMQL
    CLEAN_BUFFER *problems = buffer_create(0, NULL);
    alert_rules_load(problems);
    visit(context, nd_bytes_of_buffer(problems));
    return true;
#else
    return false;
#endif
}

void nd_agent_play_end(bool is_signal) {
    exit_initiated_set(is_signal ? EXIT_REASON_SIGTERM : EXIT_REASON_API_QUIT);
}

void nd_agent_play_crash(void) {
    _exit(0);
}

size_t nd_agent_play_users_of_texts(void) {
    mallocz_release_as_much_memory_to_the_system();
    size_t users = 0;
    string_statistics(NULL, NULL, NULL, NULL, &users, NULL, NULL, NULL, NULL);
    return users;
}

// ----------------------------------------------------------------------------
// the database

bool nd_agent_play_open_database(void) {
    sqlite3_close_v2(db_meta);
    if(sql_init_meta_database(DB_CHECK_NONE, 0) != 0)
        return false;

    // it was stored in the database that is closed now
    rrdhost_flag_set(localhost, RRDHOST_FLAG_METADATA_INFO | RRDHOST_FLAG_METADATA_LABELS | RRDHOST_FLAG_METADATA_CLAIMID);
    store_host_info_and_metadata(localhost);
    return true;
}

static void sql_unixepoch(sqlite3_context *context, int argc __maybe_unused, sqlite3_value **argv __maybe_unused) {
    sqlite3_result_int64(context, now_realtime_sec());
}

bool nd_agent_play_set_clock_of_database(void) {
    return sqlite3_create_function(db_meta, "unixepoch", 0, SQLITE_UTF8, NULL, sql_unixepoch, NULL, NULL) == SQLITE_OK;
}

bool nd_agent_play_copy_database(const char *filename, bool is_saved) {
    sqlite3 *file = NULL;
    bool ok = sqlite3_open(filename, &file) == SQLITE_OK;
    if(ok) {
        sqlite3_backup *copy = sqlite3_backup_init(is_saved ? file : db_meta, "main", is_saved ? db_meta : file, "main");
        ok = copy && sqlite3_backup_step(copy, -1) == SQLITE_DONE;
        ok = sqlite3_backup_finish(copy) == SQLITE_OK && ok;
    }
    sqlite3_close(file);
    return ok;
}

void nd_agent_play_sql(const char *filename, const char *sql, nd_agent_play_text_visitor_t visit, void *context) {
    sqlite3 *file = NULL, *db = db_meta;
    if(filename) {
        if(sqlite3_open_v2(filename, &file, SQLITE_OPEN_READWRITE, NULL) != SQLITE_OK) {
            visit(context, nd_bytes_of_text("cannot open the file"));
            sqlite3_close(file);
            return;
        }
        sqlite3_busy_timeout(file, 1000);
        db = file;
    }

    char *error = NULL;
    if(sqlite3_exec(db, sql, NULL, NULL, &error) != SQLITE_OK)
        visit(context, nd_bytes_of_text(error ? error : "it fails"));
    sqlite3_free(error);
    sqlite3_close(file);
}

void nd_agent_play_load_archived_hosts(void) {
    aclk_load_archived_hosts();
}

void nd_agent_play_start_metasync(void) {
#ifdef ENABLE_DBENGINE
    // nobody started it, and the thread would ask it whether a deleted dimension has data
    dbengine_enabled = false;
#endif
    metadata_sync_init();
}

// ----------------------------------------------------------------------------
// nodes

static RRDHOST *make_host(const char *name, const char *guid, int64_t history, bool is_child) {
    struct rrdhost_system_info *info = rrdhost_system_info_create();
    if(is_child)
        rrdhost_system_info_hops_set(info, 1);
    RRDHOST *host = rrdhost_find_or_create(name, name, guid, "linux", "UTC", "UTC", 0, "netdata", "v1", 1, history,
                                           RRD_DB_MODE_RAM, false, NULL, NULL, NULL, false, 0, 0, info, false);
    rrdhost_system_info_free(info);
    return host;
}

RRDHOST *nd_agent_play_virtual_node(const char *name, const char *guid) {
    RRDHOST *host = make_host(name, guid, default_rrd_history_entries, false);
    if(!host)
        return NULL;

    object_state_activate_if_not_activated(&host->state_id);
    rrdhost_flag_set(host, RRDHOST_FLAG_VIRTUAL_HOST | RRDHOST_FLAG_COLLECTOR_ONLINE);
    rrdhost_pin_release(host);
    return host;
}

void nd_agent_play_disconnect(struct receiver_state *connection) {
    rrdhost_clear_receiver(connection, STREAM_HANDSHAKE_DISCONNECT_SIGNALED_TO_STOP);
    freez(connection);
}

RRDHOST *nd_agent_play_connect(const char *name, const char *guid, struct receiver_state *before, bool is_refused,
                               struct receiver_state **connection) {
    stream_conf_load();
    struct receiver_state *rpt = callocz(1, sizeof(*rpt));
    rpt->sock.fd = -1;
    rpt->hostname = rpt->machine_guid = rpt->remote_ip = rpt->remote_port = "";
    rpt->config.update_every = 1;
    stream_conf_receiver_config(rpt, &rpt->config, "health-trace", guid);

    RRDHOST *host = make_host(name, guid, rpt->config.history, true);
    if(!host) {
        freez(rpt);
        return NULL;
    }
    if(before)
        nd_agent_play_disconnect(before);

    if(is_refused)
        rrdhost_flag_set(host, RRDHOST_FLAG_OBSOLETE_ALL_IN_PROGRESS);
    bool is_connected = rrdhost_set_receiver(host, rpt) == RRDHOST_SET_RECEIVER_OK;
    rrdhost_flag_clear(host, RRDHOST_FLAG_OBSOLETE_ALL_IN_PROGRESS);
    rrdhost_pin_release(host);
    if(!is_connected)
        freez(rpt);
    if(is_connected == is_refused)
        return NULL;

    *connection = is_connected ? rpt : NULL;
    return host;
}

RRDHOST *nd_agent_play_find_host(const char *guid) {
    return rrdhost_find_by_guid(guid);
}

bool nd_agent_play_remove_host(RRDHOST *host) {
    if(!rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock))
        return false;
    rrdhost_free___consume_metadata_lifetime_writelock(host);
    return true;
}

void nd_agent_play_archive_host(RRDHOST *host) {
    rrd_wrlock();
    rrdhost_cleanup_data_collection_and_health(host);
    rrd_wrunlock();
}

void nd_agent_play_set_online(RRDHOST *host, bool is_online) {
    if(is_online)
        rrdhost_flag_set(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
    else
        rrdhost_flag_clear(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
}

void nd_agent_play_set_loaded(RRDHOST *host, bool is_loaded) {
    RRD_CONTEXT_LOAD_STATE state = is_loaded ? RRD_CONTEXT_LOAD_COMPLETE : RRD_CONTEXT_LOAD_LOADING;
    __atomic_store_n(&host->rrdctx.initial_load, state, __ATOMIC_RELEASE);
}

void nd_agent_play_set_timezone(RRDHOST *host, const char *name, const char *short_name, int32_t offset) {
    rrdhost_update_timezone(host, name, short_name, offset);
}

static RRDLABELS *labels_of(const nd_agent_play_label_t *labels, size_t count) {
    RRDLABELS *made = rrdlabels_create();
    for(size_t i = 0; i < count; i++)
        rrdlabels_add(made, labels[i].name, labels[i].value, RRDLABEL_SRC_AUTO);
    return made;
}

void nd_agent_play_set_host_labels(RRDHOST *host, const nd_agent_play_label_t *labels, size_t count) {
    RRDLABELS *made = labels_of(labels, count);
    rrdlabels_migrate_to_these(host->rrdlabels, made);
    rrdlabels_destroy(made);
}

void nd_agent_play_set_variable(RRDHOST *host, RRDSET *chart, const char *name, double value) {
    if(chart) {
        const RRDVAR_ACQUIRED *variable = rrdvar_chart_variable_add_and_acquire(chart, name);
        rrdvar_chart_variable_set(chart, variable, value);
        rrdvar_chart_variable_release(chart, variable);
        return;
    }

    const RRDVAR_ACQUIRED *variable = rrdvar_host_variable_add_and_acquire(host, name);
    rrdvar_host_variable_set(host, variable, value);
    rrdvar_host_variable_release(host, variable);
}

void nd_agent_play_give_id(RRDHOST *host, const uint8_t (*id)[16], bool is_whole) {
    nd_uuid_t node;
    uuid_copy(node, *id);
    if(is_whole)
        create_aclk_config(host, &host->host_id.uuid, &node);
    else
        uuid_copy(host->node_id.uuid, node);
}

void nd_agent_play_set_busy(RRDHOST *host, bool is_busy) {
    if(is_busy)
        rw_spinlock_write_lock(&host->metadata_lifetime_lock);
    else
        rw_spinlock_write_unlock(&host->metadata_lifetime_lock);
}

bool nd_agent_play_is_pinned(RRDHOST *host) {
    if(!rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock))
        return true;
    rw_spinlock_write_unlock(&host->metadata_lifetime_lock);
    return false;
}

// ----------------------------------------------------------------------------
// charts

RRDSET *nd_agent_play_chart(RRDHOST *host, const nd_agent_play_chart_t *of) {
    return rrdset_create(host, of->kind, of->id, of->name, of->family, of->context, "title", of->units, "health-trace",
                         of->module, 1, of->every, RRDSET_TYPE_LINE);
}

void nd_agent_play_set_chart_labels(RRDSET *chart, const nd_agent_play_label_t *labels, size_t count) {
    RRDLABELS *made = labels_of(labels, count);
    rrdset_update_rrdlabels(chart, made);
    rrdlabels_destroy(made);
}

void nd_agent_play_add_chart_label(RRDSET *chart, const nd_agent_play_label_t *label) {
    rrdlabels_add(chart->rrdlabels, label->name, label->value, RRDLABEL_SRC_AUTO);
}

RRDDIM *nd_agent_play_dimension(RRDSET *chart, const char *id, const char *name, int64_t multiplier, int64_t divisor,
                                const char *algorithm) {
    return rrddim_add(chart, id, name, (collected_number)multiplier, (collected_number)divisor, rrd_algorithm_id(algorithm));
}

void nd_agent_play_dimension_texts(RRDDIM *dimension, nd_agent_play_dimension_texts_t *texts) {
    *texts = (nd_agent_play_dimension_texts_t){
        .id = nd_bytes_of_text(rrddim_id(dimension)),
        .name = nd_bytes_of_text(rrddim_name(dimension)),
    };
}

double nd_agent_play_read_dimension(RRDDIM *dimension, nd_agent_reading_t reading) {
    switch(reading) {
        case ND_AGENT_READING_STORED:
            return (NETDATA_DOUBLE)dimension->collector.last_stored_value;

        case ND_AGENT_READING_COLLECTED:
            return rrddim_last_collected_as_double(dimension);

        case ND_AGENT_READING_COLLECTED_AT:
            return (NETDATA_DOUBLE)dimension->collector.last_collected_time.tv_sec;
    }
    return NAN;
}

void nd_agent_play_collect(RRDSET *chart, int64_t now, RRDDIM *const *dimensions, const int64_t *values, size_t count) {
    for(size_t i = 0; i < count; i++)
        rrddim_set_by_pointer(chart, dimensions[i], (collected_number)values[i]);
    rrdset_timed_done(chart, (struct timeval){ .tv_sec = now }, chart->counter_done != 0);
}

void nd_agent_play_retire_chart(RRDSET *chart) {
    rrdset_is_obsolete___safe_from_collector_thread(chart);
}

void nd_agent_play_delete_chart(RRDSET *chart) {
    RRDHOST *host = chart->rrdhost;
    rrdset_flag_set(chart, RRDSET_FLAG_OBSOLETE);
    rrdset_free(chart);
    rrdset_index_collect_garbage(host);
}

nd_agent_play_charts_t nd_agent_play_free_charts(RRDHOST *host) {
    rrdset_index_collect_garbage(host);
    return (nd_agent_play_charts_t){
        .used = dictionary_referenced_items(host->rrdset_root_index),
        .deleted = dictionary_pending_deletes(host->rrdset_root_index),
    };
}

// ----------------------------------------------------------------------------
// Cloud

void nd_agent_play_from_cloud(const char *name, nd_agent_bytes_t message) {
    aclk_handle_new_cloud_msg(name, (const char *)message.data, message.len, "");
}

void nd_agent_play_cloud_state(nd_agent_play_text_visitor_t visit, void *context) {
    CLEAN_CHAR_P *state = aclk_state_json();
    visit(context, nd_bytes_of_text(state));
}

// ----------------------------------------------------------------------------
// questions

// There is no connection, which would make the configuration drop the request.
static bool is_client_gone(struct web_client *w __maybe_unused, void *data) {
    const nd_agent_poll_t *poll = data;
    return !poll->go_on(poll->context);
}

void nd_agent_play_ask(const nd_agent_play_question_t *question, nd_agent_play_answer_visitor_t visit, void *context) {
    if(question->is_protected)
        netdata_bearer_protection_set_enabled(true);

    CLEAN_CHAR_P *path = strdupz(question->path);
    static size_t memory = 0;
    struct web_client *w = web_client_create(&memory);
    w->interrupt.callback = is_client_gone;
    w->interrupt.callback_data = (void *)question->poll;
    w->mode = HTTP_REQUEST_MODE_GET;
    w->port_acl = w->acl = HTTP_ACL_ALL_FEATURES;
    if(question->has_all_rights)
        web_client_set_permissions(w, HTTP_ACCESS_ALL, HTTP_USER_ROLE_ADMIN, USER_AUTH_METHOD_GOD);
    else
        web_client_set_permissions(w, HTTP_ACCESS_NONE, HTTP_USER_ROLE_NONE, USER_AUTH_METHOD_NONE);
    if(question->token) {
        // what users have to know to silence alerts
        if(!api_secret)
            api_secret = strdupz("health-trace");
        w->auth_bearer_token = strdupz(question->token);
    }
    if(question->payload) {
        w->mode = HTTP_REQUEST_MODE_POST;
        w->payload = buffer_create(0, NULL);
        buffer_memcat(w->payload, question->payload->data, question->payload->len);
        w->payload->content_type = CT_APPLICATION_JSON;
    }
    buffer_sprintf(w->url_as_received, "%s?%s", path, question->query);
    buffer_strcat(w->url_path_decoded, path);
    buffer_strcat(w->url_query_string_decoded, question->query);
    now_realtime_timeval(&w->timings.tv_in);
    int code = web_client_api_request_with_node_selection(localhost, w, path);

    if(question->is_protected)
        netdata_bearer_protection_set_enabled(false);
    BUFFER *wb = w->response.data;
    nd_agent_play_answer_t answer = {
        .code = code,
        .expires = wb->expires,
        .is_not_cacheable = wb->options & WB_CONTENT_NO_CACHEABLE,
        .content_type = nd_bytes_of_text(content_type_id2string(wb->content_type)),
        .header = nd_bytes_of_buffer(w->response.header),
        .text = nd_bytes_of_buffer(wb),
    };
    visit(context, &answer);
    web_client_free(w);
}

void nd_agent_play_call_tool(const char *call, nd_agent_play_answer_visitor_t visit, void *context) {
    struct json_object *step = json_tokener_parse(call);
    MCP_CLIENT *client = mcp_create_client(MCP_TRANSPORT_HTTP, NULL);
    mcp_client_prepare_response(client);
    MCP_RETURN_CODE code = mcp_tools_route(client, "call", step, 0);

    nd_agent_play_answer_t answer = {
        .code = (int32_t)code,
        .error = nd_bytes_of_buffer(client->error),
    };
    if(client->result)
        answer.text = nd_bytes_of_buffer(client->result);
    visit(context, &answer);
    mcp_free_client(client);
    json_object_put(step);
}

#ifdef ENABLE_PROMQL
struct query_answer {
    nd_agent_play_text_visitor_t visit;
    void *context;
};

static bool write_query_answer(void *context, nd_agent_bytes_t text, const nd_agent_poll_t *poll __maybe_unused) {
    struct query_answer *answer = context;
    answer->visit(answer->context, text);
    return true;
}
#endif

bool nd_agent_play_query(const char *query __maybe_unused, int64_t now __maybe_unused,
                         nd_agent_play_text_visitor_t visit __maybe_unused, void *context __maybe_unused) {
#ifdef ENABLE_PROMQL
    CLEAN_CHAR_P *encoded = url_encode(query);
    CLEAN_BUFFER *url = buffer_create(1024, NULL);
    buffer_sprintf(url, "/api/v1/query?time=%lld&query=%s", (long long)now, encoded);

    const bool stop = false;
    const netdata_promql_request_t request = {
        .endpoint = NETDATA_PROMQL_ENDPOINT_QUERY, .method = NETDATA_PROMQL_METHOD_GET,
        .url = nd_bytes_of_buffer(url),
        .settings = {.lookback_ms = 5 * 60 * MSEC_PER_SEC, .subquery_step_ms = 60 * MSEC_PER_SEC},
        .tiers = nd_profile.storage_tiers, .timeout_us = UINT64_MAX, .stop = &stop,
    };
    struct query_answer answer = { .visit = visit, .context = context };
    const netdata_promql_response_t response = {.write = write_query_answer, .context = &answer};
    netdata_promql_respond(&request, &response);
    return true;
#else
    return false;
#endif
}

bool nd_agent_play_end_queries(void) {
#ifdef ENABLE_PROMQL
    promql_operations_shutdown();
    return true;
#else
    return false;
#endif
}

#endif // NETDATA_RUST_AGENT_TESTS
