// SPDX-License-Identifier: GPL-3.0-or-later

#include "health_internals.h"

// expression text, or null when there is none
static inline void health_json_member_add_expression_text(BUFFER *wb, const char *key, const char *value) {
    buffer_json_member_add_string(wb, key, (value && *value) ? value : NULL);
}

static void health_alert_values2json(RRDHOST *host __maybe_unused, BUFFER *wb, const netdata_health_alert_t *alert) {
    buffer_json_member_add_uint64(wb, "id", alert->number);
    buffer_json_member_add_double(wb, "value", alert->state.value);
    buffer_json_member_add_uint64(wb, "last_updated", (uint64_t)alert->state.updated);
    buffer_json_member_add_string(wb, "status", rrdcalc_status2string(alert->state.status));
}

static void health_alert2json(RRDHOST *host, BUFFER *wb, const netdata_health_alert_t *alert) {
    const RRD_ALERT_CONFIG *rule = alert->rule;
    const netdata_health_alert_state_t *state = &alert->state;
    CLEAN_STRING *chart = health_string_of(alert->chart_id), *units = health_string_of(alert->units);
    CLEAN_STRING *summary = health_string_of(alert->summary), *info = health_string_of(alert->info);

    char value_string[100 + 1];
    format_value_and_unit(value_string, 100, state->value, string2str(units), -1);

    char hash_id[GUID_LEN + 1];
    uuid_unparse_lower(rule->hash_id, hash_id);

    buffer_json_member_add_uint64(wb, "id", alert->number);
    buffer_json_member_add_string(wb, "config_hash_id", hash_id);
    buffer_json_member_add_string(wb, "name", string2str(rule->name));
    buffer_json_member_add_string(wb, "chart", string2str(chart));
    buffer_json_member_add_string(wb, "class", rule->classification ? string2str(rule->classification) : "Unknown");
    buffer_json_member_add_string(wb, "component", rule->component ? string2str(rule->component) : "Unknown");
    buffer_json_member_add_string(wb, "type", rule->type ? string2str(rule->type) : "Unknown");
    buffer_json_member_add_boolean(wb, "active", true);
    buffer_json_member_add_boolean(wb, "disabled", state->flags & RRDCALC_FLAG_DISABLED);
    buffer_json_member_add_boolean(wb, "silenced", state->flags & RRDCALC_FLAG_SILENCED);
    buffer_json_member_add_string(wb, "exec", string2str(rule->exec ? rule->exec : host->health.default_exec));
    buffer_json_member_add_string(wb, "recipient", string2str(rule->recipient ? rule->recipient : host->health.default_recipient));
    buffer_json_member_add_string(wb, "source", string2str(rule->source));
    buffer_json_member_add_string(wb, "units", string2str(units));
    buffer_json_member_add_string(wb, "summary", string2str(summary));
    buffer_json_member_add_string(wb, "info", string2str(info));
    buffer_json_member_add_string(wb, "status", rrdcalc_status2string(state->status));
    buffer_json_member_add_uint64(wb, "last_status_change", (uint64_t)state->changed);
    buffer_json_member_add_uint64(wb, "last_updated", (uint64_t)state->updated);
    buffer_json_member_add_uint64(wb, "next_update", (uint64_t)state->next);
    buffer_json_member_add_int64(wb, "update_every", rule->update_every);
    buffer_json_member_add_int64(wb, "delay_up_duration", rule->delay_up_duration);
    buffer_json_member_add_int64(wb, "delay_down_duration", rule->delay_down_duration);
    buffer_json_member_add_int64(wb, "delay_max_duration", rule->delay_max_duration);
    // "%f" keeps it a JSON double (1.000000), as it has always been
    buffer_json_member_add_key_only(wb, "delay_multiplier");
    buffer_sprintf(wb, "%f", rule->delay_multiplier);
    buffer_json_member_add_int64(wb, "delay", state->last_delay);
    buffer_json_member_add_uint64(wb, "delay_up_to_timestamp", (uint64_t)state->delay_until);

    // these three have always been strings
    buffer_json_member_add_sprintf(wb, "warn_repeat_every", "%u", rule->warn_repeat_every);
    buffer_json_member_add_sprintf(wb, "crit_repeat_every", "%u", rule->crit_repeat_every);
    buffer_json_member_add_string(wb, "value_string", value_string);
    buffer_json_member_add_sprintf(wb, "last_repeat", "%lu", (unsigned long)state->last_repeat);

    buffer_json_member_add_uint64(wb, "times_repeat", state->repeats);

    if(unlikely(rule->alert_action_options & ALERT_ACTION_OPTION_NO_CLEAR_NOTIFICATION))
        buffer_json_member_add_boolean(wb, "no_clear_notification", true);

    if(rule->after) {
        if(rule->dimensions)
            health_json_member_add_expression_text(wb, "lookup_dimensions", string2str(rule->dimensions));

        buffer_json_member_add_uint64(wb, "db_after", (uint64_t)state->after);
        buffer_json_member_add_uint64(wb, "db_before", (uint64_t)state->before);
        buffer_json_member_add_string(wb, "lookup_method", time_grouping_id2txt(rule->time_group));
        buffer_json_member_add_int64(wb, "lookup_after", rule->after);
        buffer_json_member_add_int64(wb, "lookup_before", rule->before);

        // option names are fixed literals that need no escaping
        buffer_json_member_add_key_only(wb, "lookup_options");
        buffer_fast_strcat(wb, "\"", 1);
        rrdr_options_to_buffer(wb, rule->options);
        buffer_fast_strcat(wb, "\"", 1);
    }

    if(rule->calculation.source) {
        health_json_member_add_expression_text(wb, "calc", string2str(rule->calculation.source));
        health_json_member_add_expression_text(wb, "calc_parsed", string2str(rule->calculation.printed));
    }

    if(rule->warning.source) {
        health_json_member_add_expression_text(wb, "warn", string2str(rule->warning.source));
        health_json_member_add_expression_text(wb, "warn_parsed", string2str(rule->warning.printed));
    }

    if(rule->critical.source) {
        health_json_member_add_expression_text(wb, "crit", string2str(rule->critical.source));
        health_json_member_add_expression_text(wb, "crit_parsed", string2str(rule->critical.printed));
    }

    buffer_json_member_add_double(wb, "green", NAN);
    buffer_json_member_add_double(wb, "red", NAN);
    buffer_json_member_add_double(wb, "value", state->value);
}

// Whether the chart of an alert was collected and is not obsolete, and, with a context, whether it has that one.
static bool is_alert_active(const netdata_health_alert_t *alert, STRING *context) {
    RRDSET *st = netdata_health_hold_chart(alert->chart);
    if(unlikely(!st))
        return false;

    bool is_active = st->last_collected_time.tv_sec && rrdset_is_available_for_exporting_and_alarms(st) &&
                     (!context || st->context == context);
    netdata_health_let_go_chart(alert->chart);
    return is_active;
}

static int count_active_alerts(RRDHOST *host, STRING *context, RRDCALC_STATUS status) {
    int count = 0;
    CLEAN_HEALTH_WALK *walk = health_walk_host(host);
    health_foreach_alert(walk, alert) {
        bool is_wanted = (status == RRDCALC_STATUS_RAISED) ?
                         (alert->state.status >= RRDCALC_STATUS_WARNING) : (alert->state.status == (int32_t)status);
        if(is_wanted && is_alert_active(alert, context))
            count++;
    }
    return count;
}

void health_aggregate_alarms(RRDHOST *host, BUFFER *wb, BUFFER* contexts, RRDCALC_STATUS status) {
    int numberOfAlarms = 0;

    if (contexts) {
        char *tok, *p = (char*)buffer_tostring(contexts);
        while(p && *p && (tok = strsep_skip_consecutive_separators(&p, ", |"))) {
            if(!*tok) continue;

            CLEAN_STRING *context = string_strdupz(tok);
            numberOfAlarms += count_active_alerts(host, context, status);
        }
    }
    else
        numberOfAlarms = count_active_alerts(host, NULL, status);

    buffer_sprintf(wb, "%d", numberOfAlarms);
}

// one "<chart>.<alert>" object per alert, filled by fp
static void health_alarms2json_fill_alarms(
    RRDHOST *host,
    BUFFER *wb,
    int all,
    void (*fp)(RRDHOST *, BUFFER *, const netdata_health_alert_t *)) {
    CLEAN_BUFFER *key = buffer_create(0, NULL);

    buffer_json_member_add_object(wb, "alarms");

    CLEAN_HEALTH_WALK *walk = health_walk_host(host);
    health_foreach_alert(walk, alert) {
        if(likely(!all && !(alert->state.status == RRDCALC_STATUS_WARNING || alert->state.status == RRDCALC_STATUS_CRITICAL)))
            continue;

        if(!is_alert_active(alert, NULL))
            continue;

        buffer_flush(key);
        buffer_fast_strcat(key, (const char *)alert->chart_id.data, alert->chart_id.len);
        buffer_fast_strcat(key, ".", 1);
        buffer_strcat(key, string2str(alert->rule->name));

        buffer_json_member_add_object(wb, buffer_tostring(key));
        fp(host, wb, alert);
        buffer_json_object_close(wb);
    }

    buffer_json_object_close(wb);
}

void health_alarms2json(RRDHOST *host, BUFFER *wb, int all) {
    uint32_t latest_alarm_log_unique_id =
        netdata_health_last_entry(__atomic_load_n(&host->health_engine, __ATOMIC_ACQUIRE));

    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
    buffer_json_member_add_string(wb, "hostname", rrdhost_hostname(host));
    buffer_json_member_add_uint64(wb, "latest_alarm_log_unique_id", latest_alarm_log_unique_id);
    buffer_json_member_add_boolean(wb, "status", host->health.enabled);
    buffer_json_member_add_uint64(wb, "now", (uint64_t)now_realtime_sec());

    health_alarms2json_fill_alarms(host, wb, all, health_alert2json);

    buffer_json_finalize(wb);
}

void health_alarms_values2json(RRDHOST *host, BUFFER *wb, int all) {
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
    buffer_json_member_add_string(wb, "hostname", rrdhost_hostname(host));

    health_alarms2json_fill_alarms(host, wb, all, health_alert_values2json);

    buffer_json_finalize(wb);
}

void health_entry_flags_to_json_array(BUFFER *wb, const char *key, HEALTH_ENTRY_FLAGS flags) {
    buffer_json_member_add_array(wb, key);

    if(flags & HEALTH_ENTRY_FLAG_PROCESSED)
        buffer_json_add_array_item_string(wb, "PROCESSED");
    if(flags & HEALTH_ENTRY_FLAG_UPDATED)
        buffer_json_add_array_item_string(wb, "UPDATED");
    if(flags & HEALTH_ENTRY_FLAG_EXEC_RUN)
        buffer_json_add_array_item_string(wb, "EXEC_RUN");
    if(flags & HEALTH_ENTRY_FLAG_EXEC_FAILED)
        buffer_json_add_array_item_string(wb, "EXEC_FAILED");
    if(flags & HEALTH_ENTRY_FLAG_SILENCED)
        buffer_json_add_array_item_string(wb, "SILENCED");
    if(flags & HEALTH_ENTRY_RUN_ONCE)
        buffer_json_add_array_item_string(wb, "RUN_ONCE");
    if(flags & HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS)
        buffer_json_add_array_item_string(wb, "EXEC_IN_PROGRESS");
    if(flags & HEALTH_ENTRY_FLAG_IS_REPEATING)
        buffer_json_add_array_item_string(wb, "RECURRING");
    if(flags & HEALTH_ENTRY_FLAG_SAVED)
        buffer_json_add_array_item_string(wb, "SAVED");
    if(flags & HEALTH_ENTRY_FLAG_ACLK_QUEUED)
        buffer_json_add_array_item_string(wb, "ACLK_QUEUED");
    if(flags & HEALTH_ENTRY_FLAG_NO_CLEAR_NOTIFICATION)
        buffer_json_add_array_item_string(wb, "NO_CLEAR_NOTIFICATION");

    buffer_json_array_close(wb);
}
