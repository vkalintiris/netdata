// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert engine in Rust. The contract of each function that Rust calls (nd_health_*) is in
// src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"

static netdata_health_bytes_t bytes_of_string(STRING *string) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)string2str(string), .len = string_strlen(string) };
}

STRING *health_string_of(netdata_health_bytes_t text) {
    return text.len ? string_strndupz((const char *)text.data, text.len) : NULL;
}

void health_write_text(void *wb, netdata_health_bytes_t text) {
    buffer_memcat(wb, text.data, text.len);
}

netdata_health_place_t health_place_in(BUFFER *wb) {
    BUFFER_JSON_NODE *object = &wb->json.stack[wb->json.depth];
    netdata_health_place_t place = {
        .depth = (size_t)wb->json.depth + 1,
        .has_members = object->count,
        .has_lines = !(wb->json.options & BUFFER_JSON_OPTIONS_MINIFY),
    };
    // what C writes after it needs a comma
    object->count++;
    return place;
}

// ----------------------------------------------------------------------------
// the engine of a host

void health_rust_open(RRDHOST *host) {
    if(!host->health_engine)
        host->health_engine = netdata_health_new((const uint8_t (*)[16])&host->host_id.uuid);

    netdata_health_open(host->health_engine);
}

void health_rust_close(RRDHOST *host) {
    if(host->health_engine)
        netdata_health_detach_all(host->health_engine, host, true);
}

void health_rust_free(RRDHOST *host) {
    netdata_health_free(host->health_engine);
    host->health_engine = NULL;
}

void health_rust_chart_leaves(RRDSET *st, const DICTIONARY_ITEM *item) {
    netdata_health_chart_leaves(st->rrdhost->health_engine, st, item);
}

void health_rust_end_left(RRDHOST *host) {
    netdata_health_end_left(host->health_engine, host);
}

void health_rust_chart_goes(RRDSET *st) {
    if(!st->health)
        return;

    netdata_health_chart_goes(st->health);
    st->health = NULL;
}

void health_rust_disconnected(RRDHOST *host) {
    netdata_health_detach_all(host->health_engine, host, false);

    // The alerts are gone, so they have to be made again when the child is back. It sends its charts again then, but health hears of
    // a chart only when something in it changed. Nobody takes these notes while the child is away: the caller has cleared
    // RRDHOST_FLAG_COLLECTOR_ONLINE.
    RRDSET *st;
    rrdset_foreach_read(st, host) {
        health_chart_changed(st);
    }
    rrdset_foreach_done(st);
}

// The flag of the chart first: who takes the notes begins with that of the host, so that none is lost.
static void note_change(RRDSET *st, RRDSET_FLAGS flag) {
    rrdset_flag_set(st, flag);
    netdata_health_chart_changed(st->rrdhost->health_engine);
}

void health_chart_changed(RRDSET *st) {
    note_change(st, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION);
}

void health_chart_relabeled(RRDSET *st) {
    note_change(st, RRDSET_FLAG_PENDING_LABEL_RECHECK);
}

netdata_health_chart_changes_t nd_health_take_changes(RRDSET *chart) {
    RRDSET_FLAGS flags = rrdset_flag_set_and_clear(
        chart, 0, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION | RRDSET_FLAG_PENDING_LABEL_RECHECK);
    return (netdata_health_chart_changes_t){
        .is_new = flags & RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION,
        .is_relabeled = flags & RRDSET_FLAG_PENDING_LABEL_RECHECK,
    };
}

static void add_meaning(void *context, const netdata_health_meaning_t *meaning) {
    BUFFER *wb = context;
    CLEAN_STRING *source = health_string_of(meaning->source), *chart = health_string_of(meaning->chart), *of = health_string_of(meaning->context);

    buffer_json_member_add_boolean(wb, "found", true);
    buffer_json_member_add_double(wb, "value", meaning->value);
    buffer_json_member_add_object(wb, "source");
    {
        buffer_json_member_add_string(wb, "description", string2str(source));
        buffer_json_member_add_string(wb, "instance", string2str(chart));
        buffer_json_member_add_string(wb, "context", string2str(of));
        buffer_json_member_add_uint64(wb, "candidates", meaning->candidates);
    }
    buffer_json_object_close(wb); // source
}

void health_rust_explain(RRDSET *st, const char *name, BUFFER *wb) {
    buffer_flush(wb);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
    buffer_json_member_add_string(wb, "variable", name);
    buffer_json_member_add_string(wb, "instance", rrdset_id(st));
    CLEAN_STRING *chart_context = rrdset_text_dup(st, &st->context);
    buffer_json_member_add_string(wb, "context", string2str(chart_context));

    size_t before = buffer_strlen(wb);
    netdata_health_explain(st->rrdhost->health_engine, st->rrdhost, st, health_bytes_of(name), add_meaning, wb);
    if(buffer_strlen(wb) == before)
        buffer_json_member_add_boolean(wb, "found", false);

    buffer_json_finalize(wb);
}

// ----------------------------------------------------------------------------
// who reads the alerts

netdata_health_alerts_t health_alerts_of_host(RRDHOST *host) {
    return netdata_health_alerts_of_host(host->health_engine);
}

netdata_health_alerts_t health_alerts_of_chart(RRDSET *st) {
    return netdata_health_alerts_of_chart(nd_health_shown_chart(st));
}

netdata_health_chart_counts_t health_chart_counts(RRDSET *st) {
    return netdata_health_chart_counts(nd_health_shown_chart(st));
}

netdata_health_node_counts_t health_counts(RRDHOST *host) {
    return netdata_health_counts(host->health_engine, (const uint8_t (*)[16])&host->host_id.uuid);
}

netdata_health_versions_t health_versions(RRDHOST *host) {
    return netdata_health_versions(host->health_engine, (const uint8_t (*)[16])&host->host_id.uuid);
}

const netdata_health_chart_t *nd_health_shown_chart(RRDSET *chart) {
    return __atomic_load_n(&chart->health, __ATOMIC_ACQUIRE);
}

void nd_health_set_shown_chart(RRDSET *chart, const netdata_health_chart_t *shown) {
    __atomic_store_n(&chart->health, shown, __ATOMIC_RELEASE);
}

// ----------------------------------------------------------------------------
// what the engine asks of the host

bool nd_health_goes_on(RRDHOST *host) {
    return service_running(SERVICE_HEALTH) && rrdhost_should_run_health(host);
}

extern __thread bool is_health_thread;

// A child that went offline while the health thread was looking up the number of an alert has had its alerts deleted already:
// health_rust_disconnected() takes the lock of the engine after the online flag is cleared. Only the atomic flag: the full
// eligibility check takes the receiver lock, which can wait on network I/O.
// This pass may already have taken the notes that were made for the time when it is back: make them again, or a child that
// re-sends identical charts gets no alerts.
bool nd_health_gets_alerts(RRDHOST *host, RRDSET *chart) {
    if(!rrdset_flag_check(chart, RRDSET_FLAG_INDEXED_ID))
        return false;

    if(!is_health_thread || rrdhost_flag_check(host, RRDHOST_FLAG_COLLECTOR_ONLINE))
        return true;

    health_chart_changed(chart);
    return false;
}

void nd_health_let_go_of_chart(RRDHOST *host, const DICTIONARY_ITEM *chart) {
    dictionary_acquired_item_release(host->rrdset_root_index, chart);
}

void nd_health_host_name(RRDHOST *host, netdata_health_text_visitor_t visit, void *context) {
    RRDHOST_IDENTITY identity = rrdhost_identity_acquire(host ? host : localhost);
    visit(context, bytes_of_string(identity.hostname));
    rrdhost_identity_release(&identity);
}

struct label_visit {
    netdata_health_label_visitor_t visit;
    void *context;
};

static int visit_label(STRING *name, STRING *value, RRDLABEL_SRC ls __maybe_unused, void *data) {
    struct label_visit *to = data;
    to->visit(to->context, bytes_of_string(name), bytes_of_string(value));
    return 1;
}

// The caller holds the lock of the hosts.
static RRDHOST *find_node(netdata_health_bytes_t guid) {
    char text[UUID_STR_LEN] = "";
    if(guid.len >= sizeof(text))
        return NULL;

    memcpy(text, guid.data, guid.len);
    return rrdhost_find_by_guid(text);
}

void nd_health_node(netdata_health_bytes_t guid, netdata_health_node_visitor_t visit, void *context) {
    rrd_rdlock();
    RRDHOST *host = find_node(guid);
    RRDHOST_IDENTITY identity = { 0 };
    ND_UUID cloud_id = { 0 };
    if(host) {
        identity = rrdhost_identity_acquire(host);
        cloud_id = host->node_id;
    }
    rrd_rdunlock();
    if(!host)
        return;

    visit(context, health_bytes_of(string2str(identity.hostname)), &cloud_id.uuid);
    rrdhost_identity_release(&identity);
}

void nd_health_host_labels(RRDHOST *host, netdata_health_label_visitor_t visit, void *context) {
    rrdlabels_walkthrough_read_string(host->rrdlabels, visit_label, &(struct label_visit){ visit, context });
}

void nd_health_chart_labels(RRDSET *chart, netdata_health_label_visitor_t visit, void *context) {
    rrdlabels_walkthrough_read_string(chart->rrdlabels, visit_label, &(struct label_visit){ visit, context });
}

size_t nd_health_common_labels(RRDSET *a, RRDSET *b) {
    return rrdlabels_common_count(a->rrdlabels, b->rrdlabels);
}

void nd_health_chart_texts(RRDSET *chart, netdata_health_chart_texts_visitor_t visit, void *context) {
    STRING *name = rrdset_text_dup(chart, &chart->name);
    STRING *chart_context = rrdset_text_dup(chart, &chart->context);
    STRING *family = rrdset_text_dup(chart, &chart->family);

    visit(context, &(netdata_health_chart_texts_t){
        .id = bytes_of_string(chart->id), // never changes
        .name = bytes_of_string(name),
        .context = bytes_of_string(chart_context),
        .family = bytes_of_string(family),
    });

    string_freez(name);
    string_freez(chart_context);
    string_freez(family);
}

void nd_health_clean_label(netdata_health_bytes_t text, netdata_health_text_visitor_t visit, void *context) {
    char clean[RRDLABELS_MAX_NAME_LENGTH];
    CLEAN_CHAR_P *name = strndupz((const char *)text.data, text.len);
    size_t length = rrdlabels_sanitize_name(clean, name, sizeof(clean));
    visit(context, (netdata_health_bytes_t){ .data = (const uint8_t *)clean, .len = length });
}

void nd_health_chart_units(RRDSET *chart, netdata_health_text_visitor_t visit, void *context) {
    CLEAN_STRING *units = rrdset_text_dup(chart, &chart->units);
    visit(context, bytes_of_string(units));
}

netdata_health_chart_state_t nd_health_chart_state(RRDSET *chart) {
    return (netdata_health_chart_state_t){
        .every = chart->update_every,
        .labels_version = rrdlabels_version(chart->rrdlabels),
        .last = chart->last_collected_time.tv_sec,
        .samples = chart->counter_done,
        .is_obsolete = rrdset_flag_check(chart, RRDSET_FLAG_OBSOLETE),
    };
}

netdata_health_node_state_t nd_health_node_state(RRDHOST *host) {
    rrdhost_receiver_lock(host);
    time_t connected = host->stream.rcv.status.last_connected;
    rrdhost_receiver_unlock(host);

    return (netdata_health_node_state_t){
        .guid = health_bytes_of(host->machine_guid),
        .is_own = host == localhost,
        .is_online = rrdhost_flag_check(host, RRDHOST_FLAG_COLLECTOR_ONLINE) &&
                     !rrdhost_flag_check(host, RRDHOST_FLAG_ORPHAN) &&
                     rrdhost_ingestion_status(host) == RRDHOST_INGEST_STATUS_ONLINE,
        .online_since = rrdhost_is_local(host) ? netdata_start_time : connected,
        .is_loaded = __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) == RRD_CONTEXT_LOAD_COMPLETE,
        .has_cloud_id = !UUIDiszero(host->node_id),
    };
}

bool nd_health_chart(netdata_health_bytes_t guid, netdata_health_bytes_t id, netdata_health_chart_state_t *state) {
    rrd_rdlock();
    RRDHOST *host = find_node(guid);
    if(host && !rrdhost_pin_try(host))
        host = NULL;
    rrd_rdunlock();
    if(!host)
        return false;

    CLEAN_CHAR_P *text = strndupz((const char *)id.data, id.len);
    RRDSET_ACQUIRED *rsa = rrdset_find_and_acquire(host, text, true);
    if(rsa) {
        *state = nd_health_chart_state(rrdset_acquired_to_rrdset(rsa));
        rrdset_acquired_release(rsa);
    }
    rrdhost_pin_release(host);
    return rsa != NULL;
}

void nd_health_chart_stored(RRDSET *chart, int64_t *first, int64_t *last) {
    *first = rrdset_first_entry_s(chart);
    *last = rrdset_last_entry_s(chart);
}

bool nd_health_dimension(RRDSET *chart, netdata_health_bytes_t name, netdata_health_reading_t reading, double *value) {
    STRING *wanted = health_string_of(name);
    bool found = false;

    RRDDIM *rd;
    dfe_start_read(chart->rrddim_root_index, rd) {
        if(rd->id != wanted && rd->name != wanted)
            continue;

        switch(reading) {
            case NETDATA_HEALTH_READING_STORED:
                *value = (NETDATA_DOUBLE)rd->collector.last_stored_value;
                break;

            case NETDATA_HEALTH_READING_COLLECTED:
                *value = rrddim_last_collected_as_double(rd);
                break;

            case NETDATA_HEALTH_READING_COLLECTED_AT:
                *value = (NETDATA_DOUBLE)rd->collector.last_collected_time.tv_sec;
                break;
        }
        found = true;
        break;
    }
    dfe_done(rd);

    string_freez(wanted);
    return found;
}

bool nd_health_chart_variable(RRDSET *chart, netdata_health_bytes_t name, double *value) {
    STRING *variable = health_string_of(name);
    bool found = rrdvar_get_custom_chart_variable_value(chart, variable, value);
    string_freez(variable);
    return found;
}

bool nd_health_host_variable(RRDHOST *host, netdata_health_bytes_t name, double *value) {
    STRING *variable = health_string_of(name);
    bool found = rrdvar_get_custom_host_variable_value(host, variable, value);
    string_freez(variable);
    return found;
}

struct chart_visit {
    netdata_health_chart_visitor_t visit;
    void *context;
};

static int visit_chart(RRDSET *st, void *data) {
    struct chart_visit *to = data;
    to->visit(to->context, st);
    return 1;
}

void nd_health_charts_of(RRDHOST *host, const char *name, netdata_health_chart_visitor_t visit, void *context) {
    RRDSET_ACQUIRED *rsa = rrdset_find_and_acquire(host, name, false);
    if(rsa) {
        visit(context, rrdset_acquired_to_rrdset(rsa));
        rrdset_acquired_release(rsa);
    }

    rrdcontext_foreach_instance_with_rrdset_in_context(host, name, visit_chart, &(struct chart_visit){ visit, context });
}

// The query of the lookup of a rule. Returns 200 if it worked; what it does not write to answer stays.
static int query_lookup(const netdata_health_lookup_t *lookup, RRDSET *st, ONEWAYALLOC *owa, netdata_health_answer_t *answer) {
    // the condition as the user wrote it; only the groupings
    // that take a bare number still need formatting
    char group_options_buf[100];
    const char *group_options = *lookup->condition ? lookup->condition : NULL;
    const RRDR_TIME_GROUPING time_group = time_grouping_txt2id(lookup->time_group);
    if(!group_options) {
        switch(time_group) {
            case RRDR_GROUPING_PERCENTILE:
            case RRDR_GROUPING_TRIMMED_MEAN:
            case RRDR_GROUPING_TRIMMED_MEDIAN:
                snprintfz(group_options_buf, sizeof(group_options_buf),
                          NETDATA_DOUBLE_FORMAT_AUTO,
                          lookup->operand);
                group_options = group_options_buf;
                break;

            case RRDR_GROUPING_COUNTIF:
            case RRDR_GROUPING_PERCENTAGE_OF_TIME:
            case RRDR_GROUPING_NUMBER_OF_FLAPS:
            case RRDR_GROUPING_NUMBER_OF_TIMES:
                // an alert stored before the expression column
                // existed carries only the condition/value pair
                snprintfz(group_options_buf, sizeof(group_options_buf),
                          "%s" NETDATA_DOUBLE_FORMAT_AUTO,
                          lookup->comparison,
                          lookup->operand);
                group_options = group_options_buf;
                break;

            default:
                break;
        }
    }

    int is_empty = 0;
    time_t after = answer->after, before = answer->before;
    int code = rrdset2value_api_v1_with_owa(owa,
                                  st, NULL, &answer->value, lookup->dimensions, 1,
                                  lookup->after, lookup->before, time_group, group_options,
                                  0, lookup->options | RRDR_OPTION_SELECTED_TIER,
                                  &after, &before,
                                  NULL, NULL, NULL,
                                  &is_empty, NULL, 0, 0,
                                  QUERY_SOURCE_HEALTH, STORAGE_PRIORITY_SYNCHRONOUS);

    answer->has_failed = code != HTTP_RESP_OK;
    answer->is_empty = is_empty;
    answer->after = after;
    answer->before = before;
    return code;
}

void nd_health_query(uint32_t alert __maybe_unused, const netdata_health_lookup_t *lookup, RRDSET *chart, void *scratch, netdata_health_answer_t *answer) {
    worker_is_busy(NETDATA_HEALTH_JOB_QUERY);

    // the result of the previous query is not used any more
    onewayalloc_reset(scratch);

    int code __maybe_unused = query_lookup(lookup, chart, scratch, answer);
    HEALTH_TRACE(lookup(alert, code, answer));

    worker_is_busy(NETDATA_HEALTH_JOB_EVALUATION);
}

// ----------------------------------------------------------------------------
// messages

void nd_health_sender(RRDHOST *host, netdata_health_sender_visitor_t visit, void *context) {
    if(!host)
        host = localhost;

    RRDHOST_METADATA_IDENTITY identity = rrdhost_metadata_identity_acquire(host);
    netdata_health_sender_t sender = {
        .registry_hostname = bytes_of_string(identity.registry_hostname),
        .machine_guid = health_bytes_of(host->machine_guid),
        .own_registry_hostname = health_bytes_of(rrdhost_registry_hostname(localhost)),
        .user_directory = health_bytes_of(netdata_configured_user_config_dir),
    };
    visit(context, &sender);
    rrdhost_metadata_identity_release(&identity);
}

// ----------------------------------------------------------------------------
// the trace of a test

#ifdef NETDATA_RUST_AGENT_TESTS
void nd_health_trace_variable(
    uint32_t alert __maybe_unused, const char *name __maybe_unused, double value __maybe_unused,
    const char *source __maybe_unused, RRDSET *chart __maybe_unused) {
    HEALTH_TRACE(variable(alert, name, value, source, chart));
}

void nd_health_trace_expression(
    uint32_t alert __maybe_unused, const char *part __maybe_unused, double value __maybe_unused,
    const char *error __maybe_unused) {
    HEALTH_TRACE(expression(alert, part, value, error));
}

void nd_health_trace_entry(const netdata_health_entry_t *entry __maybe_unused) {
    HEALTH_TRACE(entry(entry));
}

void nd_health_trace_notification(uint32_t entry __maybe_unused, const char *outcome __maybe_unused) {
    HEALTH_TRACE(notification(entry, outcome));
}

void nd_health_trace_message(const netdata_health_message_t *message __maybe_unused) {
    HEALTH_TRACE(message(message));
}

void nd_health_trace_last_sent(
    uint32_t entry __maybe_unused, bool has_failed __maybe_unused, bool is_found __maybe_unused, int32_t status __maybe_unused) {
    HEALTH_TRACE(last_sent(entry, has_failed, is_found, status));
}

void nd_health_trace_pass(int64_t now __maybe_unused, bool has_slept __maybe_unused) {
    HEALTH_TRACE(pass(now, has_slept));
}

void nd_health_trace_loaded(RRDHOST *host __maybe_unused) {
    HEALTH_TRACE(loaded(host));
}

void nd_health_trace_pause(void) {
    HEALTH_TRACE(pause());
}

void nd_health_trace_changed(RRDSET *chart __maybe_unused, bool is_relabeled __maybe_unused) {
    HEALTH_TRACE(changed(chart, is_relabeled));
}

netdata_health_scenario_t nd_health_play_until(int64_t time __maybe_unused) {
#ifdef NETDATA_HEALTH_TRACE
    if(health_trace_enabled) {
        if(!health_trace_is_real())
            netdata_health_wait_for_scripts();

        return health_trace_wait(time) ? NETDATA_HEALTH_SCENARIO_GOES : NETDATA_HEALTH_SCENARIO_ENDED;
    }
#endif
    return NETDATA_HEALTH_SCENARIO_NONE;
}
#endif
