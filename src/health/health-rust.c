// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert engine in Rust. The contract of each function that Rust calls (nd_health_*) is in
// src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"
#include "health-alert-entry.h"
#include "health-trace.h"
#include "netdata-health-engine.h"

static netdata_health_bytes_t bytes_of(const char *text) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)text, .len = text ? strlen(text) : 0 };
}

static netdata_health_bytes_t bytes_of_string(STRING *string) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)string2str(string), .len = string_strlen(string) };
}

static STRING *string_of(netdata_health_bytes_t text) {
    return text.len ? string_strndupz((const char *)text.data, text.len) : NULL;
}

bool health_rust_is_used(void) {
    return health_globals.config.rust_engine;
}

// ----------------------------------------------------------------------------
// the rules and the silencers of all hosts

static netdata_health_rule_t rule_of(RRD_ALERT_PROTOTYPE *t) {
    RRD_ALERT_PROTOTYPE *ap = callocz(1, sizeof(*ap));
    health_prototype_copy_match_without_patterns(&ap->match, &t->match);
    health_prototype_copy_config(&ap->config, &t->config);

    const struct rrd_alert_match *am = &ap->match;
    const struct rrd_alert_config *ac = &ap->config;
    netdata_health_rule_t rule = {
        .prototype = ap,
        .name = bytes_of_string(ac->name),
        .is_template = am->is_template,
        .on = bytes_of_string(am->is_template ? am->on.context : am->on.chart),
        .host_labels = bytes_of_string(am->host_labels),
        .chart_labels = bytes_of_string(am->chart_labels),
        .summary = bytes_of_string(ac->summary),
        .info = bytes_of_string(ac->info),
        .after = ac->after,
        .before = ac->before,
        .calculation = bytes_of(expression_source(ac->calculation)),
        .warning = bytes_of(expression_source(ac->warning)),
        .critical = bytes_of(expression_source(ac->critical)),
        .every = ac->update_every,
        .no_clear_notification = ac->alert_action_options & ALERT_ACTION_OPTION_NO_CLEAR_NOTIFICATION,
        .delay_up = ac->delay_up_duration,
        .delay_down = ac->delay_down_duration,
        .delay_max = ac->delay_max_duration,
        .delay_multiplier = ac->delay_multiplier,
        .repeat_warning = ac->warn_repeat_every,
        .repeat_critical = ac->crit_repeat_every,
    };
    return rule;
}

struct rule_list {
    netdata_health_rule_t *rules;
    size_t used, size;
};

static void add_rules_of(struct rule_list *list, RRD_ALERT_PROTOTYPE *ap) {
    rw_spinlock_read_lock(&ap->_internal.rw_spinlock);
    for(RRD_ALERT_PROTOTYPE *t = ap; t; t = t->_internal.next) {
        if(list->used == list->size) {
            list->size = list->size ? list->size * 2 : 16;
            list->rules = reallocz(list->rules, list->size * sizeof(*list->rules));
        }
        list->rules[list->used++] = ap->_internal.enabled && t->match.enabled ?
            rule_of(t) : (netdata_health_rule_t){ .name = bytes_of_string(t->config.name) };
    }
    rw_spinlock_read_unlock(&ap->_internal.rw_spinlock);
}

// whoever reads the prototypes last has to be the last to hand them over
static SPINLOCK rules_spinlock = SPINLOCK_INITIALIZER;

void health_rust_rules_changed(void) {
    if(!health_rust_is_used())
        return;

    spinlock_lock(&rules_spinlock);

    struct rule_list list = { 0 };
    RRD_ALERT_PROTOTYPE *ap;
    dfe_start_read(health_globals.prototypes.dict, ap) {
        add_rules_of(&list, ap);
    }
    dfe_done(ap);

    netdata_health_set_rules(
        list.rules, list.used, bytes_of(inicfg_get(&netdata_config, CONFIG_SECTION_HEALTH, "enabled alarms", "*")));

    freez(list.rules);
    spinlock_unlock(&rules_spinlock);
}

void health_rust_rules_of_changed(STRING *name) {
    if(!health_rust_is_used())
        return;

    spinlock_lock(&rules_spinlock);

    // not the prototype of the caller: a reload may have taken it out meanwhile
    struct rule_list list = { 0 };
    const DICTIONARY_ITEM *item = dictionary_get_and_acquire_item(health_globals.prototypes.dict, string2str(name));
    if(item) {
        add_rules_of(&list, dictionary_acquired_item_value(item));
        netdata_health_set_rules_of(bytes_of_string(name), list.rules, list.used);
        dictionary_acquired_item_release(health_globals.prototypes.dict, item);
    }
    else
        netdata_health_set_rules_of(bytes_of_string(name), NULL, 0);

    freez(list.rules);
    spinlock_unlock(&rules_spinlock);
}

void health_rust_forget_rules(void) {
    netdata_health_set_rules(NULL, 0, bytes_of(NULL));
}

void nd_health_prototype_free(RRD_ALERT_PROTOTYPE *prototype) {
    health_prototype_free(prototype);
}

void health_rust_set_silencers(const struct silencers *silencers) {
    size_t count = 0;
    for(const SILENCER *s = silencers->silencers; s; s = s->next)
        count++;

    netdata_health_selector_t *selectors = count ? mallocz(count * sizeof(*selectors)) : NULL;
    size_t used = 0;
    for(const SILENCER *s = silencers->silencers; s; s = s->next)
        selectors[used++] = (netdata_health_selector_t){
            .alerts = bytes_of(s->alarms),
            .charts = bytes_of(s->charts),
            .contexts = bytes_of(s->contexts),
            .hosts = bytes_of(s->hosts),
        };

    netdata_health_silence_t silence =
        silencers->stype == STYPE_DISABLE_ALARMS          ? NETDATA_HEALTH_SILENCE_ALERTS
        : silencers->stype == STYPE_SILENCE_NOTIFICATIONS ? NETDATA_HEALTH_SILENCE_NOTIFICATIONS
                                                          : NETDATA_HEALTH_SILENCE_NONE;
    netdata_health_set_silencers(silence, silencers->all_alarms, selectors, count);
    freez(selectors);
}

// ----------------------------------------------------------------------------
// the engine of a host

void health_rust_open(RRDHOST *host) {
    if(!host->health_engine)
        // the API may read it at the same time
        __atomic_store_n(&host->health_engine, netdata_health_new(), __ATOMIC_RELEASE);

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

void health_rust_restore(RRDHOST *host) {
    if(!health_rust_is_used())
        return;

    // the lock of the engine is not taken under the lock of the log
    struct { uint32_t alert, entry; time_t due; } *left = NULL;
    size_t used = 0, size = 0;

    rw_spinlock_read_lock(&host->health_log.spinlock);

    // the newest is the first, and its prev is the oldest
    ALARM_ENTRY *newest = host->health_log.alarms;
    for(ALARM_ENTRY *ae = newest ? newest->prev : NULL; ae; ae = ae == newest ? NULL : ae->prev) {
        // the others are marked UPDATED before the first pass
        if(ae->new_status == RRDCALC_STATUS_REMOVED &&
           !atomic_flags_check(&ae->flags, HEALTH_ENTRY_FLAG_PROCESSED | HEALTH_ENTRY_FLAG_UPDATED)) {
            if(used == size) {
                size = size ? size * 2 : 16;
                left = reallocz(left, size * sizeof(*left));
            }
            left[used].alert = ae->alarm_id;
            left[used].entry = ae->unique_id;
            left[used++].due = ae->delay_up_to_timestamp;
        }
    }

    rw_spinlock_read_unlock(&host->health_log.spinlock);

    for(size_t i = 0; i < used; i++)
        netdata_health_restore(host->health_engine, left[i].alert, left[i].entry, left[i].due);

    freez(left);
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

bool health_rust_pass(RRDHOST *host, time_t now, time_t *next_run, ONEWAYALLOC *owa, struct health_alert_status_counts *counts) {
    netdata_health_outcome_t outcome = netdata_health_pass(host->health_engine, host, now, owa);
    if(!outcome.is_complete)
        return false;

    if(outcome.next && *next_run > outcome.next)
        *next_run = outcome.next;

    *counts = (struct health_alert_status_counts){
        .clear = outcome.clear,
        .warning = outcome.warning,
        .critical = outcome.critical,
        .undefined = outcome.undefined,
        .uninitialized = outcome.uninitialized,
    };
    return true;
}

static void add_meaning(void *context, const netdata_health_meaning_t *meaning) {
    BUFFER *wb = context;
    CLEAN_STRING *source = string_of(meaning->source), *chart = string_of(meaning->chart), *of = string_of(meaning->context);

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

int64_t nd_health_clock(void) {
    return now_realtime_sec();
}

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
    STRING *wanted = string_of(name);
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
    STRING *variable = string_of(name);
    bool found = rrdvar_get_custom_chart_variable_value(chart, variable, value);
    string_freez(variable);
    return found;
}

bool nd_health_host_variable(RRDHOST *host, netdata_health_bytes_t name, double *value) {
    STRING *variable = string_of(name);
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

netdata_health_known_t nd_health_find(RRDHOST *host, RRDSET *chart, RRD_ALERT_PROTOTYPE *prototype) {
    struct rrdcalc_alarm_id_prep prep;
    rrdcalc_alarm_id_prepare(host, chart->id, prototype->config.name, &prototype->config.hash_id, &prep);
    return (netdata_health_known_t){
        .is_from_log = prep.from_log,
        .alert = prep.alarm_id,
        .next_event = prep.next_event_id,
    };
}

netdata_health_made_t
nd_health_make(RRDHOST *host, RRDSET *chart, RRD_ALERT_PROTOTYPE *prototype, netdata_health_known_t known) {
    RRDCALC *rc = rrdcalc_make(host, chart, prototype, &(struct rrdcalc_alarm_id_prep){
        .ready = true,
        .from_log = known.is_from_log,
        .alarm_id = known.alert,
        .next_event_id = known.next_event,
    });
    if(!rc)
        return (netdata_health_made_t){ 0 };

    return (netdata_health_made_t){ .alert = rc, .id = rc->id, .next_event = rc->next_event_id };
}

void nd_health_unmake(RRDHOST *host, RRDCALC *alert) {
    rrdcalc_unmake(host, alert);
}

void nd_health_set_texts(RRDCALC *alert, netdata_health_bytes_t summary, netdata_health_bytes_t info) {
    rrdcalc_set_texts(alert, string_of(summary), string_of(info));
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

    health_silencers_log_change(host, rc, old_flags);

    if(event) {
        nd_uuid_t transition;
        memcpy(transition, event->transition, sizeof(transition));
        rrdcalc_runtime_snapshot_publish(rc, event->global_id, &transition);
    }
    else
        rrdcalc_runtime_snapshot_publish(rc, 0, NULL);
}

// ----------------------------------------------------------------------------
// the health log

// The entries that the messages of a pass are about: first the repetitions, which belong to this array, then entries of the
// health log, which are pinned. Only the health thread runs passes, so one array is reused.
static __thread struct {
    ALARM_ENTRY **array;
    size_t size;
    size_t used;
    size_t repetitions;
    size_t current;         // all before it are done
} kept = { 0 };

static void kept_add(ALARM_ENTRY *ae) {
    if(unlikely(kept.used == kept.size)) {
        kept.size = kept.size ? kept.size * 2 : 64;
        kept.array = reallocz(kept.array, kept.size * sizeof(*kept.array));
    }
    kept.array[kept.used++] = ae;
}

// The entry with this number, which stays the current one. NULL if the log does not have it any more.
static ALARM_ENTRY *kept_find(uint32_t entry) {
    for(size_t i = kept.current; i < kept.used; i++) {
        if(kept.array[i]->unique_id == entry) {
            kept.current = i;
            return kept.array[i];
        }
    }
    return NULL;
}

netdata_health_recorded_t nd_health_record(RRDHOST *host, RRDCALC *alert, const netdata_health_event_t *event) {
    RRDCALC *rc = alert;

    // as rrdcalc_unlink_from_rrdset()
    if(event->kind == NETDATA_HEALTH_EVENT_KIND_OUTSIDE && event->status == RRDCALC_STATUS_REMOVED && exit_initiated_get())
        return (netdata_health_recorded_t){ 0 };

    // the thread that makes or deletes a chart has no such jobs
    bool in_pass = event->kind != NETDATA_HEALTH_EVENT_KIND_OUTSIDE;
    if(in_pass)
        worker_is_busy(WORKER_HEALTH_JOB_ALARM_LOG_ENTRY);

    ALARM_ENTRY *ae = health_create_alarm_entry(
        host, rc, event->time, event->duration, event->old_value, event->value, event->old_status, event->status, event->delay,
        (event->no_clear_notification ? HEALTH_ENTRY_FLAG_NO_CLEAR_NOTIFICATION : 0) |
            (event->is_silenced ? HEALTH_ENTRY_FLAG_SILENCED : 0) |
            (event->is_repeating ? HEALTH_ENTRY_FLAG_IS_REPEATING : 0));

    // before the entry is linked: afterwards another thread may free it
    health_alarm_entry_assign_unique_id(host, ae);
    netdata_health_recorded_t recorded = { .entry = ae->unique_id, .global_id = ae->global_id };
    memcpy(recorded.transition, ae->transition_id, sizeof(recorded.transition));

    switch(event->kind) {
        case NETDATA_HEALTH_EVENT_KIND_OUTSIDE:
            health_alarm_log_add_entry(host, ae);
            break;

        case NETDATA_HEALTH_EVENT_KIND_IN_PASS:
            health_pending_saves_add(host, ae);
            health_log_alert(host, ae);
            nd_log(NDLS_DAEMON, NDLP_DEBUG,
                   "[%s]: Alert event for [%s.%s], value [%s], status [%s].",
                   rrdhost_hostname(host), ae_chart_id(ae), ae_name(ae),
                   ae_new_value_string(ae), rrdcalc_status2string(ae->new_status));
            break;

        case NETDATA_HEALTH_EVENT_KIND_REPETITION:
            health_log_alert(host, ae);
            ae->last_repeat = event->time;
            kept_add(ae);
            kept.repetitions++;
            break;
    }

    if(in_pass)
        worker_is_busy(WORKER_HEALTH_JOB_CALC_EVAL);
    return recorded;
}

struct wanted_entry {
    uint32_t entry;
    ALARM_ENTRY *found;
};

static int compare_wanted_entries(const void *a, const void *b) {
    uint32_t x = ((const struct wanted_entry *)a)->entry, y = ((const struct wanted_entry *)b)->entry;
    return (x > y) - (x < y);
}

void nd_health_keep(RRDHOST *host, const uint32_t *entries, size_t count) {
    if(!count)
        return;

    // the log is not in the order of the numbers after a restart
    struct wanted_entry *wanted = mallocz(count * sizeof(*wanted));
    for(size_t i = 0; i < count; i++)
        wanted[i] = (struct wanted_entry){ .entry = entries[i] };
    qsort(wanted, count, sizeof(*wanted), compare_wanted_entries);

    rw_spinlock_read_lock(&host->health_log.spinlock);
    size_t left = count;
    for(ALARM_ENTRY *ae = host->health_log.alarms; ae && left; ae = ae->next) {
        struct wanted_entry key = { .entry = ae->unique_id };
        struct wanted_entry *w = bsearch(&key, wanted, count, sizeof(*wanted), compare_wanted_entries);
        if(w && !w->found) {
            __atomic_add_fetch(&ae->pending_save_count, 1, __ATOMIC_RELAXED);
            w->found = ae;
            left--;
        }
    }
    rw_spinlock_read_unlock(&host->health_log.spinlock);

    // in the order of the messages, so that kept_find() goes through them once
    for(size_t i = 0; i < count; i++) {
        struct wanted_entry key = { .entry = entries[i] };
        struct wanted_entry *w = bsearch(&key, wanted, count, sizeof(*wanted), compare_wanted_entries);
        if(w->found)
            kept_add(w->found);
    }
    freez(wanted);
}

void nd_health_save(RRDHOST *host) {
    health_pending_saves_drain(host);
}

int32_t nd_health_last_sent(RRDHOST *host, uint32_t entry) {
    const int32_t none = -3;

    ALARM_ENTRY *ae = kept_find(entry);
    RRDCALC_STATUS status = none;
    if(!ae || health_notification_last_sent(host, ae, &status) != 1)
        return none;

    return status;
}

void nd_health_not_sent(RRDHOST *host, uint32_t entry, const char *reason) {
    ALARM_ENTRY *ae = kept_find(entry);
    if(ae)
        health_notification_not_sent(host, ae, reason);
}

void nd_health_send(RRDHOST *host, uint32_t entry, const netdata_health_message_t *message) {
    ALARM_ENTRY *ae = kept_find(entry);
    if(!ae)
        return;

    health_notification_send(host, ae, &(struct health_notification){
        .expression = message->expression,
        .error = message->log,
        .raised_for = message->raised_for,
        .warnings = message->warning_count,
        .criticals = message->critical_count,
        .other_warnings = message->warnings,
        .other_criticals = message->criticals,
    });

    // nobody waits for the script of a repetition later
    if(kept.current < kept.repetitions && atomic_flags_check(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS))
        health_alarm_wait_for_execution(ae);
}

void nd_health_end_pass(RRDHOST *host __maybe_unused) {
    for(size_t i = 0; i < kept.used; i++) {
        ALARM_ENTRY *ae = kept.array[i];
        if(i < kept.repetitions) {
            internal_fatal(atomic_flags_check(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS),
                           "HEALTH: a repetition is freed while its script runs");
            health_alarm_log_free_one_nochecks_nounlink(ae);
        }
        else
            // release: the last use of this entry above happens before whoever frees it sees the pin drop
            __atomic_sub_fetch(&ae->pending_save_count, 1, __ATOMIC_RELEASE);
    }

    kept.used = 0;
    kept.repetitions = 0;
    kept.current = 0;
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
#endif
