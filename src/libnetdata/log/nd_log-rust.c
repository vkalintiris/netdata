// SPDX-License-Identifier: GPL-3.0-or-later

// Lines of the logs for the crate `netdata-agent`. The contract is in src/crates/netdata-agent/src/sys/log.rs.

#include "daemon/rust-bytes.h"

#define MOST_FIELDS 32

static ND_LOG_SOURCES source_of(nd_agent_journal_t journal) {
    switch(journal) {
        case ND_AGENT_JOURNAL_ACCESS: return NDLS_ACCESS;
        case ND_AGENT_JOURNAL_HEALTH: return NDLS_HEALTH;
        case ND_AGENT_JOURNAL_DAEMON: break;
    }
    return NDLS_DAEMON;
}

static ND_LOG_FIELD_PRIORITY priority_of(nd_agent_priority_t priority) {
    switch(priority) {
        case ND_AGENT_PRIORITY_DEBUG: return NDLP_DEBUG;
        case ND_AGENT_PRIORITY_INFO: return NDLP_INFO;
        case ND_AGENT_PRIORITY_NOTICE: return NDLP_NOTICE;
        case ND_AGENT_PRIORITY_WARNING: return NDLP_WARNING;
        case ND_AGENT_PRIORITY_CRITICAL: return NDLP_CRIT;
        case ND_AGENT_PRIORITY_ERROR: break;
    }
    return NDLP_ERR;
}

static ND_LOG_FIELD_ID field_of(nd_agent_log_field_t field) {
    switch(field) {
        case ND_AGENT_LOG_FIELD_MESSAGE_ID: return NDF_MESSAGE_ID;
        case ND_AGENT_LOG_FIELD_NIDL_NODE: return NDF_NIDL_NODE;
        case ND_AGENT_LOG_FIELD_NIDL_INSTANCE: return NDF_NIDL_INSTANCE;
        case ND_AGENT_LOG_FIELD_NIDL_CONTEXT: return NDF_NIDL_CONTEXT;
        case ND_AGENT_LOG_FIELD_ALERT_ID: return NDF_ALERT_ID;
        case ND_AGENT_LOG_FIELD_ALERT_UNIQUE_ID: return NDF_ALERT_UNIQUE_ID;
        case ND_AGENT_LOG_FIELD_ALERT_EVENT_ID: return NDF_ALERT_EVENT_ID;
        case ND_AGENT_LOG_FIELD_ALERT_TRANSITION_ID: return NDF_ALERT_TRANSITION_ID;
        case ND_AGENT_LOG_FIELD_ALERT_CONFIG_HASH: return NDF_ALERT_CONFIG_HASH;
        case ND_AGENT_LOG_FIELD_ALERT_NAME: return NDF_ALERT_NAME;
        case ND_AGENT_LOG_FIELD_ALERT_CLASS: return NDF_ALERT_CLASS;
        case ND_AGENT_LOG_FIELD_ALERT_COMPONENT: return NDF_ALERT_COMPONENT;
        case ND_AGENT_LOG_FIELD_ALERT_TYPE: return NDF_ALERT_TYPE;
        case ND_AGENT_LOG_FIELD_ALERT_EXEC: return NDF_ALERT_EXEC;
        case ND_AGENT_LOG_FIELD_ALERT_RECIPIENT: return NDF_ALERT_RECIPIENT;
        case ND_AGENT_LOG_FIELD_ALERT_UNITS: return NDF_ALERT_UNITS;
        case ND_AGENT_LOG_FIELD_ALERT_SUMMARY: return NDF_ALERT_SUMMARY;
        case ND_AGENT_LOG_FIELD_ALERT_INFO: return NDF_ALERT_INFO;
        case ND_AGENT_LOG_FIELD_ALERT_SOURCE: return NDF_ALERT_SOURCE;
        case ND_AGENT_LOG_FIELD_ALERT_VALUE: return NDF_ALERT_VALUE;
        case ND_AGENT_LOG_FIELD_ALERT_VALUE_OLD: return NDF_ALERT_VALUE_OLD;
        case ND_AGENT_LOG_FIELD_ALERT_STATUS: return NDF_ALERT_STATUS;
        case ND_AGENT_LOG_FIELD_ALERT_STATUS_OLD: return NDF_ALERT_STATUS_OLD;
        case ND_AGENT_LOG_FIELD_ALERT_DURATION: return NDF_ALERT_DURATION;
        case ND_AGENT_LOG_FIELD_ALERT_NOTIFICATION_REALTIME_USEC: return NDF_ALERT_NOTIFICATION_REALTIME_USEC;
        case ND_AGENT_LOG_FIELD_RESPONSE_CODE: return NDF_RESPONSE_CODE;
    }
    fatal("there is no field %d", (int)field);
}

// What the entries of the stack point to.
typedef union {
    char *text;
    nd_uuid_t uuid;
} held_t;

static struct log_stack_entry entry_of(const nd_agent_log_entry_t *field, held_t *held) {
    ND_LOG_FIELD_ID id = field_of(field->field);
    switch(field->value) {
        case ND_AGENT_LOG_VALUE_UNSIGNED:
            return ND_LOG_FIELD_U64(id, field->unsigned_number);

        case ND_AGENT_LOG_VALUE_SIGNED:
            return ND_LOG_FIELD_I64(id, field->signed_number);

        case ND_AGENT_LOG_VALUE_REAL:
            return ND_LOG_FIELD_DBL(id, field->real);

        case ND_AGENT_LOG_VALUE_UUID:
            fatal_assert(field->text.len == sizeof(held->uuid));
            memcpy(held->uuid, field->text.data, sizeof(held->uuid));
            return ND_LOG_FIELD_UUID(id, &held->uuid);

        case ND_AGENT_LOG_VALUE_TEXT:
            break;
    }
    held->text = strndupz((const char *)field->text.data, field->text.len);
    return ND_LOG_FIELD_TXT(id, held->text);
}

static void write_line(nd_agent_journal_t journal, nd_agent_priority_t priority, nd_agent_bytes_t text) {
    nd_log(source_of(journal), priority_of(priority), "%.*s", (int)text.len, (const char *)text.data);
}

void nd_agent_log(nd_agent_journal_t journal, nd_agent_priority_t priority, nd_agent_bytes_t text,
                  const nd_agent_log_entry_t *fields, size_t count) {
    if(!count) {
        write_line(journal, priority, text);
        return;
    }

    fatal_assert(count <= MOST_FIELDS);
    held_t held[MOST_FIELDS];
    {
        ND_LOG_STACK lgs[MOST_FIELDS + 1];
        for(size_t i = 0; i < count; i++)
            lgs[i] = entry_of(&fields[i], &held[i]);
        lgs[count] = ND_LOG_FIELD_END();
        ND_LOG_STACK_PUSH(lgs);

        // the fields say what it is about, and not the last error of the thread
        errno_clear();
        write_line(journal, priority, text);
    }
    for(size_t i = 0; i < count; i++) {
        if(fields[i].value == ND_AGENT_LOG_VALUE_TEXT)
            freez(held[i].text);
    }
}
