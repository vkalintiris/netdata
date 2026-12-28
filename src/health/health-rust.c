// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert engine in Rust. The contract of each function that Rust calls (nd_health_*) is in
// src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"

void health_write_text(void *wb, nd_agent_bytes_t text) {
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

void health_rust_chart_leaves(RRDHOST *host, RRDSET_ACQUIRED *chart) {
    netdata_health_chart_leaves(host->health_engine, chart);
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

void health_rust_explain(RRDSET *st, const char *name, BUFFER *wb) {
    buffer_flush(wb);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
    buffer_json_member_add_string(wb, "variable", name);
    buffer_json_member_add_string(wb, "instance", rrdset_id(st));
    CLEAN_STRING *chart_context = rrdset_text_dup(st, &st->context);
    buffer_json_member_add_string(wb, "context", string2str(chart_context));

    netdata_health_explain(
        st->rrdhost->health_engine, st->rrdhost, st, nd_bytes_of_text(name), health_place_in(wb), health_write_text, wb);

    buffer_json_finalize(wb);
}

// ----------------------------------------------------------------------------
// who reads the alerts

netdata_health_alerts_t health_alerts_of_host(RRDHOST *host) {
    return netdata_health_alerts_of_host(host->health_engine);
}

netdata_health_alerts_t health_alerts_of_chart(RRDSET *st) {
    return netdata_health_alerts_of_chart(nd_agent_chart_health(st));
}

netdata_health_chart_counts_t health_chart_counts(RRDSET *st) {
    return netdata_health_chart_counts(nd_agent_chart_health(st));
}

netdata_health_node_counts_t health_counts(RRDHOST *host) {
    return netdata_health_counts(host->health_engine, (const uint8_t (*)[16])&host->host_id.uuid);
}

netdata_health_versions_t health_versions(RRDHOST *host) {
    return netdata_health_versions(host->health_engine, (const uint8_t (*)[16])&host->host_id.uuid);
}

// ----------------------------------------------------------------------------
// what the engine asks of the Agent

uint64_t nd_health_clock_us(void) {
    return now_realtime_usec();
}

uint64_t nd_health_monotonic_us(void) {
    return now_monotonic_usec();
}

bool nd_health_agent_ends(void) {
    return exit_initiated_get() || nd_thread_signaled_to_cancel();
}

void nd_health_clean_label(nd_agent_bytes_t text, netdata_health_text_visitor_t visit, void *context) {
    char clean[RRDLABELS_MAX_NAME_LENGTH];
    CLEAN_CHAR_P *name = strndupz((const char *)text.data, text.len);
    size_t length = rrdlabels_sanitize_name(clean, name, sizeof(clean));
    visit(context, nd_bytes_of(clean, length));
}

void nd_health_query(const netdata_health_lookup_t *lookup, RRDSET *chart, void *scratch, netdata_health_answer_t *answer) {
    worker_is_busy(NETDATA_HEALTH_JOB_QUERY);

    // the result of the previous query is not used any more
    onewayalloc_reset(scratch);

    int is_empty = 0;
    time_t after = answer->after, before = answer->before;
    answer->status = rrdset2value_api_v1_with_owa(scratch,
                                  chart, NULL, &answer->value, lookup->dimensions, 1,
                                  lookup->after, lookup->before,
                                  time_grouping_txt2id(lookup->time_group), *lookup->condition ? lookup->condition : NULL,
                                  0, lookup->options | RRDR_OPTION_SELECTED_TIER,
                                  &after, &before,
                                  NULL, NULL, NULL,
                                  &is_empty, NULL, 0, 0,
                                  QUERY_SOURCE_HEALTH, STORAGE_PRIORITY_SYNCHRONOUS);

    answer->is_empty = is_empty;
    answer->after = after;
    answer->before = before;

    worker_is_busy(NETDATA_HEALTH_JOB_EVALUATION);
}

// ----------------------------------------------------------------------------
// the scenario of a test

#ifdef NETDATA_RUST_AGENT_TESTS
#ifndef NETDATA_HEALTH_TRACE
void nd_health_play_pause(void) { }

void nd_health_play_told(nd_agent_bytes_t alert __maybe_unused) { }

double nd_health_play_dimension(size_t chart __maybe_unused, size_t dimension __maybe_unused, nd_agent_reading_t reading __maybe_unused) {
    return NAN;
}
#endif

bool nd_health_play_has_real_time(void) {
#ifdef NETDATA_HEALTH_TRACE
    return !health_trace_enabled || health_trace_is_real();
#else
    return true;
#endif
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
