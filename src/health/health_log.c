// SPDX-License-Identifier: GPL-3.0-or-later

// What both kinds of alerts in Rust need of the Agent's logs. The contract of each function is in
// src/crates/netdata-health/src/interface.rs.

#include "health_internals.h"

// ----------------------------------------------------------------------------
// the logs of the Agent

static ND_LOG_FIELD_PRIORITY priority_of(netdata_health_severity_t severity) {
    static const ND_LOG_FIELD_PRIORITY priorities[] = {
        [NETDATA_HEALTH_SEVERITY_DEBUG] = NDLP_DEBUG,
        [NETDATA_HEALTH_SEVERITY_INFO] = NDLP_INFO,
        [NETDATA_HEALTH_SEVERITY_NOTICE] = NDLP_NOTICE,
        [NETDATA_HEALTH_SEVERITY_WARNING] = NDLP_WARNING,
        [NETDATA_HEALTH_SEVERITY_ERROR] = NDLP_ERR,
        [NETDATA_HEALTH_SEVERITY_CRITICAL] = NDLP_CRIT,
    };
    return priorities[severity];
}

void nd_health_log(netdata_health_journal_t journal, netdata_health_severity_t severity, nd_agent_bytes_t text) {
    nd_log(journal == NETDATA_HEALTH_JOURNAL_ACCESS ? NDLS_ACCESS : NDLS_DAEMON, priority_of(severity),
           "%.*s", (int)text.len, (const char *)text.data);
}

void nd_health_log_event(const netdata_health_line_t *line) {
    CLEAN_STRING *node = nd_string_of(line->node);
    CLEAN_STRING *name = nd_string_of(line->name);
    CLEAN_STRING *chart_name = nd_string_of(line->chart_name);
    CLEAN_STRING *context = nd_string_of(line->context);
    CLEAN_STRING *class = nd_string_of(line->class_);
    CLEAN_STRING *component = nd_string_of(line->component);
    CLEAN_STRING *type = nd_string_of(line->type);
    CLEAN_STRING *recipient = nd_string_of(line->recipient);
    CLEAN_STRING *units = nd_string_of(line->units);
    CLEAN_STRING *summary = nd_string_of(line->summary);
    CLEAN_STRING *info = nd_string_of(line->info);
    CLEAN_STRING *status = nd_string_of(line->status);
    CLEAN_STRING *old_status = nd_string_of(line->old_status);
    const netdata_health_only_of_health_d_t *more = &line->only_of_health_d;
    CLEAN_STRING *exec = nd_string_of(more->exec);

    nd_uuid_t transition, hash;
    memcpy(transition, line->transition, sizeof(transition));
    memcpy(hash, more->hash, sizeof(hash));

    ND_LOG_STACK lgs[] = {
        ND_LOG_FIELD_UUID(NDF_MESSAGE_ID, &health_alert_transition_msgid),
        ND_LOG_FIELD_STR(NDF_NIDL_NODE, node),
        ND_LOG_FIELD_STR(NDF_NIDL_INSTANCE, chart_name),
        ND_LOG_FIELD_STR(NDF_NIDL_CONTEXT, context),
        ND_LOG_FIELD_U64(NDF_ALERT_ID, line->alert),
        ND_LOG_FIELD_UUID(NDF_ALERT_TRANSITION_ID, &transition),
        ND_LOG_FIELD_STR(NDF_ALERT_NAME, name),
        ND_LOG_FIELD_STR(NDF_ALERT_CLASS, class),
        ND_LOG_FIELD_STR(NDF_ALERT_COMPONENT, component),
        ND_LOG_FIELD_STR(NDF_ALERT_TYPE, type),
        ND_LOG_FIELD_STR(NDF_ALERT_RECIPIENT, recipient),
        ND_LOG_FIELD_STR(NDF_ALERT_UNITS, units),
        ND_LOG_FIELD_STR(NDF_ALERT_SUMMARY, summary),
        ND_LOG_FIELD_STR(NDF_ALERT_INFO, info),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE, line->value),
        ND_LOG_FIELD_DBL(NDF_ALERT_VALUE_OLD, line->old_value),
        ND_LOG_FIELD_STR(NDF_ALERT_STATUS, status),
        ND_LOG_FIELD_STR(NDF_ALERT_STATUS_OLD, old_status),
        ND_LOG_FIELD_I64(NDF_ALERT_DURATION, line->duration),
        // a number is written whatever it is, so without the rest the list ends here
        line->is_of_health_d ? ND_LOG_FIELD_U64(NDF_ALERT_UNIQUE_ID, more->number) : ND_LOG_FIELD_END(),
        ND_LOG_FIELD_U64(NDF_ALERT_EVENT_ID, more->event),
        ND_LOG_FIELD_UUID(NDF_ALERT_CONFIG_HASH, &hash),
        ND_LOG_FIELD_STR(NDF_ALERT_EXEC, exec),
        ND_LOG_FIELD_STR(NDF_ALERT_SOURCE, exec),
        ND_LOG_FIELD_I64(NDF_RESPONSE_CODE, more->exit_code),
        ND_LOG_FIELD_U64(NDF_ALERT_NOTIFICATION_REALTIME_USEC, more->due * USEC_PER_SEC),
        ND_LOG_FIELD_END(),
    };
    ND_LOG_STACK_PUSH(lgs);

    errno_clear();
    nd_log(NDLS_HEALTH, priority_of(line->severity), "%.*s", (int)line->text.len, (const char *)line->text.data);
}
