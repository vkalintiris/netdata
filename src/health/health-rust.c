// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert engine in Rust. The contract of each function that Rust calls (nd_health_*) is in
// src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"
#include "netdata-health-engine.h"

static netdata_health_bytes_t bytes_of(const char *text) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)text, .len = text ? strlen(text) : 0 };
}

static netdata_health_bytes_t bytes_of_string(STRING *string) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)string2str(string), .len = string_strlen(string) };
}

STRING *health_string_of(netdata_health_bytes_t text) {
    return text.len ? string_strndupz((const char *)text.data, text.len) : NULL;
}

// ----------------------------------------------------------------------------
// the engine of a host

void health_rust_open(RRDHOST *host) {
    if(!host->health_engine)
        // the API may read it at the same time
        __atomic_store_n(&host->health_engine, netdata_health_new((const uint8_t (*)[16])&host->host_id.uuid), __ATOMIC_RELEASE);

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

void health_rust_attach(RRDSET *st, STRING *name) {
    netdata_health_attach(st->rrdhost->health_engine, st->rrdhost, st, bytes_of_string(name));
}

void health_rust_detach_chart(RRDSET *st) {
    netdata_health_detach_chart(st->rrdhost->health_engine, st->rrdhost, st);
}

void health_rust_detach_name(RRDHOST *host, STRING *name) {
    netdata_health_detach_name(host->health_engine, host, bytes_of_string(name));
}

void health_rust_detach_all(RRDHOST *host) {
    netdata_health_detach_all(host->health_engine, host, false);
}

void health_rust_pass(RRDHOST *host, time_t now, time_t *next_run, ONEWAYALLOC *owa) {
    time_t next = netdata_health_pass(host->health_engine, host, now, owa);
    if(next && *next_run > next)
        *next_run = next;
}

void nd_health_show_counts(RRDHOST *host, const netdata_health_counts_t *counts) {
    struct health_alert_status_counts *shown = &host->health.alert_status_snapshot.counts;
    uint64_t *generation = &host->health.alert_status_snapshot.generation;

    // odd while the counts change, see rrdhost_alert_status_snapshot_read(). Only the health thread writes
    uint64_t changing = __atomic_add_fetch(generation, 1, __ATOMIC_ACQ_REL);

    __atomic_store_n(&shown->clear, counts->clear, __ATOMIC_RELAXED);
    __atomic_store_n(&shown->warning, counts->warning, __ATOMIC_RELAXED);
    __atomic_store_n(&shown->critical, counts->critical, __ATOMIC_RELAXED);
    __atomic_store_n(&shown->undefined, counts->undefined, __ATOMIC_RELAXED);
    __atomic_store_n(&shown->uninitialized, counts->uninitialized, __ATOMIC_RELAXED);

    __atomic_store_n(&host->health.alert_status_snapshot.valid, 1, __ATOMIC_RELEASE);
    __atomic_store_n(generation, changing + 1, __ATOMIC_RELEASE);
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
    buffer_json_member_add_string(wb, "context", rrdset_context(st));

    size_t before = buffer_strlen(wb);
    netdata_health_explain(__atomic_load_n(&st->rrdhost->health_engine, __ATOMIC_ACQUIRE), st->rrdhost, st, bytes_of(name), add_meaning, wb);
    if(buffer_strlen(wb) == before)
        buffer_json_member_add_boolean(wb, "found", false);

    buffer_json_finalize(wb);
}

// ----------------------------------------------------------------------------
// what the engine asks of the host

bool nd_health_goes_on(RRDHOST *host) {
    return service_running(SERVICE_HEALTH) && rrdhost_should_run_health(host);
}

bool nd_health_host_stays(RRDHOST *host) {
    return rrdcalc_caller_owns_host(host);
}

void nd_health_host_name(RRDHOST *host, netdata_health_text_visitor_t visit, void *context) {
    RRDHOST_IDENTITY identity = rrdhost_identity_acquire(host);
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

netdata_health_chart_state_t nd_health_chart_state(RRDSET *chart) {
    return (netdata_health_chart_state_t){
        .every = chart->update_every,
        .labels_version = rrdlabels_version(chart->rrdlabels),
        .last = chart->last_collected_time.tv_sec,
        .samples = chart->counter_done,
        .is_obsolete = rrdset_flag_check(chart, RRDSET_FLAG_OBSOLETE),
    };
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

netdata_health_answer_t nd_health_query(RRDCALC *alert, RRDSET *chart, void *scratch) {
    // the result of the previous query is not used any more
    onewayalloc_reset(scratch);

    int is_null = 0;
    int code = health_query_alert(alert, chart, scratch, &is_null);
    worker_is_busy(WORKER_HEALTH_JOB_CALC_EVAL);
    return (netdata_health_answer_t){
        .has_failed = code != HTTP_RESP_OK,
        .is_empty = is_null,
        .value = alert->value,
        .after = alert->db_after,
        .before = alert->db_before,
    };
}

// ----------------------------------------------------------------------------
// the picture of an alert

RRDCALC *nd_health_make(RRDHOST *host, RRDSET *chart, RRD_ALERT_CONFIG *config, uint32_t number) {
    return rrdcalc_make(host, chart, config, number);
}

void nd_health_units(RRDCALC *alert, netdata_health_text_visitor_t visit, void *context) {
    visit(context, bytes_of_string(alert->config.units));
}

// ----------------------------------------------------------------------------
// messages

void nd_health_sender(RRDHOST *host, netdata_health_sender_visitor_t visit, void *context) {
    if(!host)
        host = localhost;

    netdata_health_sender_t sender = {
        .script = bytes_of_string(health_globals.config.default_exec),
        .is_summary_used = health_globals.config.use_summary_for_notifications,
        .registry_hostname = bytes_of(rrdhost_registry_hostname(host)),
        .machine_guid = bytes_of(host->machine_guid),
        .own_registry_hostname = bytes_of(rrdhost_registry_hostname(localhost)),
        .user_directory = bytes_of(netdata_configured_user_config_dir),
    };
    visit(context, &sender);
}

int32_t nd_health_time_limit(void) {
    return health_globals.config.notification_execution_timeout_seconds;
}

static void copy_text(void *context, netdata_health_bytes_t text) {
    *(char **)context = strndupz((const char *)text.data, text.len);
}

char *health_edit_command_from_source(const char *source) {
    char *command = NULL;
    netdata_health_edit_command(bytes_of(source), bytes_of(netdata_configured_user_config_dir),
                                bytes_of(rrdhost_registry_hostname(localhost)), copy_text, &command);
    return command;
}

// ----------------------------------------------------------------------------

void nd_health_unmake(RRDHOST *host, RRDCALC *alert) {
    rrdcalc_unmake(host, alert);
}

void nd_health_set_texts(RRDCALC *alert, netdata_health_bytes_t summary, netdata_health_bytes_t info) {
    rrdcalc_set_texts(alert, health_string_of(summary), health_string_of(info));
}

static void log_change_of_silence(RRDHOST *host, RRDCALC *rc, uint32_t old_flags) {
    if(!((old_flags ^ rc->run_flags) & (RRDCALC_FLAG_DISABLED | RRDCALC_FLAG_SILENCED)))
        return;

    netdata_log_info(
        "Alarm silencing changed for host '%s' alarm '%s': Disabled %s->%s Silenced %s->%s",
        rrdhost_hostname(host),
        rrdcalc_name(rc),
        (old_flags & RRDCALC_FLAG_DISABLED) ? "true" : "false",
        (rc->run_flags & RRDCALC_FLAG_DISABLED) ? "true" : "false",
        (old_flags & RRDCALC_FLAG_SILENCED) ? "true" : "false",
        (rc->run_flags & RRDCALC_FLAG_SILENCED) ? "true" : "false");
}

void nd_health_publish(
    RRDHOST *host, RRDCALC *alert, const netdata_health_alert_state_t *state, const netdata_health_recorded_t *event) {
    RRDCALC *rc = alert;
    uint32_t old_flags = rc->run_flags;

    rc->status = state->status;
    rc->old_status = state->old_status;
    rc->run_flags = state->flags;
    rc->value = state->value;
    rc->old_value = state->old_value;
    rc->last_status_change = state->changed;
    rc->last_status_change_value = state->changed_value;
    rc->last_updated = state->updated;
    rc->next_update = state->next;
    rc->db_after = state->after;
    rc->db_before = state->before;
    rc->delay_up_to_timestamp = state->delay_until;
    rc->delay_up_current = state->delay_up;
    rc->delay_down_current = state->delay_down;
    rc->delay_last = state->last_delay;
    rc->last_repeat = state->last_repeat;
    rc->times_repeat = state->repeats;

    log_change_of_silence(host, rc, old_flags);

    if(event) {
        nd_uuid_t transition;
        memcpy(transition, event->transition, sizeof(transition));
        rrdcalc_runtime_snapshot_publish(rc, event->global_id, &transition);
    }
    else
        rrdcalc_runtime_snapshot_publish(rc, 0, NULL);
}

// ----------------------------------------------------------------------------
// the trace of a test

#ifdef NETDATA_RUST_AGENT_TESTS
void nd_health_trace_variable(
    RRDCALC *alert __maybe_unused, const char *name __maybe_unused, double value __maybe_unused,
    const char *source __maybe_unused, RRDSET *chart __maybe_unused) {
    HEALTH_TRACE(variable(alert, name, value, source, chart));
}

void nd_health_trace_expression(
    RRDCALC *alert __maybe_unused, const char *part __maybe_unused, double value __maybe_unused,
    const char *error __maybe_unused) {
    HEALTH_TRACE(expression(alert, part, value, error));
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
#endif
