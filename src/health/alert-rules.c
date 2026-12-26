// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert rules. The contract of each function that Rust calls (nd_alerts_*) is in
// src/crates/netdata-alerts/src/interface.rs.

#include "alert-rules.h"
#include "health_internals.h"
#include "health-trace.h"
#include "netdata-alerts.h"
#include "database/sqlite/sqlite_aclk.h"
#include "database/sqlite/sqlite_aclk_alert.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_health.h"
#include "streaming/stream-control.h"
#include "web/api/promql/api.h"
#include "web/api/promql/operations.h"

#define WORKER_ALERT_RULES_RUN 0

// A computer slept when its clock went on by so much more than its uptime.
#define SLEPT_UT (10 * USEC_PER_SEC)

// In milliseconds. Another thread that loads the files sets it to 0. RUNS_NOW during a run, so that this is seen after it.
static int64_t next_run_ms = 0;
#define RUNS_NOW (-1)

// Of the monotonic clock, because the other one can go back. 0: the rules run. The thread HEALTH sets it too.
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

static bool is_name_taken(const char *text) {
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

netdata_alerts_taken_t nd_alerts_is_taken(netdata_alerts_bytes_t name) {
    CLEAN_CHAR_P *text = text_of(name);
    uint32_t before = __atomic_load_n(&health_globals.prototypes.reloads, __ATOMIC_SEQ_CST);
    bool taken = is_name_taken(text);
    uint32_t after = __atomic_load_n(&health_globals.prototypes.reloads, __ATOMIC_SEQ_CST);
    if(before != after || before % 2)
        return NETDATA_ALERTS_TAKEN_UNKNOWN;
    return taken ? NETDATA_ALERTS_TAKEN_YES : NETDATA_ALERTS_TAKEN_NO;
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

// Gets the problems of the files too, while a person waits for them.
static __thread BUFFER *problems = NULL;

void nd_alerts_problem(netdata_alerts_bytes_t text) {
    CLEAN_CHAR_P *line = text_of(text);
    HEALTH_TRACE(rule_problem(line));
    if(problems)
        buffer_sprintf(problems, "%s%s", buffer_strlen(problems) ? "\n" : "", line);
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

// A rule has labels for these when its author wants it. Dashboard and Cloud group alerts by them.
static netdata_alerts_bytes_t class_of(netdata_alerts_bytes_t text) {
    return text.len ? text : bytes_of("Other");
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

// free with freez()
static char *info_with_reason(const netdata_alerts_transition_t *t) {
    CLEAN_CHAR_P *info = text_of(t->about.info);
    const char *why = because(t->reason);
    CLEAN_BUFFER *wb = buffer_create(0, NULL);
    if(*why)
        buffer_sprintf(wb, "The %s%s. ", t->to == NETDATA_ALERTS_LEVEL_CLEAR ? "alert ended" : "status changed", why);
    buffer_strcat(wb, info);
    return strdupz(buffer_tostring(wb));
}

void nd_alerts_changed(const netdata_alerts_transition_t *t) {
    HEALTH_TRACE(rule_transition(t, because(t->reason)));

    CLEAN_CHAR_P *name = text_of(t->about.name), *context = text_of(t->about.context), *chart_name = text_of(t->about.chart_name),
                 *unit = text_of(t->about.unit), *summary = text_of(t->about.summary), *info = text_of(t->about.info),
                 *recipient = text_of(t->about.recipient), *classification = text_of(t->about.class_),
                 *component = text_of(t->about.component), *type = text_of(t->about.type);
    RRDCALC_STATUS from = status_of(t->from), to = status_of(t->to);

    RRDHOST *host = pin_node(t->about.node);
    CLEAN_CHAR_P *node = host ? strdupz(rrdhost_hostname(host)) : text_of(t->about.node);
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
// messages

bool nd_alerts_is_silenced(const netdata_alerts_transition_t *t) {
    CLEAN_CHAR_P *name = text_of(t->about.name), *context = text_of(t->about.context), *chart = text_of(t->about.chart);
    RRDHOST *pinned = pin_node(t->about.node), *host = pinned ? pinned : localhost;
    // To disable an alert of health.d stops it. A rule cannot leave out one of its alerts, so it is only silent.
    SILENCE_TYPE silence = health_silencers_check(name, context, rrdhost_hostname(host), chart);
    if(pinned)
        rrdhost_pin_release(pinned);
    return silence != STYPE_NONE;
}

// As much of the text as fits into an argument of the command: a long text must not stop the message. The script writes the
// texts into JSON as they are, so a quote, which most queries have, would break the message; PromQL takes both kinds.
static char *argument_of(netdata_alerts_bytes_t bytes) {
    char *text = text_of(bytes);
    size_t used = 0, end = 0;
    for(size_t i = 0; text[i]; i++) {
        if(text[i] == '"')
            text[i] = '\'';
        else if(text[i] == '\\')
            text[i] = '/';
        used += text[i] == '\'' || text[i] == '`' ? 4 : 1;
        if(used >= NOTIFICATION_ARGUMENT_SIZE) {
            text[end] = '\0';
            break;
        }
        // the next character may start with this byte
        if(((uint8_t)text[i + 1] & 0xC0) != 0x80)
            end = i + 1;
    }
    return text;
}

static const char *value_text(char *buffer, size_t size, NETDATA_DOUBLE value, const char *unit) {
    if(isinf(value))
        return value < 0 ? "-infinite" : "infinite";
    return format_value_and_unit(buffer, size, value, unit, -1);
}

// the numbers of the script have no infinity
static NETDATA_DOUBLE value_number(NETDATA_DOUBLE value) {
    return isfinite(value) ? value : NAN;
}

struct letter {
    POPEN_INSTANCE *instance;
    usec_t deadline_ut; // monotonic, 0 for none
    char *name;
};

void *nd_alerts_send(const netdata_alerts_letter_t *l) {
    const netdata_alerts_transition_t *t = &l->transition;
    // the Agent's own node when that of the alert is not known any more
    RRDHOST *pinned = pin_node(t->about.node), *host = pinned ? pinned : localhost;
    RRDCALC_STATUS from = status_of(t->from), to = status_of(t->to);

    CLEAN_CHAR_P *name = argument_of(t->about.name), *context = argument_of(t->about.context), *chart = argument_of(t->about.chart),
                 *chart_name = argument_of(t->about.chart_name), *unit = argument_of(t->about.unit), *info = argument_of(t->about.info),
                 *summary = argument_of(health_globals.config.use_summary_for_notifications && t->about.summary.len ?
                                            t->about.summary : t->about.name),
                 *recipient = argument_of(t->about.recipient), *classification = argument_of(t->about.class_),
                 *component = argument_of(t->about.component), *type = argument_of(t->about.type),
                 *expression = argument_of(l->expression), *labels = argument_of(l->labels),
                 *warnings = argument_of(l->other_warnings), *criticals = argument_of(l->other_criticals),
                 *source = argument_of(l->source), *file = text_of(l->file);

    // the settings are not read from the node: HEALTH may not have seen it yet
    if(to == RRDCALC_STATUS_CLEAR) {
        // the script would say that it recovered
        CLEAN_CHAR_P *text = info_with_reason(t);
        freez(info);
        info = argument_of(bytes_of(text));
    }

    // a missing value is why it was raised, so the last one would mislead
    NETDATA_DOUBLE value = t->reason == NETDATA_ALERTS_REASON_NO_DATA ? NAN : t->value;
    char value_buffer[100], old_value_buffer[100];
    char edit[FILENAME_MAX + 1] = "";
    if(*file)
        snprintfz(edit, sizeof(edit) - 1, "sudo %s/edit-config alerts.d/%s=%zu=%s",
                  netdata_configured_user_config_dir, file, l->line, rrdhost_registry_hostname(localhost));
    nd_uuid_t transition_id;
    memcpy(&transition_id, t->uuid, sizeof(transition_id));

    CLEAN_BUFFER *wb = buffer_create(8192, &netdata_buffers_statistics.buffers_health);
    bool ok = health_notification_command(wb,
                                          string2str(health_globals.config.default_exec),
                                          recipient,
                                          rrdhost_registry_hostname(host),
                                          // one incident for the receivers that group by it
                                          t->alert,
                                          t->alert,
                                          t->number,
                                          (uint32_t)(t->time_ms / MSEC_PER_SEC),
                                          name,
                                          *chart ? chart : chart_name,
                                          rrdcalc_status2string(to),
                                          rrdcalc_status2string(from),
                                          value_number(value),
                                          value_number(t->old_value),
                                          source,
                                          nd_duration_to_uint32_saturating(t->duration_ms / MSEC_PER_SEC),
                                          nd_duration_to_uint32_saturating(t->raised_for_ms / MSEC_PER_SEC),
                                          unit,
                                          info,
                                          isnan(value) ? "no data" : value_text(value_buffer, sizeof(value_buffer), value, unit),
                                          value_text(old_value_buffer, sizeof(old_value_buffer), t->old_value, unit),
                                          expression,
                                          labels,
                                          (int)l->warnings,
                                          (int)l->criticals,
                                          warnings,
                                          criticals,
                                          *classification ? classification : "Unknown",
                                          edit,
                                          host->machine_guid,
                                          &transition_id,
                                          summary,
                                          context,
                                          component,
                                          type);
    if(pinned)
        rrdhost_pin_release(pinned);
    HEALTH_TRACE(rule_message(buffer_tostring(wb)));

    POPEN_INSTANCE *instance = ok ? spawn_popen_run(buffer_tostring(wb)) : NULL;
    if(!instance)
        nd_log(NDLS_DAEMON, NDLP_ERR, "ALERT RULES: cannot %s the alert '%s'",
               ok ? "start the notification script, and tries again later, for" : "make the message of", name);
    // a message that cannot be made will never be: it counts as one whose script failed
    if(!instance && ok)
        return NULL;

    struct letter *letter = callocz(1, sizeof(*letter));
    letter->instance = instance;
    letter->name = strdupz(name);
    int32_t timeout = health_globals.config.notification_execution_timeout_seconds;
    letter->deadline_ut = timeout > 0 ? now_monotonic_usec() + (usec_t)timeout * USEC_PER_SEC : 0;
    return letter;
}

int32_t nd_alerts_letter_result(void *sent, bool give_up) {
    struct letter *letter = sent;
    int code = 128;

    if(!give_up && letter->instance) {
        // the test clock stands still while a script runs
        int wait_ms = 0;
#ifdef NETDATA_HEALTH_TRACE
        if(health_trace_enabled)
            wait_ms = 60 * MSEC_PER_SEC;
#endif
        SPAWN_TIMEDWAIT_RESULT result = spawn_popen_timedwait(letter->instance, wait_ms, &code);
        if(result == SPAWN_TIMEDWAIT_EXITED)
            letter->instance = NULL;
        else if(result == SPAWN_TIMEDWAIT_RUNNING &&
                (!letter->deadline_ut || now_monotonic_usec() < letter->deadline_ut))
            return -1;
    }

    if(letter->instance) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "ALERT RULES: the notification script of the alert '%s' is stopped, because %s",
               letter->name, give_up ? "the Agent ends" : "it takes too long");
        spawn_popen_kill(letter->instance, 0);
        code = 128;
    }
    freez(letter->name);
    freez(letter);
    // a script that a signal ended has a negative code
    return code < 0 ? 128 : code;
}

// ----------------------------------------------------------------------------
// what the API shows

static STRING *string_of(netdata_alerts_bytes_t text) {
    return text.len ? string_strndupz((const char *)text.data, text.len) : NULL;
}

// The dashboard has no status for missing data, so its text says it.
static STRING *info_of(const netdata_alerts_alert_t *a) {
    if(!a->lacks_data)
        return string_of(a->about.info);

    CLEAN_BUFFER *wb = buffer_create(0, NULL);
    if(isnan(a->value))
        buffer_strcat(wb, "No data");
    else {
        time_t since = (time_t)(a->value_ms / (int64_t)MSEC_PER_SEC);
        struct tm tm;
        char when[50], value[100];
        gmtime_r(&since, &tm);
        strftime(when, sizeof(when), "%Y-%m-%d %H:%M UTC", &tm);
        CLEAN_CHAR_P *unit = text_of(a->about.unit);
        buffer_sprintf(wb, "No data since %s, last value %s", when, value_text(value, sizeof(value), a->value, unit));
    }
    buffer_strcat(wb, a->about.info.len ? ". " : ".");
    buffer_memcat(wb, a->about.info.data, a->about.info.len);
    return string_strdupz(buffer_tostring(wb));
}

struct shown_node {
    RRDHOST *host;
    alert_rules_show_t show;
    void *data;
};

static void show_alert(void *context, const netdata_alerts_alert_t *a) {
    struct shown_node *node = context;
    struct sql_alert_instance_v2_entry entry = {
        .context = string_of(a->about.context),
        .chart_id = string_of(a->about.chart),
        .chart_name = string_of(a->about.chart_name),
        .name = string_of(a->about.name),
        .units = string_of(a->about.unit),
        .source = string_of(a->source),
        .classification = string_of(class_of(a->about.class_)),
        .type = string_of(class_of(a->about.type)),
        .component = string_of(class_of(a->about.component)),
        .recipient = string_of(a->about.recipient),
        .status = status_of(a->level),
        .info = info_of(a),
        .summary = string_of(a->about.summary),
        .value = a->lacks_data ? NAN : a->value,
        .last_updated = (time_t)(a->value_ms / (int64_t)MSEC_PER_SEC),
        .last_status_change = (time_t)(a->changed_ms / (int64_t)MSEC_PER_SEC),
        .last_status_change_value = a->changed_value,
        .global_id = (usec_t)a->transition_id,
        .alarm_id = a->number,
        .host = node->host,
        .omits_missing_values = true,
    };
    memcpy(&entry.config_hash_id, a->definition, sizeof(entry.config_hash_id));
    memcpy(&entry.last_transition_id, a->transition_uuid, sizeof(entry.last_transition_id));

    STRING *summary = string_of(a->summary_text);
    node->show(&entry, summary, node->data);
    string_freez(summary);
}

void alert_rules_foreach(RRDHOST *host, alert_rules_show_t show, void *data) {
    struct shown_node node = { .host = host, .show = show, .data = data };
    netdata_alerts_visit(bytes_of(host->machine_guid), show_alert, &node);
}

struct health_alert_status_counts alert_rules_counts(RRDHOST *host) {
    netdata_alerts_counts_t counts = netdata_alerts_counts(bytes_of(host->machine_guid));
    return (struct health_alert_status_counts){
        .clear = counts.clear, .warning = counts.warning, .critical = counts.critical };
}

void alert_rules_add_versions(RRDHOST *host, uint64_t *alerts, uint64_t *transitions) {
    netdata_alerts_counts_t counts = netdata_alerts_counts(bytes_of(host->machine_guid));
    *alerts += counts.alerts_hash;
    *transitions += counts.transitions_hash;
}

static void write_answer(void *wb, netdata_alerts_bytes_t text) {
    buffer_memcat(wb, text.data, text.len);
}

static int respond(struct web_client *w, bool wants_rules) {
    const char *query = strchr(buffer_tostring(w->url_as_received), '?');
    BUFFER *wb = w->response.data;
    buffer_flush(wb);
    wb->content_type = CT_APPLICATION_JSON;
    buffer_no_cacheable(wb);
    // of all nodes, unless the path names one
    return netdata_alerts_respond(wants_rules, bytes_of(w->promql_scoped ? w->promql_host_guid : ""),
                                  bytes_of(query ? query + 1 : ""), write_answer, wb);
}

int api_v1_rules(RRDHOST *host __maybe_unused, struct web_client *w, char *url __maybe_unused) {
    return respond(w, true);
}

int api_v1_alerts(RRDHOST *host __maybe_unused, struct web_client *w, char *url __maybe_unused) {
    return respond(w, false);
}

// The log and the definitions, in the shape that the API gets from the tables of the alerts of health.d.

struct shown_log {
    DICTIONARY *nodes;
    const char *context, *name;
    void (*show)(struct sql_alert_transition_data *, void *);
    void *data;
};

static void show_transition(void *context, const netdata_alerts_logged_t *l) {
    const struct shown_log *log = context;
    const netdata_alerts_transition_t *t = &l->transition;

    CLEAN_CHAR_P *node = text_of(t->about.node), *name = text_of(t->about.name), *on = text_of(t->about.context);
    nd_uuid_t host_id, config_id, transition_id;
    if((log->nodes && !dictionary_get(log->nodes, node)) || (log->context && strcmp(log->context, on) != 0) ||
       (log->name && strcmp(log->name, name) != 0) || uuid_parse(node, host_id) != 0)
        return;

    memcpy(&config_id, l->definition, sizeof(config_id));
    memcpy(&transition_id, t->uuid, sizeof(transition_id));
    CLEAN_CHAR_P *chart = text_of(t->about.chart), *chart_name = text_of(t->about.chart_name),
                 *recipient = text_of(t->about.recipient), *unit = text_of(t->about.unit),
                 *summary = text_of(t->about.summary), *info = info_with_reason(t),
                 *classification = text_of(class_of(t->about.class_)), *type = text_of(class_of(t->about.type)),
                 *component = text_of(class_of(t->about.component));
    time_t when = (time_t)(t->time_ms / (int64_t)MSEC_PER_SEC);

    struct sql_alert_transition_data entry = {
        .global_id = (usec_t)l->id,
        .transition_id = &transition_id,
        .host_id = &host_id,
        .config_hash_id = &config_id,
        .alarm_id = t->alert,
        .alert_name = name,
        .chart = chart,
        .chart_name = chart_name,
        .chart_context = on,
        .recipient = *recipient ? recipient : string2str(health_globals.config.default_recipient),
        .units = unit,
        .info = info,
        .summary = summary,
        .classification = classification,
        .type = type,
        .component = component,
        .when_key = when,
        .duration = (time_t)(t->duration_ms / (int64_t)MSEC_PER_SEC),
        .non_clear_duration = (time_t)(t->raised_for_ms / (int64_t)MSEC_PER_SEC),
        .flags = HEALTH_ENTRY_FLAG_PROCESSED | (l->sent_ms ? HEALTH_ENTRY_FLAG_EXEC_RUN : 0) |
                 (l->exit_code ? HEALTH_ENTRY_FLAG_EXEC_FAILED : 0),
        .delay_up_to_timestamp = when,
        .exec_run_timestamp = (time_t)(l->sent_ms / (int64_t)MSEC_PER_SEC),
        .exec_code = l->exit_code,
        .new_status = status_of(t->to),
        .old_status = status_of(t->from),
        .new_value = t->reason == NETDATA_ALERTS_REASON_NO_DATA ? NAN : t->value,
        .old_value = t->old_value,
        .omits_missing_values = true,
    };
    log->show(&entry, log->data);
}

void alert_rules_transitions(DICTIONARY *nodes, time_t after, time_t before, const char *context, const char *name,
                             const char *transition, void (*show)(struct sql_alert_transition_data *, void *), void *data) {
    struct shown_log log = { .nodes = nodes, .context = context, .name = name, .show = show, .data = data };
    if(!transition) {
        netdata_alerts_log((int64_t)after * MSEC_PER_SEC, (int64_t)before * MSEC_PER_SEC, show_transition, &log);
        return;
    }

    // one that is named is wanted whatever the other conditions say, as in sql_alert_transitions()
    log.nodes = NULL;
    log.context = log.name = NULL;
    nd_uuid_t uuid;
    if(uuid_parse(transition, uuid) == 0)
        netdata_alerts_log_one((const uint8_t *)&uuid, show_transition, &log);
}

struct found_transition {
    void (*found)(const char *machine_guid, const char *context, time_t alert_id, void *data);
    void *data;
    bool is_found;
};

static void find_transition(void *context, const netdata_alerts_logged_t *l) {
    struct found_transition *f = context;
    CLEAN_CHAR_P *node = text_of(l->transition.about.node), *on = text_of(l->transition.about.context);
    f->found(node, on, l->transition.alert, f->data);
    f->is_found = true;
}

bool alert_rules_find_transition(const char *transition,
                                 void (*found)(const char *machine_guid, const char *context, time_t alert_id, void *data),
                                 void *data) {
    struct found_transition f = { .found = found, .data = data };
    nd_uuid_t uuid;
    if(uuid_parse(transition, uuid) == 0)
        netdata_alerts_log_one((const uint8_t *)&uuid, find_transition, &f);
    return f.is_found;
}

struct shown_configs {
    void (*show)(struct sql_alert_config_data *, void *);
    void *data;
    int shown;
};

static void show_config(void *context, const netdata_alerts_definition_t *d) {
    struct shown_configs *configs = context;
    nd_uuid_t uuid;
    memcpy(&uuid, d->uuid, sizeof(uuid));
    CLEAN_CHAR_P *name = text_of(d->name), *on = text_of(d->context), *expression = text_of(d->expression),
                 *unit = text_of(d->unit), *warning = text_of(d->warning), *critical = text_of(d->critical),
                 *recipient = text_of(d->recipient), *summary = text_of(d->summary), *info = text_of(d->info),
                 *classification = text_of(class_of(d->class_)), *type = text_of(class_of(d->type)),
                 *component = text_of(class_of(d->component));

    struct sql_alert_config_data config = {
        .config_hash_id = &uuid,
        .name = name,
        .selectors.on_template = on,
        .info = info,
        .classification = classification,
        .component = component,
        .type = type,
        .summary = summary,
        .value.calc = expression,
        .value.units = unit,
        .value.update_every = (int32_t)(d->every_ms / (int64_t)MSEC_PER_SEC),
        .status.warn = *warning ? warning : NULL,
        .status.crit = *critical ? critical : NULL,
        .notification.to_key = recipient,
    };
    configs->show(&config, configs->data);
    configs->shown++;
}

int alert_rules_configs(DICTIONARY *ids, void (*show)(struct sql_alert_config_data *, void *), void *data) {
    struct shown_configs configs = { .show = show, .data = data };
    void *t;
    dfe_start_read(ids, t) {
        nd_uuid_t uuid;
        if(uuid_parse(t_dfe.name, uuid) == 0)
            netdata_alerts_definition((const uint8_t *)&uuid, show_config, &configs);
    }
    dfe_done(t);
    return configs.shown;
}

// ----------------------------------------------------------------------------
// the database

static void db_filename(char *filename, size_t size, const char *end) {
    snprintfz(filename, size - 1, "%s/alerts.db%s", netdata_configured_cache_dir, end);
}

static netdata_alerts_db_result_t db_result(sqlite3 *db, int rc) {
    if(rc == SQLITE_OK || rc == SQLITE_DONE)
        return NETDATA_ALERTS_DB_RESULT_DONE;

    nd_log_limit_static_global_var(erl, 60, 0);
    nd_log_limit(&erl, NDLS_DAEMON, NDLP_ERR, "ALERT RULES: %s: %s: %s", db == db_meta ? "the copy for Cloud" : "alerts.db",
                 sqlite3_errstr(rc), db ? sqlite3_errmsg(db) : "");
    return rc == SQLITE_CORRUPT || rc == SQLITE_NOTADB ? NETDATA_ALERTS_DB_RESULT_DAMAGED : NETDATA_ALERTS_DB_RESULT_FAILED;
}

netdata_alerts_db_result_t nd_alerts_db_open(netdata_alerts_db_mode_t mode, void **answer) {
    char filename[FILENAME_MAX + 1];
    db_filename(filename, sizeof(filename), "");
    *answer = NULL;
    if(mode == NETDATA_ALERTS_DB_MODE_AGENT) {
        if(!db_meta)
            return NETDATA_ALERTS_DB_RESULT_FAILED;
        aclk_alert_snapshot_lock();
        *answer = db_meta;
        return NETDATA_ALERTS_DB_RESULT_DONE;
    }
    if(mode != NETDATA_ALERTS_DB_MODE_CREATE && access(filename, F_OK) != 0 && errno == ENOENT)
        return NETDATA_ALERTS_DB_RESULT_MISSING;

    sqlite3 *db = NULL;
    int rc;
    if(mode == NETDATA_ALERTS_DB_MODE_READ) {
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

    netdata_alerts_db_result_t result = db_result(db, rc);
    if(result == NETDATA_ALERTS_DB_RESULT_DONE)
        *answer = db;
    else
        sqlite3_close_v2(db);
    return result;
}

void nd_alerts_db_close(void *db) {
    // what is not committed is lost with the connection
    if(db != db_meta)
        sqlite3_close_v2(db);
    else
        aclk_alert_snapshot_unlock();
}

void nd_alerts_db_set_aside(void) {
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
    switch(cell->kind) {
        case NETDATA_ALERTS_CELL_KIND_TEXT:
            return sqlite3_bind_text(res, position, (const char *)cell->text.data, (int)cell->text.len, SQLITE_STATIC);
        case NETDATA_ALERTS_CELL_KIND_BYTES:
            return sqlite3_bind_blob(res, position, cell->text.data, (int)cell->text.len, SQLITE_STATIC);
        case NETDATA_ALERTS_CELL_KIND_REAL:
            return sqlite3_bind_double(res, position, cell->real);
        default:
            return sqlite3_bind_int64(res, position, cell->number);
    }
}

netdata_alerts_db_result_t nd_alerts_db_run(void *db, netdata_alerts_bytes_t sql, const netdata_alerts_cell_t *cells,
                                            size_t columns, size_t rows, netdata_alerts_row_visitor_t visit, void *context) {
    CLEAN_CHAR_P *text = text_of(sql);
    sqlite3_stmt *res = NULL;
    int rc = simple_prepare_statement(db, text, &res);
    if(rc != SQLITE_OK)
        return db_result(db, rc);

    size_t row = 0;
    do {
        for(size_t i = 0; i < columns && rc == SQLITE_OK; i++)
            rc = bind_cell(res, (int)i + 1, &cells[row * columns + i]);
        if(rc != SQLITE_OK)
            break;

        while((rc = sqlite3_step_monitored(res)) == SQLITE_ROW) {
            netdata_alerts_cell_t answer[NETDATA_ALERTS_MOST_COLUMNS] = { 0 };
            int count = MIN(sqlite3_column_count(res), (int)_countof(answer));
            for(int i = 0; i < count; i++) {
                int type = sqlite3_column_type(res, i);
                if(type == SQLITE_TEXT || type == SQLITE_BLOB) {
                    answer[i].kind = type == SQLITE_TEXT ? NETDATA_ALERTS_CELL_KIND_TEXT : NETDATA_ALERTS_CELL_KIND_BYTES;
                    answer[i].text.data = type == SQLITE_TEXT ? sqlite3_column_text(res, i) : sqlite3_column_blob(res, i);
                    answer[i].text.len = (size_t)sqlite3_column_bytes(res, i);
                }
                else {
                    answer[i].kind = NETDATA_ALERTS_CELL_KIND_NUMBER;
                    answer[i].number = sqlite3_column_int64(res, i);
                }
            }
            visit(context, answer);
        }
        if(rc == SQLITE_DONE)
            rc = sqlite3_reset(res);
    } while(rc == SQLITE_OK && ++row < rows);

    netdata_alerts_db_result_t result = db_result(db, rc);
    SQLITE_FINALIZE(res);
    return result;
}

// ----------------------------------------------------------------------------
// Netdata Cloud

_Static_assert((int)NETDATA_ALERTS_CLOUD_STATUS_REMOVED == (int)RRDCALC_STATUS_REMOVED &&
               (int)NETDATA_ALERTS_CLOUD_STATUS_CLEAR == (int)RRDCALC_STATUS_CLEAR &&
               (int)NETDATA_ALERTS_CLOUD_STATUS_WARNING == (int)RRDCALC_STATUS_WARNING &&
               (int)NETDATA_ALERTS_CLOUD_STATUS_CRITICAL == (int)RRDCALC_STATUS_CRITICAL, "both are stored");

_Static_assert(NETDATA_ALERTS_FIRST_ALARM == ALERT_RULES_FIRST_NUMBER, "both number the same tables");

void nd_alerts_tell_cloud(const netdata_alerts_cloud_entry_t *e) {
    RRDHOST *host = pin_node(e->node);
    if(!host)
        return;

    nd_uuid_t uuid;
    memcpy(&uuid, e->uuid, sizeof(uuid));
    if(e->is_again)
        aclk_queue_alert_again(host, e->row, (uint32_t)e->number);
    else
        // The queue has one place for each row and alarm id. A row of these can go on with another alert, so it has no id.
        insert_alert_queue(host, (uint64_t)e->row, e->number, 0, &uuid, (RRDCALC_STATUS)e->from, (RRDCALC_STATUS)e->to,
                           now_realtime_sec());
    rrdhost_pin_release(host);
}

bool nd_alerts_is_cloud_listening(netdata_alerts_bytes_t node) {
    RRDHOST *host = pin_node(node);
    if(!host)
        return false;

    struct aclk_sync_cfg_t *config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
    bool listens = config && aclk_alert_streaming_enabled(config) && !rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED) &&
                   aclk_alert_snapshot_state_get(config) == ACLK_ALERT_SNAPSHOT_IDLE;
    rrdhost_pin_release(host);
    return listens;
}

void nd_alerts_info_of_transition(const netdata_alerts_transition_t *t, netdata_alerts_text_visitor_t write, void *context) {
    CLEAN_CHAR_P *info = info_with_reason(t);
    write(context, bytes_of(info));
}

void nd_alerts_info_of_alert(const netdata_alerts_alert_t *a, netdata_alerts_text_visitor_t write, void *context) {
    STRING *info = info_of(a);
    write(context, bytes_of(string2str(info)));
    string_freez(info);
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
        .is_in_cloud = !UUIDiszero(host->node_id) && __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE),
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

static void write_text(void *data, netdata_alerts_bytes_t text) {
    buffer_fast_strcat(data, (const char *)text.data, text.len);
}

// what a change would have done
static uint16_t try_change(netdata_alerts_bytes_t id, netdata_alerts_bytes_t json, BUFFER *answer) {
    PROMQL_OPERATION operation;
    if(!promql_operation_begin(&operation, -1))
        return HTTP_RESP_SERVICE_UNAVAILABLE;

    usec_t now_ut = now_realtime_usec();
    struct nodes nodes = read_nodes((time_t)(now_ut / USEC_PER_SEC));
    uint16_t status = netdata_alerts_try(id, json, (int64_t)(now_ut / USEC_PER_MS), nodes.node, nodes.used,
                                         &operation.stop, promql_settings(), write_text, answer);
    free_nodes(&nodes);
    promql_operation_end(&operation);
    return status;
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
    netdata_alerts_bytes_t name = bytes_of(alert), json = { 0 };
    if(payload)
        json = (netdata_alerts_bytes_t){ .data = (const uint8_t *)buffer_tostring(payload), .len = buffer_strlen(payload) };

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
        // else the change is in use, but DynCfg cannot store it
        CLEAN_CHAR_P *whole_id = dyncfg_id_of(alert), *file = dyncfg_escape_id_for_filename(whole_id);
        if(strlen(file) + strlen(".dyncfg") > NAME_MAX)
            return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, "the name of the alert is too long");
    }

    CLEAN_BUFFER *answer = buffer_create(0, NULL);
    int status = cmd == DYNCFG_CMD_TEST ? try_change(name, json, answer)
                                        : netdata_alerts_configure(command, name, json, write_text, answer);
    if(is_change || !DYNCFG_RESP_SUCCESS(status)) {
        // the next run takes it into use
        if(cmd != DYNCFG_CMD_TEST && DYNCFG_RESP_SUCCESS(status))
            __atomic_store_n(&next_run_ms, 0, __ATOMIC_RELEASE);
        if(cmd == DYNCFG_CMD_ADD && DYNCFG_RESP_SUCCESS(status)) {
            list_alert(alert, source, DYNCFG_SOURCE_TYPE_DYNCFG);
            // DynCfg has switched it off meanwhile, when the user wants that for this one or for all
            buffer_flush(answer);
            status = netdata_alerts_configure(NETDATA_ALERTS_COMMAND_STATE, name, json, write_text, answer);
        }
        if((cmd == DYNCFG_CMD_ENABLE || cmd == DYNCFG_CMD_DISABLE) && DYNCFG_RESP_SUCCESS(status))
            dyncfg_status(localhost, id, status == DYNCFG_RESP_ACCEPTED_DISABLED ? DYNCFG_STATUS_DISABLED : DYNCFG_STATUS_RUNNING);
        return dyncfg_default_response(result, status, buffer_tostring(answer));
    }

    buffer_flush(result);
    buffer_fast_strcat(result, buffer_tostring(answer), buffer_strlen(answer));
    result->content_type = cmd == DYNCFG_CMD_USERCONFIG ? CT_APPLICATION_YAML : CT_APPLICATION_JSON;
    result->expires = now_realtime_sec();
    return status;
}

bool nd_alerts_is_listed(netdata_alerts_bytes_t name) {
    CLEAN_CHAR_P *alert = text_of(name), *id = dyncfg_id_of(alert);
    return dyncfg_exists(id);
}

void nd_alerts_list(netdata_alerts_bytes_t name, netdata_alerts_bytes_t place, netdata_alerts_listing_t listing) {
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

void nd_alerts_unlist(netdata_alerts_bytes_t name) {
    CLEAN_CHAR_P *alert = text_of(name), *id = dyncfg_id_of(alert);
    dyncfg_del(localhost, id);
}

// ----------------------------------------------------------------------------
// files

char *alert_rules_load_and_tell(void) {
    if(!health_plugin_enabled())
        return strdupz("The alerts are disabled in netdata.conf.");

    CLEAN_BUFFER *text = buffer_create(0, NULL);
    problems = text;
    alert_rules_load();
    problems = NULL;
    return buffer_strlen(text) ? strdupz(buffer_tostring(text)) : NULL;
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
        .first_number = ALERT_RULES_FIRST_NUMBER | (os_random32() >> 2),
        .default_recipient = bytes_of(string2str(health_globals.config.default_recipient)),
    };
    const char *stock_directory =
        inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock alerts config", stock);
    if(health_globals.config.stock_enabled)
        options.stock = bytes_of(stock_directory);

    netdata_alerts_load(&options, promql_settings());
    __atomic_store_n(&next_run_ms, 0, __ATOMIC_RELEASE);
}

void alert_rules_pause(void) {
    usec_t until_ut = now_monotonic_usec() +
                      health_globals.config.postpone_alarms_during_hibernation_for_seconds * USEC_PER_SEC;
    __atomic_store_n(&paused_until_ut, until_ut, __ATOMIC_SEQ_CST);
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

    usec_t until_ut = __atomic_load_n(&paused_until_ut, __ATOMIC_SEQ_CST);
    if(health_silencers_all_alarms_disabled()) {
        // the time until they are allowed again does not count
        if(until_ut < monotonic_ut)
            __atomic_compare_exchange_n(
                &paused_until_ut, &until_ut, monotonic_ut, false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
        return;
    }
    if(monotonic_ut < until_ut)
        return;

    int64_t now_ms = (int64_t)(now_ut / USEC_PER_MS);
    if(until_ut) {
        if(!__atomic_compare_exchange_n(&paused_until_ut, &until_ut, 0, false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST))
            return;
        netdata_alerts_after_outage(now_ms);
    }

    if(now_ms < __atomic_load_n(&next_run_ms, __ATOMIC_ACQUIRE))
        return;

    PROMQL_OPERATION operation;
    if(!promql_operation_begin(&operation, -1))
        return;

    worker_is_busy(WORKER_ALERT_RULES_RUN);
    struct nodes nodes = read_nodes((time_t)(now_ut / USEC_PER_SEC));
    // When HEALTH is the first to see that the computer slept, it pauses the rules and then its nodes. These are not away.
    bool runs = !__atomic_load_n(&paused_until_ut, __ATOMIC_SEQ_CST);
    int64_t next_ms = 0;
    if(runs) {
        __atomic_store_n(&next_run_ms, RUNS_NOW, __ATOMIC_RELEASE);
        next_ms = netdata_alerts_run(now_ms, nodes.node, nodes.used, &operation.stop);
    }
    free_nodes(&nodes);
    promql_operation_end(&operation);
    worker_is_idle();

    // not when the files were loaded meanwhile
    int64_t expected = RUNS_NOW;
    if(runs)
        __atomic_compare_exchange_n(&next_run_ms, &expected, next_ms, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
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
