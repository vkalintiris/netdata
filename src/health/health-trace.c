// SPDX-License-Identifier: GPL-3.0-or-later

#include "health_internals.h"
#include "health-configuration.h"
#include "health-trace.h"

#ifdef NETDATA_HEALTH_TRACE

#include "aclk/aclk.h"
#include "aclk/aclk_rx_msgs.h"
#include "aclk/mqtt_websockets/mqtt_wss_client.h"
#include "claim/claim_id.h"
#include "daemon/common.h"
#include "database/contexts/rrdcontext-internal.h"
#include "database/sqlite/sqlite_aclk.h"
#include "database/sqlite/sqlite_metadata.h"
#include "nrpc/nrpc.h"
#include "streaming/stream-control.h"
#include "streaming/stream-receiver-internals.h"
#include "web/api/http_auth.h"
#include "web/api/promql/operations.h"
#include "web/api/web_api.h"
#include "web/api/v1/api_v1_calls.h"
#include "web/api/web_api_v1.h"
#include "web/mcp/mcp-tools.h"
#include "web/server/web_client.h"
#ifdef ENABLE_PROMQL
#include "netdata-alerts.h"
#include "netdata-promql.h"
#endif

bool health_trace_enabled = false;

struct trace_chart {
    RRDSET *st;                     // NULL after it was freed
    char *id;
    size_t node;
    size_t dimensions;
    RRDDIM **dimension;
};

struct trace_node {
    RRDHOST *host;                  // NULL after it was freed
    char *name;
    struct receiver_state *receiver; // of a child that is connected
};

static struct {
    char directory[FILENAME_MAX + 1];
    FILE *scenario;
    size_t line;
    struct json_object *start;
    usec_t realtime_ut;
    usec_t monotonic_ut;

    // the run step being played
    struct json_object *run;
    int64_t seconds_left;
    int64_t second;
    bool is_real;                   // its seconds take a second each, and the monotonic clock goes on by itself
    ND_THREAD *stop;                // ends the Agent after some time

    struct json_object *promql;     // the last such step, or NULL
    struct json_object *free_when_told; // the same
    struct json_object *when_told;  // the same

    RRDSET_ACQUIRED *held;          // the chart that a step holds
    RRDHOST *host_of_held;

    struct json_object *asked;      // what the threads ask again and again, or NULL
    bool stop_asking;
    ND_THREAD *asking[4];

    size_t charts;
    struct trace_chart *chart;

    size_t nodes;
    struct trace_node node[4];      // the first one is localhost

    bool save;                      // the database at the end of the run
    unsigned set_back;              // how often a step set the clock back
    bool has_metasync;              // the metadata thread runs
    bool decides_scans;             // it saves only when a step says so
    bool cloud_online;
    bool holds_push;                // the push to Cloud does not come, as when it is busy with other nodes
    struct {
        const char *what;           // what happens at a message to Cloud: "refuse", "offline" or "crash"; NULL when nothing is to happen
        int64_t after;              // so many messages are taken before
        int64_t times;              // how many are refused
        bool is_too_big;            // they can never be sent
    } at_message;
    bool is_busy;                   // the nodes are about to be removed: nobody can keep one
    struct asked_message *asked_later;  // the messages of Cloud that wait for that, the last one first

    bool has_threads;               // the push to Cloud and the rules of alerts.d run beside health, as in the Agent
    ND_THREAD *thread[2];
} trace;

static size_t node_number(RRDHOST *host) {
    for(size_t i = 0; i < trace.nodes; i++)
        if(trace.node[i].host == host)
            return i;

    fatal("HEALTH TRACE: unknown node '%s'", rrdhost_hostname(host));
}

static int64_t chart_number(RRDSET *st) {
    for(size_t i = 0; i < trace.charts; i++)
        if(trace.chart[i].st == st)
            return (int64_t)i;

    return -1;
}

static void write_node(size_t node) {
    netdata_health_trace_node(node, trace.node[node].host, trace.node[node].host->health_engine);
}

static void write_chart(size_t c) {
    struct trace_chart *tc = &trace.chart[c];
    netdata_health_dimension_t *dimensions = callocz(tc->dimensions ? tc->dimensions : 1, sizeof(*dimensions));
    for(size_t d = 0; d < tc->dimensions; d++) {
        dimensions[d].id = nd_bytes_of_text(rrddim_id(tc->dimension[d]));
        dimensions[d].name = nd_bytes_of_text(rrddim_name(tc->dimension[d]));
    }
    netdata_health_trace_chart(c, tc->node, tc->st, dimensions, tc->dimensions);
    freez(dimensions);
}

static struct json_object *member(struct json_object *step, const char *key);
static const char *member_text(struct json_object *step, const char *key, const char *fallback);
static void play_free(struct json_object *step);
static void play_step(struct json_object *step);

double nd_health_play_dimension(size_t chart, size_t dimension, nd_agent_reading_t reading) {
    RRDDIM *rd = trace.chart[chart].dimension[dimension];
    switch(reading) {
        case ND_AGENT_READING_STORED:
            return (NETDATA_DOUBLE)rd->collector.last_stored_value;

        case ND_AGENT_READING_COLLECTED:
            return rrddim_last_collected_as_double(rd);

        case ND_AGENT_READING_COLLECTED_AT:
            return (NETDATA_DOUBLE)rd->collector.last_collected_time.tv_sec;
    }
    return NAN;
}

void nd_health_play_told(nd_agent_bytes_t alert) {
    CLEAN_CHAR_P *name = strndupz(alert.len ? (const char *)alert.data : "", alert.len);
    if(trace.when_told && strcmp(name, member_text(trace.when_told, "alert", "")) == 0) {
        struct json_object *told = trace.when_told, *steps = member(told, "steps");
        trace.when_told = NULL;
        for(size_t i = 0; steps && i < json_object_array_length(steps); i++)
            play_step(json_object_array_get_idx(steps, i));
        json_object_put(told);
    }

    if(trace.free_when_told && strcmp(name, member_text(trace.free_when_told, "alert", "")) == 0) {
        struct json_object *step = trace.free_when_told;
        trace.free_when_told = NULL;
        play_free(step);
        json_object_put(step);
    }
}

// ----------------------------------------------------------------------------
// playing the scenario

static struct json_object *member(struct json_object *step, const char *key) {
    struct json_object *value = NULL;
    return json_object_object_get_ex(step, key, &value) ? value : NULL;
}

static const char *member_text(struct json_object *step, const char *key, const char *fallback) {
    struct json_object *value = member(step, key);
    return value ? json_object_get_string(value) : fallback;
}

static int64_t member_int(struct json_object *step, const char *key, int64_t fallback) {
    struct json_object *value = member(step, key);
    return value ? json_object_get_int64(value) : fallback;
}

#define scenario_fatal(fmt, ...) fatal("HEALTH TRACE: %s/scenario.jsonl:%zu: " fmt, trace.directory, trace.line, ##__VA_ARGS__)

static struct json_object *read_step(void) {
    static char *text = NULL;
    static size_t size = 0;

    while(getline(&text, &size, trace.scenario) > 0) {
        trace.line++;
        if(*text == '\n' || *text == '#')
            continue;

        struct json_object *step = json_tokener_parse(text);
        if(!step || !json_object_is_type(step, json_type_object) || !member(step, "do"))
            scenario_fatal("not a JSON object with a member 'do'");

        return step;
    }

    return NULL;
}

static void set_clock(usec_t realtime_ut, usec_t monotonic_ut) {
    trace.realtime_ut = realtime_ut;
    trace.monotonic_ut = monotonic_ut;
    // each reading moves the clock on, so a second that comes again starts where it was not yet
    test_clock_set(realtime_ut + trace.set_back * 10 * USEC_PER_MS, monotonic_ut);
}

static size_t find_node(const char *name) {
    for(size_t i = 0; i < trace.nodes; i++)
        if(trace.node[i].host && (!name || strcmp(rrdhost_hostname(trace.node[i].host), name) == 0))
            return i;

    scenario_fatal("unknown node '%s'", name);
}

// a chart of another node than the first is "node:chart"
static size_t find_chart(const char *id) {
    if(id) {
        const char *colon = strchr(id, ':');
        CLEAN_CHAR_P *name = colon ? strndupz(id, colon - id) : NULL;
        RRDHOST *host = trace.node[find_node(name)].host;
        for(size_t c = 0; c < trace.charts; c++)
            if(trace.chart[c].st && trace.chart[c].st->rrdhost == host &&
               strcmp(rrdset_id(trace.chart[c].st), colon ? colon + 1 : id) == 0)
                return c;
    }

    scenario_fatal("unknown chart '%s'", id ? id : "");
}

static RRDDIM *find_dimension(struct trace_chart *tc, const char *id) {
    for(size_t d = 0; d < tc->dimensions; d++)
        if(strcmp(rrddim_id(tc->dimension[d]), id) == 0)
            return tc->dimension[d];

    scenario_fatal("unknown dimension '%s' of chart '%s'", id, rrdset_id(tc->st));
}

static RRDLABELS *labels_from_json(struct json_object *members) {
    RRDLABELS *labels = rrdlabels_create();
    if(members) {
        json_object_object_foreach(members, name, value)
            rrdlabels_add(labels, name, json_object_get_string(value), RRDLABEL_SRC_AUTO);
    }
    return labels;
}

static void play_host_labels(struct json_object *step) {
    size_t node = find_node(member_text(step, "node", NULL));
    RRDHOST *host = trace.node[node].host;
    RRDLABELS *labels = labels_from_json(member(step, "labels"));
    rrdlabels_migrate_to_these(host->rrdlabels, labels);
    rrdlabels_destroy(labels);
    netdata_health_host_relabeled(host->health_engine);
    write_node(node);
}

// where the node is, as it says when it connects
static void play_timezone(struct json_object *step) {
    rrdhost_update_timezone(trace.node[find_node(member_text(step, "node", NULL))].host, member_text(step, "name", "UTC"),
                            member_text(step, "short", "UTC"), (int32_t)member_int(step, "offset", 0));
}

// a virtual node, which counts as online without a connection
static void play_node(struct json_object *step) {
    if(trace.nodes == _countof(trace.node))
        scenario_fatal("too many nodes");

    const char *name = member_text(step, "node", "");
    char guid[UUID_STR_LEN];
    snprintfz(guid, sizeof(guid), "00000000-0000-4000-8000-%012zu", trace.nodes);
    struct rrdhost_system_info *info = rrdhost_system_info_create();
    RRDHOST *host = rrdhost_find_or_create(
        name, name, guid, "linux", "UTC", "UTC", 0, "netdata", "v1", 1, default_rrd_history_entries, RRD_DB_MODE_RAM,
        false, NULL, NULL, NULL, false, 0, 0, info, false);
    rrdhost_system_info_free(info);
    if(!host)
        scenario_fatal("cannot make node '%s'", name);

    object_state_activate_if_not_activated(&host->state_id);
    netdata_health_switch_host(host->health_engine, true);
    rrdhost_flag_set(host, RRDHOST_FLAG_VIRTUAL_HOST | RRDHOST_FLAG_COLLECTOR_ONLINE);

    trace.node[trace.nodes++] = (struct trace_node){ .host = host, .name = strdupz(name) };
    rrdhost_pin_release(host);
    play_host_labels(step);
}

static void end_connection(struct trace_node *tn) {
    rrdhost_clear_receiver(tn->receiver, STREAM_HANDSHAKE_DISCONNECT_SIGNALED_TO_STOP);
    freez(tn->receiver);
    tn->receiver = NULL;
}

// A child connects, for the first time or again: what its receiver does before the first line, with what stream.conf says about it.
static void play_connect(struct json_object *step) {
    const char *name = member_text(step, "node", "");
    size_t node = 0;
    while(node < trace.nodes && (!trace.node[node].name || strcmp(trace.node[node].name, name) != 0))
        node++;
    if(node == _countof(trace.node))
        scenario_fatal("too many nodes");
    struct trace_node *tn = &trace.node[node];
    bool takes_over = member_int(step, "takes_over", 0), is_refused = member_int(step, "refused", 0);
    if(!!tn->receiver != takes_over)
        scenario_fatal("'%s' is %s", name, takes_over ? "not connected" : "connected");

    char guid[UUID_STR_LEN];
    snprintfz(guid, sizeof(guid), "00000000-0000-4000-8000-%012zu", node);
    stream_conf_load();
    struct receiver_state *rpt = callocz(1, sizeof(*rpt));
    rpt->sock.fd = -1;
    rpt->hostname = rpt->machine_guid = rpt->remote_ip = rpt->remote_port = "";
    rpt->config.update_every = 1;
    stream_conf_receiver_config(rpt, &rpt->config, "health-trace", guid);

    struct rrdhost_system_info *info = rrdhost_system_info_create();
    rrdhost_system_info_hops_set(info, 1);
    RRDHOST *host = rrdhost_find_or_create(
        name, name, guid, "linux", "UTC", "UTC", 0, "netdata", "v1", 1, rpt->config.history, RRD_DB_MODE_RAM,
        false, NULL, NULL, NULL, false, 0, 0, info, false);
    rrdhost_system_info_free(info);
    if(!host)
        scenario_fatal("'%s' cannot connect", name);
    if(takes_over)
        end_connection(tn);
    if(is_refused)
        rrdhost_flag_set(host, RRDHOST_FLAG_OBSOLETE_ALL_IN_PROGRESS);
    if(rrdhost_set_receiver(host, rpt) != (is_refused ? RRDHOST_SET_RECEIVER_CLEANUP_BUSY : RRDHOST_SET_RECEIVER_OK))
        scenario_fatal("'%s' cannot connect", name);
    rrdhost_flag_clear(host, RRDHOST_FLAG_OBSOLETE_ALL_IN_PROGRESS);
    rrdhost_pin_release(host);
    if(is_refused) {
        freez(rpt);
        return;
    }

    if(node == trace.nodes) {
        trace.nodes++;
        tn->name = strdupz(name);
    }
    tn->host = host;
    tn->receiver = rpt;
    play_host_labels(step);
}

// the connection ends: that of a child, or as it were that of the first node, which stays online
static void play_disconnect(struct json_object *step) {
    const char *name = member_text(step, "node", NULL);
    if(name) {
        struct trace_node *tn = &trace.node[find_node(name)];
        if(!tn->receiver)
            scenario_fatal("'%s' is not connected", name);
        end_connection(tn);
    }
    else
        health_rust_disconnected(localhost);

    netdata_health_trace_begin("disconnected");
    if(name)
        netdata_health_trace_text("node", name);
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_end();
}

static void forget_chart(struct trace_chart *tc) {
    freez(tc->id);
    freez(tc->dimension);
    *tc = (struct trace_chart){ 0 };
    netdata_health_trace_chart_gone(tc - trace.chart);
}

// Nodes and charts that others freed meanwhile, as the metadata thread does it with those that are away for long.
static void forget_what_is_gone(void) {
    for(size_t node = 0; node < trace.nodes; node++) {
        char guid[UUID_STR_LEN];
        snprintfz(guid, sizeof(guid), "00000000-0000-4000-8000-%012zu", node);
        struct trace_node *tn = &trace.node[node];
        if(node && tn->host && rrdhost_find_by_guid(guid) != tn->host) {
            tn->host = NULL;
            netdata_health_trace_node_gone(node);
        }
    }

    for(size_t c = 0; c < trace.charts; c++) {
        struct trace_chart *tc = &trace.chart[c];
        RRDHOST *host = trace.node[tc->node].host;
        if(tc->st && (!host || rrdset_find(host, tc->id, true) != tc->st))
            forget_chart(tc);
    }
}

// the metadata thread saves what waits
static void play_metasync(void) {
    if(!trace.has_metasync)
        scenario_fatal("this run has no metadata thread");

    netdata_health_trace_begin("metasync");
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_end();
    metadata_scan_for_scenario();
    forget_what_is_gone();
}

// as "netdatacli remove-stale-node" does it with a node that is offline
static void play_remove_node(struct json_object *step) {
    RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
    if(!rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock))
        scenario_fatal("the node is in use");
    rrdhost_free___consume_metadata_lifetime_writelock(host);
    forget_what_is_gone();
}

// as the service thread does it with a node that is offline for long: it keeps nothing but its history
static void play_archive(struct json_object *step) {
    RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
    rrd_wrlock();
    rrdhost_cleanup_data_collection_and_health(host);
    rrd_wrunlock();
    forget_what_is_gone();
}

static void run_sql_in(sqlite3 *db, const char *sql) {
    char *error = NULL;
    if(sqlite3_exec(db, sql, NULL, NULL, &error) != SQLITE_OK)
        scenario_fatal("%s: %s", sql, error);
}

static void run_sql(const char *sql) {
    run_sql_in(db_meta, sql);
}

// the database of alerts.d has another connection of its own, as in the Agent
static void run_sql_in_alerts_d(const char *sql) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/alerts.db", netdata_configured_cache_dir);

    sqlite3 *db = NULL;
    if(sqlite3_open_v2(filename, &db, SQLITE_OPEN_READWRITE, NULL) != SQLITE_OK)
        scenario_fatal("cannot open %s", filename);
    sqlite3_busy_timeout(db, 1000);
    run_sql_in(db, sql);
    sqlite3_close(db);
}

static int64_t pages_of_database(void) {
    sqlite3_stmt *res = NULL;
    if(sqlite3_prepare_v2(db_meta, "PRAGMA page_count", -1, &res, NULL) != SQLITE_OK || sqlite3_step(res) != SQLITE_ROW)
        fatal("HEALTH TRACE: cannot read the size of the database: %s", sqlite3_errmsg(db_meta));
    int64_t pages = sqlite3_column_int64(res, 0);
    sqlite3_finalize(res);
    return pages;
}

// What the database refuses from now on: "writes", "growth" as on a full disk, or nothing. Or SQL to run in it.
static void play_database(struct json_object *step) {
    const char *own = member_text(step, "sql", NULL);
    if(own) {
        if(strcmp(member_text(step, "in", ""), "alerts.d") == 0)
            run_sql_in_alerts_d(own);
        else
            run_sql(own);
        return;
    }

    const char *refuses = member_text(step, "refuses", "");
    char sql[100];
    snprintfz(sql, sizeof(sql), "PRAGMA max_page_count = %" PRId64,
              strcmp(refuses, "growth") == 0 ? pages_of_database() : (int64_t)INT32_MAX - 1);
    run_sql(sql);
    run_sql(strcmp(refuses, "writes") == 0 ? "PRAGMA query_only = 1" : "PRAGMA query_only = 0");
}

static void play_chart(struct json_object *step) {
    char type[RRD_ID_LENGTH_MAX + 1];
    strncpyz(type, member_text(step, "id", ""), sizeof(type) - 1);
    char *id = strchr(type, '.');
    if(!id)
        scenario_fatal("a chart needs an id with a dot");
    *id++ = '\0';

    RRDSET *st = rrdset_create(
        trace.node[find_node(member_text(step, "node", NULL))].host, type, id, member_text(step, "name", NULL), member_text(step, "family", "family"),
        member_text(step, "context", NULL), "title", member_text(step, "units", "units"),
        "health-trace", member_text(step, "module", NULL), 1, (int)member_int(step, "every", 1), RRDSET_TYPE_LINE);

    RRDLABELS *labels = labels_from_json(member(step, "labels"));
    rrdset_update_rrdlabels(st, labels);
    rrdlabels_destroy(labels);

    int64_t c = chart_number(st);
    if(c < 0) {
        c = (int64_t)trace.charts++;
        trace.chart = reallocz(trace.chart, trace.charts * sizeof(*trace.chart));
        trace.chart[c] = (struct trace_chart){ .st = st, .id = strdupz(rrdset_id(st)), .node = node_number(st->rrdhost) };

        struct json_object *dims = member(step, "dims");
        size_t used = dims ? json_object_array_length(dims) : 0;
        trace.chart[c].dimensions = used;
        trace.chart[c].dimension = callocz(used ? used : 1, sizeof(*trace.chart[c].dimension));
        for(size_t d = 0; d < used; d++) {
            struct json_object *dim = json_object_array_get_idx(dims, d);
            trace.chart[c].dimension[d] = rrddim_add(
                st, member_text(dim, "id", ""), member_text(dim, "name", NULL),
                (collected_number)member_int(dim, "mul", 1), (collected_number)member_int(dim, "div", 1),
                rrd_algorithm_id(member_text(dim, "algo", "absolute")));
        }
    }

    write_chart((size_t)c);
}

// as a collector does it that does not ask for a new look at the alerts of the chart
static void play_label(struct json_object *step) {
    size_t c = find_chart(member_text(step, "chart", NULL));
    RRDSET *st = trace.chart[c].st;
    rrdlabels_add(st->rrdlabels, member_text(step, "name", ""), member_text(step, "value", ""), RRDLABEL_SRC_AUTO);
    write_chart(c);
}

// as the service thread does it with a chart that is obsolete for long
static void play_free(struct json_object *step) {
    size_t c = find_chart(member_text(step, "chart", NULL));
    struct trace_chart *tc = &trace.chart[c];
    RRDHOST *host = tc->st->rrdhost;
    rrdset_flag_set(tc->st, RRDSET_FLAG_OBSOLETE);
    rrdset_free(tc->st);
    dictionary_garbage_collect(host->rrdset_root_index_name);
    dictionary_garbage_collect(host->rrdset_root_index);
    forget_chart(tc);

    netdata_health_trace_begin("freed");
    netdata_health_trace_integer("c", (int64_t)c);
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_end();
}

// Somebody uses a chart, as a query does: when it is deleted now, it stays in memory until the step let_go.
static void play_hold(struct json_object *step) {
    if(trace.held)
        scenario_fatal("a chart is held already");

    trace.host_of_held = trace.chart[find_chart(member_text(step, "chart", NULL))].st->rrdhost;
    const char *id = member_text(step, "chart", ""), *colon = strchr(id, ':');
    trace.held = rrdset_acquire(trace.host_of_held, colon ? colon + 1 : id);
}

static void play_let_go(void) {
    if(!trace.held)
        scenario_fatal("no chart is held");

    rrdset_acquired_release(trace.held);
    trace.held = NULL;
    dictionary_garbage_collect(trace.host_of_held->rrdset_root_index_name);
    dictionary_garbage_collect(trace.host_of_held->rrdset_root_index);
}

// a user switches an alert off or on in the dashboard
static void play_switch(struct json_object *step) {
    const char *name = member_text(step, "alert", "");
    bool on = json_object_get_boolean(member(step, "on"));

    char id[FILENAME_MAX + 1];
    snprintfz(id, FILENAME_MAX, "health:alert:prototype:%s", name);
    CLEAN_BUFFER *result = buffer_create(0, NULL);
    int code = dyncfg_health_cb("health-trace", id, on ? DYNCFG_CMD_ENABLE : DYNCFG_CMD_DISABLE, NULL, NULL,
                                NULL, NULL, result, HTTP_ACCESS_ALL, "health-trace", NULL);

    netdata_health_trace_begin("switched");
    netdata_health_trace_text("alert", name);
    // refused for an alert that does not exist, or has no rule to switch on
    if(DYNCFG_RESP_SUCCESS(code))
        netdata_health_trace_integer("on", on);
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_end();
}

static void play_variable(struct json_object *step) {
    const char *name = member_text(step, "name", ""), *chart = member_text(step, "chart", NULL);
    NETDATA_DOUBLE value = json_object_get_double(member(step, "value"));

    netdata_health_trace_begin("setvar");

    if(chart) {
        size_t c = find_chart(chart);
        RRDSET *st = trace.chart[c].st;
        const RRDVAR_ACQUIRED *rva = rrdvar_chart_variable_add_and_acquire(st, name);
        rrdvar_chart_variable_set(st, rva, value);
        rrdvar_chart_variable_release(st, rva);
        netdata_health_trace_integer("c", (int64_t)c);
    }
    else {
        size_t node = find_node(member_text(step, "node", NULL));
        RRDHOST *host = trace.node[node].host;
        const RRDVAR_ACQUIRED *rva = rrdvar_host_variable_add_and_acquire(host, name);
        rrdvar_host_variable_set(host, rva, value);
        rrdvar_host_variable_release(host, rva);
        if(node)
            netdata_health_trace_text("node", rrdhost_hostname(host));
    }

    netdata_health_trace_text("name", name);
    netdata_health_trace_real("v", value);
    netdata_health_trace_end();
}

// what users have to know to silence alerts
#define API_TOKEN "health-trace"

static void set_api_token(void) {
    if(!api_secret)
        api_secret = strdupz(API_TOKEN);
}

// the query of an API call to /api/v1/manage/health, as a user sends it
static void play_silence(struct json_object *step) {
    const char *query = member_text(step, "query", "");
    char *url = strdupz(query);

    set_api_token();

    struct web_client *w = callocz(1, sizeof(*w));
    w->response.data = buffer_create(0, NULL);
    w->auth_bearer_token = api_secret;
    if(api_v1_manage_health(w, url) != HTTP_RESP_OK)
        scenario_fatal("the silencers API refused '%s'", query);
    buffer_free(w->response.data);
    freez(w);
    freez(url);

    netdata_health_trace_begin("silence");
    netdata_health_trace_text("query", query);
    netdata_health_trace_end();
}

// ----------------------------------------------------------------------------
// Netdata Cloud

bool health_trace_is_cloud_online(void) {
    return __atomic_load_n(&trace.cloud_online, __ATOMIC_ACQUIRE);
}

static void set_cloud_online(bool is_online) {
    __atomic_store_n(&trace.cloud_online, is_online, __ATOMIC_RELEASE);
}

static void crash(void);

// what a step wants for the next message: 0 to take it
static int error_of_message(void) {
    if(!trace.at_message.what || strcmp(trace.at_message.what, "refuse") != 0 || trace.at_message.after > 0)
        return 0;

    if(--trace.at_message.times <= 0)
        trace.at_message.what = NULL;
    return trace.at_message.is_too_big ? MQTT_WSS_ERR_MSG_TOO_BIG : MQTT_WSS_ERR_CANT_DO;
}

int health_trace_to_cloud(const char *name, char *message, size_t size) {
    if(!health_trace_is_cloud_online()) {
        freez(message);
        return MQTT_WSS_ERR_CONN_DROP;
    }

    int error = error_of_message();

    netdata_health_trace_begin(error ? "cloud_refused" : "cloud");
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_text("name", name);
    if(error)
        netdata_health_trace_integer("error", error);
    else {
        CLEAN_BUFFER *hex = buffer_create(2 * size, NULL);
        for(size_t i = 0; i < size; i++)
            buffer_sprintf(hex, "%02x", (unsigned char)message[i]);
        netdata_health_trace_text("hex", buffer_tostring(hex));
    }
    netdata_health_trace_end();
    freez(message);

    if(!error && trace.at_message.what && trace.at_message.after > 0 && --trace.at_message.after == 0) {
        // the message is out, and the Agent has not noted that yet
        if(strcmp(trace.at_message.what, "crash") == 0)
            crash();
        if(strcmp(trace.at_message.what, "offline") == 0) {
            set_cloud_online(false);
            trace.at_message.what = NULL;
        }
    }
    // the other threads go on while a message is on its way
    nd_health_play_pause();
    return error;
}

static void push_to_cloud(void) {
    if(health_trace_is_cloud_online() && !trace.has_threads && !trace.holds_push)
        netdata_health_tell_cloud();
}

// The ids that Cloud gives to the nodes: that of the first one is another in each run, and a scenario writes FIRST_NODE for it.
#define CLAIM_ID_OF_AGENT "00000000-0000-4000-9000-000000000000"
#define FIRST_NODE "ff000000-0000-4000-8000-000000000000"

static void node_id_of(RRDHOST *host, nd_uuid_t id) {
    uuid_copy(id, host->host_id.uuid);
    id[0] ^= 0xff;
}

// the parts of a message of Protocol Buffers; what has its default is left out
static void put_varint(BUFFER *message, uint64_t n) {
    for(; n > 127; n >>= 7)
        buffer_putc(message, (char)(n | 128));
    buffer_putc(message, (char)n);
}

static void put_number(BUFFER *message, unsigned field, uint64_t n) {
    if(!n)
        return;
    put_varint(message, field << 3);
    put_varint(message, n);
}

static void put_text(BUFFER *message, unsigned field, const char *text) {
    put_varint(message, field << 3 | 2);
    put_varint(message, strlen(text));
    buffer_strcat(message, text);
}

static void take_from_cloud(const char *name, BUFFER *message) {
    aclk_handle_new_cloud_msg(name, buffer_tostring(message), buffer_strlen(message), "");
}

// Cloud asks for each configuration when it sees the first alert that has it: here at once for all that there are
static void ask_for_configs(void) {
    sqlite3_stmt *res = NULL;
    if(sqlite3_prepare_v2(db_meta, "SELECT hash_id FROM alert_hash", -1, &res, NULL) != SQLITE_OK)
        fatal("HEALTH TRACE: cannot read the configurations: %s", sqlite3_errmsg(db_meta));

    while(sqlite3_step(res) == SQLITE_ROW) {
        char hash[UUID_STR_LEN];
        uuid_unparse_lower(*(const nd_uuid_t *)sqlite3_column_blob(res, 0), hash);
        CLEAN_BUFFER *message = buffer_create(0, NULL);
        put_text(message, 1, hash);
        take_from_cloud("SendAlarmConfiguration", message);
    }
    sqlite3_finalize(res);
}

// a message of Cloud as it is, with the id of the first node put into it
static void play_message(struct json_object *step) {
    CLEAN_BUFFER *message = buffer_create(0, NULL);
    const char *hex = member_text(step, "hex", "");
    for(unsigned byte; sscanf(hex, "%2x", &byte) == 1; hex += 2)
        buffer_putc(message, (char)byte);

    nd_uuid_t node;
    node_id_of(localhost, node);
    char id[UUID_STR_LEN], *bytes = (char *)buffer_tostring(message);
    uuid_unparse_lower(node, id);
    for(size_t i = 0; i + strlen(id) <= buffer_strlen(message); i++)
        if(memcmp(&bytes[i], FIRST_NODE, strlen(id)) == 0)
            memcpy(&bytes[i], id, strlen(id));

    take_from_cloud(member_text(step, "name", ""), message);
}

// what `netdatacli aclk-state json` says
static void write_state(void) {
    CLEAN_CHAR_P *state = aclk_state_json();
    netdata_health_trace_begin("cloud_state");
    netdata_health_trace_text("answer", state);
    netdata_health_trace_end();
}

struct asked_message {
    const char *name;
    BUFFER *message;
    struct asked_message *before;
};

bool health_trace_ask_later(const char *name, nd_agent_bytes_t message) {
    if(!trace.is_busy)
        return false;

    struct asked_message *later = callocz(1, sizeof(*later));
    later->name = name;
    later->message = buffer_create(message.len, NULL);
    buffer_memcat(later->message, message.data, message.len);
    later->before = trace.asked_later;
    trace.asked_later = later;

    netdata_health_trace_begin("cloud_later");
    netdata_health_trace_text("name", name);
    netdata_health_trace_end();
    return true;
}

static void ask_now(struct asked_message *later) {
    if(!later)
        return;

    ask_now(later->before);
    take_from_cloud(later->name, later->message);
    buffer_free(later->message);
    freez(later);
}

// Somebody tries to remove the nodes, until they stay after all.
static void play_busy(bool is_busy) {
    if(is_busy == trace.is_busy)
        return;

    trace.is_busy = is_busy;
    for(size_t i = 0; i < trace.nodes; i++) {
        if(is_busy)
            rw_spinlock_write_lock(&trace.node[i].host->metadata_lifetime_lock);
        else
            rw_spinlock_write_unlock(&trace.node[i].host->metadata_lifetime_lock);
    }
    if(!is_busy) {
        struct asked_message *later = trace.asked_later;
        trace.asked_later = NULL;
        ask_now(later);
    }
}

void nd_health_play_pause(void) {
    if(__atomic_load_n(&trace.has_threads, __ATOMIC_ACQUIRE))
        sleep_usec(USEC_PER_MS / 2);
}

// events that should have gone on to Cloud, or to the next queue, some seconds ago
static int64_t count_late(void) {
    sqlite3_stmt *res = NULL;
    const char *sql = "SELECT (SELECT COUNT(*) FROM alert_queue WHERE date_scheduled < unixepoch() - 3) + "
                      "(SELECT COUNT(*) FROM aclk_queue WHERE date_created < unixepoch() - 3)";
    if(sqlite3_prepare_v2(db_meta, sql, -1, &res, NULL) != SQLITE_OK || sqlite3_step(res) != SQLITE_ROW)
        fatal("HEALTH TRACE: cannot read the queues: %s", sqlite3_errmsg(db_meta));

    int64_t count = sqlite3_column_int64(res, 0);
    sqlite3_finalize(res);
    return count;
}

static void write_late(void) {
    int64_t count = count_late();
    // the push does not go by the test clock, and is slow while the disk is busy
    for(size_t tries = 0; count && trace.has_threads && tries < 200; tries++) {
        sleep_usec(10 * USEC_PER_MS);
        count = count_late();
    }
    netdata_health_trace_begin("cloud_late");
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_integer("events", count);
    netdata_health_trace_end();
}

static void push_again_and_again(void *data __maybe_unused) {
    while(__atomic_load_n(&trace.has_threads, __ATOMIC_ACQUIRE)) {
        if(health_trace_is_cloud_online())
            netdata_health_tell_cloud();
        // a reading moves the test clock a little: not so often that it comes to the next second
        sleep_usec(USEC_PER_MS / 2);
    }
}

#ifdef ENABLE_PROMQL
static void evaluate_again_and_again(void *data __maybe_unused) {
    while(__atomic_load_n(&trace.has_threads, __ATOMIC_ACQUIRE)) {
        netdata_alerts_tick();
        sleep_usec(USEC_PER_MS);
    }
}
#endif

// The push to Cloud, and the rules of alerts.d, in threads of their own. They do not wait for the test clock, so no two runs are the same.
static void run_threads(bool run) {
    if(run == trace.has_threads)
        return;

    __atomic_store_n(&trace.has_threads, run, __ATOMIC_RELEASE);
    if(!run) {
        for(size_t i = 0; i < _countof(trace.thread); i++)
            nd_thread_join(trace.thread[i]);
        return;
    }

    trace.thread[0] = nd_thread_create("PUSH", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, push_again_and_again, NULL);
#ifdef ENABLE_PROMQL
    trace.thread[1] = nd_thread_create("RULES", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, evaluate_again_and_again, NULL);
#endif
}

// What Cloud does with the Agent, for all nodes. `versions` are those that Cloud has, by node: without them, as the Agent.
static void play_cloud(struct json_object *step) {
    const char *what = member_text(step, "what", "");
    struct json_object *versions = member(step, "versions");

    if(strcmp(what, "know") == 0 && !claim_id_set_str(CLAIM_ID_OF_AGENT))
        scenario_fatal("cannot claim");
    else if(strcmp(what, "online") == 0)
        set_cloud_online(true);
    else if(strcmp(what, "offline") == 0 && !member(step, "after"))
        set_cloud_online(false);
    else if(strcmp(what, "offline") == 0 || strcmp(what, "refuse") == 0 || strcmp(what, "crash") == 0) {
        trace.at_message.what = *what == 'o' ? "offline" : *what == 'r' ? "refuse" : "crash";
        trace.at_message.after = member_int(step, "after", 0);
        trace.at_message.times = member_int(step, "times", 1);
        trace.at_message.is_too_big = member_int(step, "too_big", 0);
        if(!trace.at_message.after && trace.at_message.times <= 0)
            trace.at_message.what = NULL;
    }
    else if(strcmp(what, "configs") == 0)
        ask_for_configs();
    else if(strcmp(what, "message") == 0)
        play_message(step);
    else if(strcmp(what, "state") == 0)
        write_state();
    else if(strcmp(what, "late") == 0)
        write_late();
    else if(strcmp(what, "hold") == 0)
        trace.holds_push = member_int(step, "on", 1);
    else if(strcmp(what, "busy") == 0)
        play_busy(member_int(step, "on", 1));
    else if(strcmp(what, "threads") == 0)
        run_threads(member_int(step, "on", 1));

    for(size_t i = 0; i < trace.nodes; i++) {
        RRDHOST *host = trace.node[i].host;
        if(!host)
            continue;

        nd_uuid_t node;
        node_id_of(host, node);
        char node_id[UUID_STR_LEN];
        uuid_unparse_lower(node, node_id);
        uint64_t own = netdata_health_cloud_version(host->health_engine);
        uint64_t asked = versions ? json_object_get_uint64(json_object_array_get_idx(versions, i)) : own;
        CLEAN_BUFFER *message = buffer_create(0, NULL);
        put_text(message, 1, node_id);

        if(strcmp(what, "know") == 0 && member_int(step, "only_ids", 0))
            uuid_copy(host->node_id.uuid, node);
        else if(strcmp(what, "know") == 0) {
            create_aclk_config(host, &host->host_id.uuid, &node);
            netdata_health_trace_begin("cloud_node");
            netdata_health_trace_text("node", rrdhost_hostname(host));
            netdata_health_trace_text("guid", host->machine_guid);
            netdata_health_trace_text("id", node_id);
            netdata_health_trace_end();
        }
        else if(strcmp(what, "stream") == 0) {
            put_number(message, 5, asked);
            take_from_cloud("StartAlarmStreaming", message);
        }
        else if(strcmp(what, "check") == 0) {
            put_text(message, 2, CLAIM_ID_OF_AGENT);
            put_number(message, 3, asked);
            take_from_cloud("SendAlarmCheckpoint", message);
        }
        else if(strcmp(what, "snapshot") == 0) {
            put_text(message, 2, CLAIM_ID_OF_AGENT);
            put_text(message, 5, CLAIM_ID_OF_AGENT);
            take_from_cloud("SendAlarmSnapshot", message);
        }
        else if(strcmp(what, "version") == 0) {
            netdata_health_trace_begin("cloud_version");
            netdata_health_trace_integer("now", now_realtime_sec());
            netdata_health_trace_text("id", node_id);
            netdata_health_trace_integer("version", (int64_t)own);
            netdata_health_trace_end();
        }
    }
}

// ----------------------------------------------------------------------------
// the API

// what the API answers now
struct client {
    int gone; // from which look at it on; 0 for never
    int looks;
    int held; // the most nodes that nobody could remove during a look
};

// there is no connection, which would make the configuration drop the request
static bool is_client_gone(struct web_client *w __maybe_unused, void *data) {
    struct client *client = data;
    if(!client->gone)
        return false;

    int held = 0;
    for(size_t i = 0; i < trace.nodes; i++) {
        RW_SPINLOCK *lock = &trace.node[i].host->metadata_lifetime_lock;
        if(rw_spinlock_trywrite_lock(lock))
            rw_spinlock_write_unlock(lock);
        else
            held++;
    }
    client->held = MAX(client->held, held);
    return ++client->looks >= client->gone;
}

// "anonymous": what the Agent gives to who is not signed in; "none": the same when it is protected with tokens
static void set_rights(struct web_client *w, const char *rights) {
    if(!rights)
        web_client_set_permissions(w, HTTP_ACCESS_ALL, HTTP_USER_ROLE_ADMIN, USER_AUTH_METHOD_GOD);
    else
        web_client_set_permissions(w, HTTP_ACCESS_NONE, HTTP_USER_ROLE_NONE, USER_AUTH_METHOD_NONE);
}

static struct web_client *ask(struct json_object *step, struct client *client, int *code) {
    CLEAN_CHAR_P *path = strdupz(member_text(step, "path", ""));
    static size_t memory = 0;
    struct web_client *w = web_client_create(&memory);
    w->interrupt.callback = is_client_gone;
    *client = (struct client){ .gone = member_int(step, "gone", 0) };
    w->interrupt.callback_data = client;
    w->mode = HTTP_REQUEST_MODE_GET;
    w->port_acl = w->acl = HTTP_ACL_ALL_FEATURES;
    set_rights(w, member_text(step, "rights", NULL));
    const char *token = member_text(step, "token", NULL);
    if(token) {
        set_api_token();
        w->auth_bearer_token = strdupz(token);
    }
    const char *query = member_text(step, "query", "");
    struct json_object *payload = member(step, "payload");
    if(payload) {
        w->mode = HTTP_REQUEST_MODE_POST;
        w->payload = buffer_create(0, NULL);
        // with the length: a request may have a zero byte
        const char *text = json_object_get_string(payload);
        buffer_memcat(w->payload, text, (size_t)json_object_get_string_len(payload));
        w->payload->content_type = CT_APPLICATION_JSON;
    }
    buffer_sprintf(w->url_as_received, "%s?%s", path, query);
    buffer_strcat(w->url_path_decoded, path);
    buffer_strcat(w->url_query_string_decoded, query);
    now_realtime_timeval(&w->timings.tv_in);
    *code = web_client_api_request_with_node_selection(localhost, w, path);
    return w;
}

// Each look at the clock takes slow_ms, until the answer is there. Returns when it began.
static usec_t slow_clock(struct json_object *step) {
    usec_t begin_ut = now_monotonic_usec();
    test_clock_set_step(1 + (usec_t)member_int(step, "slow_ms", 0) * USEC_PER_MS);
    return begin_ut;
}

static void normal_clock(struct json_object *step, usec_t begin_ut) {
    test_clock_set_step(1);
    if(member(step, "slow_ms"))
        test_clock_set(now_realtime_usec(), begin_ut);
}

static void play_get(struct json_object *step) {
    bool was_protected = netdata_bearer_protection_is_enabled();
    netdata_bearer_protection_set_enabled(strcmp(member_text(step, "rights", ""), "none") == 0);
    usec_t begin_ut = slow_clock(step);

    int code;
    struct client client;
    struct web_client *w = ask(step, &client, &code);

    normal_clock(step, begin_ut);
    netdata_bearer_protection_set_enabled(was_protected);

    netdata_health_trace_begin("get");
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_text("path", member_text(step, "path", ""));
    netdata_health_trace_text("query", member_text(step, "query", ""));
    netdata_health_trace_integer("code", code);
    netdata_health_trace_text("type", content_type_id2string(w->response.data->content_type));
    if(w->response.data->expires) // else the web server decides
        netdata_health_trace_integer("expires_in", w->response.data->expires - now_realtime_sec());
    if(w->response.data->options & WB_CONTENT_NO_CACHEABLE)
        netdata_health_trace_integer("no_cache", 1);
    if(buffer_strlen(w->response.header))
        netdata_health_trace_text("header", buffer_tostring(w->response.header));
    netdata_health_trace_text("answer", buffer_tostring(w->response.data));
    if(client.gone) {
        netdata_health_trace_integer("looks", client.looks);
        netdata_health_trace_integer("held", client.held);
    }
    netdata_health_trace_end();
    web_client_free(w);
}

// what a tool of the MCP server answers; the step has the members `name` and `arguments` of such a request
static void play_tool(struct json_object *step) {
    MCP_CLIENT *client = mcp_create_client(MCP_TRANSPORT_HTTP, NULL);
    mcp_client_prepare_response(client);
    usec_t begin_ut = slow_clock(step);
    MCP_RETURN_CODE code = mcp_tools_route(client, "call", step, 0);
    normal_clock(step, begin_ut);

    netdata_health_trace_begin("tool");
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_text("name", member_text(step, "name", ""));
    struct json_object *arguments = member(step, "arguments");
    netdata_health_trace_text("arguments", arguments ? json_object_to_json_string_ext(arguments, JSON_C_TO_STRING_PLAIN) : "");
    netdata_health_trace_integer("code", code);
    netdata_health_trace_text("error", buffer_tostring(client->error));
    netdata_health_trace_text("answer", client->result ? buffer_tostring(client->result) : "");
    netdata_health_trace_end();
    mcp_free_client(client);
}

static void ask_again_and_again(void *first) {
    struct json_object *questions = member(trace.asked, "questions");
    size_t count = json_object_array_length(questions);

    // each has another place to begin, so that different questions meet
    for(size_t i = (size_t)first; !__atomic_load_n(&trace.stop_asking, __ATOMIC_ACQUIRE); i++) {
        int code;
        struct client client;
        web_client_free(ask(json_object_array_get_idx(questions, i % count), &client, &code));
        // each question moves the test clock a little: not so often that it comes to the next second
        sleep_usec(USEC_PER_MS / 2);
    }
}

// Threads that ask the API while the next steps are played, until a step without questions. Their answers are not looked at.
static void play_ask(struct json_object *step) {
    __atomic_store_n(&trace.stop_asking, true, __ATOMIC_RELEASE);
    for(size_t i = 0; trace.asked && i < _countof(trace.asking); i++)
        nd_thread_join(trace.asking[i]);
    json_object_put(trace.asked);
    trace.asked = NULL;

    if(!member(step, "questions"))
        return;

    trace.asked = json_object_get(step);
    __atomic_store_n(&trace.stop_asking, false, __ATOMIC_RELEASE);
    for(size_t i = 0; i < _countof(trace.asking); i++)
        trace.asking[i] = nd_thread_create("ASK", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, ask_again_and_again, (void *)(i * 7));
}

// The memory of the process. Only the difference between two such steps says something: what repeats must not need more each time.
static void play_memory(void) {
    unsigned long long size = 0, resident = 0;
    mallocz_release_as_much_memory_to_the_system();
    FILE *fp = fopen("/proc/self/statm", "r");
    if(!fp || fscanf(fp, "%llu %llu", &size, &resident) != 2)
        scenario_fatal("cannot read the memory of the process");
    fclose(fp);

    // equal texts are in memory once, so one that is not released may need nothing more
    size_t users = 0;
    string_statistics(NULL, NULL, NULL, NULL, &users, NULL, NULL, NULL, NULL);

    netdata_health_trace_begin("memory");
    netdata_health_trace_integer("bytes", (int64_t)(resident * (unsigned long long)sysconf(_SC_PAGESIZE)));
    netdata_health_trace_integer("users_of_texts", (int64_t)users);
    netdata_health_trace_end();
}

// changes a file, or without a text deletes it; the engine sees that of an alert file at the next reload
static void play_file(struct json_object *step) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/%s/%s", trace.directory,
              member_text(step, "in", "health.d"), member_text(step, "name", ""));

    const char *text = member_text(step, "text", NULL);
    if(!text) {
        if(remove(filename) != 0)
            scenario_fatal("cannot delete '%s'", filename);
        return;
    }

    FILE *fp = fopen(filename, "w");
    if(!fp || fputs(text, fp) == EOF || fclose(fp) != 0)
        scenario_fatal("cannot write '%s'", filename);
}

static void write_json(const char *key, struct json_object *json) {
    if(json)
        netdata_health_trace_json(key, nd_bytes_of_text(json_object_to_json_string_ext(json, JSON_C_TO_STRING_PLAIN)));
}

// parses, prints and evaluates an expression that belongs to no alert
static void play_expression(struct json_object *step) {
    netdata_health_trace_begin("expression");
    netdata_health_trace_text("text", member_text(step, "text", ""));
    write_json("constants", member(step, "constants"));
    write_json("values", member(step, "values"));
    netdata_health_trace_expression(nd_bytes_of_text(json_object_to_json_string_ext(step, JSON_C_TO_STRING_PLAIN)));
    netdata_health_trace_end();
}

#ifdef ENABLE_PROMQL
static bool write_promql_answer(void *context __maybe_unused, nd_agent_bytes_t text, const nd_agent_poll_t *poll __maybe_unused) {
    netdata_health_trace_json("answer", nd_bytes_of(text.data, text.len));
    return true;
}

// the queries of the last promql step, at this second and with the data that an alert sees now
static void ask_promql(void) {
    time_t now = now_realtime_sec();
    if(!trace.promql || now % member_int(trace.promql, "every", 1) != 0)
        return;

    struct json_object *queries = member(trace.promql, "queries");
    for(size_t i = 0; queries && i < json_object_array_length(queries); i++) {
        CLEAN_CHAR_P *query = url_encode(json_object_get_string(json_object_array_get_idx(queries, i)));
        CLEAN_BUFFER *url = buffer_create(1024, NULL);
        buffer_sprintf(url, "/api/v1/query?time=%lld&query=%s", (long long)now, query);

        const bool stop = false;
        const netdata_promql_request_t request = {
            .endpoint = NETDATA_PROMQL_ENDPOINT_QUERY, .method = NETDATA_PROMQL_METHOD_GET,
            .url = {(const uint8_t *)buffer_tostring(url), buffer_strlen(url)},
            .settings = {.lookback_ms = 5 * 60 * MSEC_PER_SEC, .subquery_step_ms = 60 * MSEC_PER_SEC},
            .tiers = nd_profile.storage_tiers, .timeout_us = UINT64_MAX, .stop = &stop,
        };
        const netdata_promql_response_t response = {.write = write_promql_answer};
        netdata_health_trace_begin("promql");
        netdata_health_trace_integer("now", now);
        netdata_health_trace_integer("query", (int64_t)i);
        netdata_promql_respond(&request, &response);
        netdata_health_trace_end();
    }
}
#endif

// The database of the run, in memory, to or from DIR/state.db: a later run that loads it continues as after a restart.
static bool copy_database(bool save) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/state.db", trace.directory);

    sqlite3 *file = NULL;
    bool ok = sqlite3_open(filename, &file) == SQLITE_OK;
    if(ok) {
        sqlite3_backup *copy = sqlite3_backup_init(save ? file : db_meta, "main", save ? db_meta : file, "main");
        ok = copy && sqlite3_backup_step(copy, -1) == SQLITE_DONE;
        ok = sqlite3_backup_finish(copy) == SQLITE_OK && ok;
    }
    sqlite3_close(file);

    if(!ok)
        fprintf(stderr, "cannot %s %s\n", save ? "write" : "read", filename);
    return ok;
}

// the Agent ends without a word; what follows is for the run after it
static void crash(void) {
    if(trace.save)
        copy_database(true);
    _exit(0);
}

static void set_real(bool is_real) {
    if(is_real == trace.is_real)
        return;

    trace.is_real = is_real;
    test_clock_let_go(is_real);
    trace.monotonic_ut = now_monotonic_usec();
}

static void stop_agent(void *after_ms) {
    sleep_usec((usec_t)(uintptr_t)after_ms * USEC_PER_MS);
    exit_initiated_set(EXIT_REASON_SIGTERM);
}

// the Agent is told to end, after some real time
static void play_stop(struct json_object *step) {
    trace.stop = nd_thread_create("STOP", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, stop_agent, (void *)(uintptr_t)member_int(step, "after_ms", 0));
}

#ifdef ENABLE_PROMQL
// as `netdatacli reload-alerts`
static void play_reload_alerts(void) {
    CLEAN_BUFFER *problems = buffer_create(0, NULL);
    alert_rules_load(problems);
    netdata_health_trace_begin("reload_alerts");
    netdata_health_trace_integer("now", now_realtime_sec());
    netdata_health_trace_text("problems", buffer_tostring(problems));
    netdata_health_trace_end();
}
#endif

static void play_step(struct json_object *step) {
    const char *what = member_text(step, "do", "");

    if(strcmp(what, "run") == 0) {
        trace.run = json_object_get(step);
        trace.seconds_left = member_int(step, "n", 1);
        trace.second = 0;
        set_real(member_int(step, "real", 0));
    }
    else if(strcmp(what, "chart") == 0)
        play_chart(step);

    else if(strcmp(what, "node") == 0)
        play_node(step);

    else if(strcmp(what, "online") == 0) {
        RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
        if(member_int(step, "on", 1))
            rrdhost_flag_set(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
        else
            rrdhost_flag_clear(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
    }
    // what the database knows of a node is not read yet, as after a start
    else if(strcmp(what, "unread") == 0) {
        RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
        RRD_CONTEXT_LOAD_STATE state = member_int(step, "on", 1) ? RRD_CONTEXT_LOAD_LOADING : RRD_CONTEXT_LOAD_COMPLETE;
        __atomic_store_n(&host->rrdctx.initial_load, state, __ATOMIC_RELEASE);
    }
    else if(strcmp(what, "labels") == 0)
        play_host_labels(step);

    else if(strcmp(what, "variable") == 0)
        play_variable(step);

    else if(strcmp(what, "obsolete") == 0)
        rrdset_is_obsolete___safe_from_collector_thread(trace.chart[find_chart(member_text(step, "chart", NULL))].st);

    else if(strcmp(what, "label") == 0)
        play_label(step);

    else if(strcmp(what, "free") == 0)
        play_free(step);

    // the chart is deleted while the message of an alert is sent
    else if(strcmp(what, "free_when_told") == 0)
        trace.free_when_told = json_object_get(step);

    else if(strcmp(what, "switch") == 0)
        play_switch(step);

    else if(strcmp(what, "connect") == 0)
        play_connect(step);

    else if(strcmp(what, "disconnect") == 0)
        play_disconnect(step);

    else if(strcmp(what, "remove_node") == 0)
        play_remove_node(step);

    else if(strcmp(what, "archive") == 0)
        play_archive(step);

    else if(strcmp(what, "load_nodes") == 0)
        aclk_load_archived_hosts();

    else if(strcmp(what, "timezone") == 0)
        play_timezone(step);

    else if(strcmp(what, "metasync") == 0)
        play_metasync();

    else if(strcmp(what, "database") == 0)
        play_database(step);

    else if(strcmp(what, "log") == 0)
        netdata_health_trace_log();

    // other work of the Agent makes health wait
    else if(strcmp(what, "busy") == 0) {
        if(json_object_get_boolean(member(step, "on")))
            stream_control_backfill_query_started();
        else
            stream_control_backfill_query_finished();
    }

    // steps while the message of an alert is sent
    else if(strcmp(what, "when_told") == 0)
        trace.when_told = json_object_get(step);

    else if(strcmp(what, "file") == 0)
        play_file(step);

    else if(strcmp(what, "expression") == 0)
        play_expression(step);

#ifdef ENABLE_PROMQL
    else if(strcmp(what, "promql") == 0) {
        json_object_put(trace.promql);
        trace.promql = json_object_get(step);
    }
    else if(strcmp(what, "reload_alerts") == 0)
        play_reload_alerts();
    else if(strcmp(what, "end_queries") == 0)
        promql_operations_shutdown();
#endif
    else if(strcmp(what, "reload") == 0) {
        netdata_health_trace_begin("reload");
        netdata_health_trace_integer("now", now_realtime_sec());
        netdata_health_trace_end();
        health_plugin_reload();
        netdata_health_trace_rules();
    }
    else if(strcmp(what, "suspend") == 0) {
        int64_t seconds = member_int(step, "seconds", 0);
        if(seconds < 0)
            trace.set_back++;
        // each reading moves the test clock on, and this one never goes back
        set_clock(trace.realtime_ut + (usec_t)seconds * USEC_PER_SEC, now_monotonic_usec());
    }

    else if(strcmp(what, "crash") == 0)
        crash();
    else if(strcmp(what, "stop") == 0)
        play_stop(step);

    else if(strcmp(what, "silence") == 0)
        play_silence(step);

    else if(strcmp(what, "cloud") == 0)
        play_cloud(step);

    else if(strcmp(what, "get") == 0)
        play_get(step);

    else if(strcmp(what, "tool") == 0)
        play_tool(step);

    else if(strcmp(what, "ask") == 0)
        play_ask(step);

    else if(strcmp(what, "memory") == 0)
        play_memory();

    else if(strcmp(what, "hold") == 0)
        play_hold(step);

    else if(strcmp(what, "let_go") == 0)
        play_let_go();

    else
        scenario_fatal("unknown step '%s'", what);
}

static void collect(struct trace_chart *tc, struct json_object *values, time_t now) {
    int64_t sample = trace.second / tc->st->update_every;
    bool any = false;

    json_object_object_foreach(values, id, value) {
        if(json_object_is_type(value, json_type_array)) {
            size_t samples = json_object_array_length(value);
            if(!samples)
                scenario_fatal("no values for dimension '%s'", id);
            value = json_object_array_get_idx(value, (size_t)sample % samples);
        }

        if(value) {
            rrddim_set_by_pointer(tc->st, find_dimension(tc, id), (collected_number)json_object_get_int64(value));
            any = true;
        }
    }

    if(any)
        rrdset_timed_done(tc->st, (struct timeval){ .tv_sec = now }, tc->st->counter_done != 0);
}

// one second of a run step: the clock moves, then the charts that are due collect
static void play_second(void) {
    if(trace.is_real)
        sleep_usec(USEC_PER_SEC);
    else if(trace.has_threads)
        // they do some rounds in each second
        sleep_usec(2 * USEC_PER_MS);
    set_clock(trace.realtime_ut + USEC_PER_SEC, trace.is_real ? now_monotonic_usec() : trace.monotonic_ut + USEC_PER_SEC);
    time_t now = (time_t)(trace.realtime_ut / USEC_PER_SEC);

    struct json_object *set = member(trace.run, "set");
    if(set) {
        json_object_object_foreach(set, id, values) {
            struct trace_chart *tc = &trace.chart[find_chart(id)];
            if(now % tc->st->update_every == 0)
                collect(tc, values, now);
        }
    }

    // a thread of the Agent does this every second; without it the host never counts as online, and health skips it
    for(size_t i = 0; i < trace.nodes; i++)
        if(trace.node[i].host)
            rrdcontext_post_process_queued_contexts(trace.node[i].host);

#ifdef ENABLE_PROMQL
    ask_promql();
    if(!trace.has_threads)
        netdata_alerts_tick();
#endif
    push_to_cloud();

    trace.second++;
    if(--trace.seconds_left <= 0) {
        json_object_put(trace.run);
        trace.run = NULL;
    }
}

bool health_trace_is_real(void) {
    return trace.is_real;
}

bool health_trace_decides_scans(void) {
    return trace.decides_scans;
}

// Without a metadata thread this is the one that saves what waits.
static void save_waiting(void) {
    if(!trace.has_metasync)
        netdata_health_save_waiting(false);
}

bool health_trace_wait(time_t next_run) {
    netdata_health_trace_states();

    netdata_health_trace_begin("sleep");
    netdata_health_trace_integer("until", next_run);
    netdata_health_trace_end();

    while((time_t)(trace.realtime_ut / USEC_PER_SEC) < next_run) {
        if(trace.run && !exit_initiated_get()) {
            play_second();
            continue;
        }

        struct json_object *step = exit_initiated_get() ? NULL : read_step();
        if(!step) {
            netdata_health_trace_data();
            return false;
        }

        play_step(step);
        save_waiting();
        json_object_put(step);
    }

    netdata_health_trace_data();
    return true;
}

// ----------------------------------------------------------------------------
// entry points

bool health_trace_open(const char *directory) {
    char filename[FILENAME_MAX + 1];
    strncpyz(trace.directory, directory, sizeof(trace.directory) - 1);

    snprintfz(filename, FILENAME_MAX, "%s/scenario.jsonl", directory);
    trace.scenario = fopen(filename, "r");
    if(!trace.scenario) {
        fprintf(stderr, "cannot read %s\n", filename);
        return false;
    }

    trace.start = read_step();
    if(!trace.start || strcmp(member_text(trace.start, "do", ""), "start") != 0) {
        fprintf(stderr, "the first step of %s/scenario.jsonl has to be 'start'\n", directory);
        return false;
    }

    set_clock((usec_t)member_int(trace.start, "at", 1700000000) * USEC_PER_SEC, 86400 * USEC_PER_SEC);
    netdata_start_time = now_realtime_sec();
    default_rrd_history_entries = (int)member_int(trace.start, "history", 3600);
    // a build without DBengine reads it again
    inicfg_set_duration_seconds(&netdata_config, CONFIG_SECTION_DB, "retention", default_rrd_history_entries);
    return true;
}

// SQLite reads the clock of the system
static void sql_unixepoch(sqlite3_context *context, int argc __maybe_unused, sqlite3_value **argv __maybe_unused) {
    sqlite3_result_int64(context, now_realtime_sec());
}

// The end of the Agent: the alerts go, and that is no event. An entry that something still holds would never leave memory.
static void play_exit(void) {
    exit_initiated_set(EXIT_REASON_API_QUIT);
    for(size_t node = 0; node < trace.nodes; node++) {
        RRDHOST *host = trace.node[node].host;
        if(!host)
            continue;

        if(netdata_health_is_open(host->health_engine))
            health_rust_close(host);
        // with what the database refused
        health_rust_free(host);
    }

    // an Agent that is told to end leaves the scripts that still run, with their entries
    if(!trace.stop && netdata_health_log_memory())
        fatal("HEALTH TRACE: %zu bytes of the log are still held", netdata_health_log_memory());
}

int health_trace_run(void) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/health.d", trace.directory);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, "health config", filename);
    snprintfz(filename, FILENAME_MAX, "%s/alerts.d", trace.directory);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, "alerts config", filename);
    snprintfz(filename, FILENAME_MAX, "%s/stock.d", trace.directory);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock health config", filename);
    inicfg_set(&netdata_config, CONFIG_SECTION_HEALTH, "enable stock health configuration", access(filename, F_OK) == 0 ? "yes" : "no");
    if(!inicfg_exists(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm"))
        inicfg_set(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm", "/bin/true");

    // what the Agent sets up before health starts
    nd_web_api_init();
    nrpc_inflight_calls_create();
    // what an earlier run of the scenario in this directory changed
    dyncfg_init(true);
    health_set_silencers_file();

    // the common code of the unit tests turns these off or on; the engine has to run as it does in the Agent
    unittest_running = false;
    netdata_health_switch(true);
    netdata_health_switch_host(localhost->health_engine, true);

    // until then the API refuses some questions
    netdata_ready_store(true);

    if(!netdata_health_trace_open(nd_bytes_of_text(trace.directory), member_int(trace.start, "same_numbers", 0))) {
        fprintf(stderr, "cannot write %s/trace.jsonl\n", trace.directory);
        return 1;
    }

    aclk_init_rx_msg_handlers();
    trace.node[trace.nodes++].host = localhost;
    health_trace_enabled = true;

    play_host_labels(trace.start);
    trace.save = member_int(trace.start, "save", 0);
    bool is_file = member_int(trace.start, "file", 0);
    const char *metasync = member_text(trace.start, "metasync", NULL);
    trace.has_metasync = metasync != NULL;
    trace.decides_scans = metasync && strcmp(metasync, "steps") == 0;
    bool restart = member_int(trace.start, "restart", 0);
    bool pause __maybe_unused = member_int(trace.start, "pause", 0);
    json_object_put(trace.start);

    if(is_file) {
        // what the Agent opens; it stays from run to run
        sqlite3_close_v2(db_meta);
        if(sql_init_meta_database(DB_CHECK_NONE, 0) != 0) {
            fprintf(stderr, "cannot open the database in %s\n", netdata_configured_cache_dir);
            return 1;
        }
        // it was stored in the database that is closed now
        store_host_info_and_metadata(localhost);
    }

    if(sqlite3_create_function(db_meta, "unixepoch", 0, SQLITE_UTF8, NULL, sql_unixepoch, NULL, NULL) != SQLITE_OK) {
        fprintf(stderr, "cannot set the clock of SQLite\n");
        return 1;
    }

    if(restart && !is_file && !copy_database(false))
        return 1;

    if(trace.has_metasync) {
#ifdef ENABLE_DBENGINE
        // nobody started it, and the thread would ask it whether a deleted dimension has data
        dbengine_enabled = false;
#endif
        metadata_sync_init();
    }

    health_plugin_init();
    save_waiting();
    // for the tests; not in the trace, which is the same as that of the C engine
    fprintf(stderr, "alert engine: rust\n");
    netdata_health_trace_settings(restart);
    netdata_health_trace_rules();
#ifdef ENABLE_PROMQL
    alert_rules_load(NULL);
    if(pause)
        netdata_alerts_pause();
#endif

    health_main(NULL);
    run_threads(false);
#ifdef ENABLE_PROMQL
    netdata_alerts_stop();
#endif
    nd_thread_join(trace.stop);
    if(trace.has_metasync)
        metadata_sync_shutdown();

    netdata_health_trace_saved();
    play_exit();
    health_trace_enabled = false;
    if(trace.save && !copy_database(true))
        return 1;

    netdata_health_trace_close();
    fclose(trace.scenario);
    dyncfg_shutdown();
    unittest_running = true;
    return 0;
}

#endif // NETDATA_HEALTH_TRACE
