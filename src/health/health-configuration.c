// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the configuration of the alerts, which is in Rust: the settings of netdata.conf, the configuration page
// (DynCfg), and what the alerts of a rule are made from. The contract of each function that Rust calls (nd_health_*) is in
// src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"
#include "health-configuration.h"
#include "database/sqlite/sqlite_aclk_alert.h"
#include "database/sqlite/sqlite_health.h"

#define DYNCFG_ALERTS "health:alert:prototype"
#define DYNCFG_PATH "/health/alerts/prototypes"

static netdata_health_bytes_t bytes_of(const char *text) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)text, .len = text ? strlen(text) : 0 };
}

// free with freez()
static char *text_of(netdata_health_bytes_t text) {
    return text.len ? strndupz((const char *)text.data, text.len) : strdupz("");
}

static STRING *string_of(netdata_health_bytes_t text) {
    return text.len ? string_strndupz((const char *)text.data, text.len) : NULL;
}

void nd_health_log(netdata_health_severity_t severity, netdata_health_bytes_t text) {
    static const ND_LOG_FIELD_PRIORITY priorities[] = {
        [NETDATA_HEALTH_SEVERITY_DEBUG] = NDLP_DEBUG,
        [NETDATA_HEALTH_SEVERITY_INFO] = NDLP_INFO,
        [NETDATA_HEALTH_SEVERITY_WARNING] = NDLP_WARNING,
        [NETDATA_HEALTH_SEVERITY_ERROR] = NDLP_ERR,
    };
    nd_log(NDLS_DAEMON, priorities[severity], "%.*s", (int)text.len, (const char *)text.data);
}

// ----------------------------------------------------------------------------
// files

void health_configuration_load(void) {
    netdata_health_settings_t settings = {
        .user_directory = bytes_of(health_user_config_dir()),
        .stock_directory = bytes_of(health_globals.config.stock_enabled ? health_stock_config_dir() : NULL),
        .program = bytes_of(string2str(health_globals.config.default_exec)),
        .recipient = bytes_of(string2str(health_globals.config.default_recipient)),
        .repeat_warning = health_globals.config.default_warn_repeat_every,
        .repeat_critical = health_globals.config.default_crit_repeat_every,
        .enabled_alerts = bytes_of(string2str(health_globals.config.enabled_alerts)),
    };
    netdata_health_load(&settings);
}

// ----------------------------------------------------------------------------
// rules

RRD_ALERT_CONFIG *nd_health_config_new(const netdata_health_definition_t *d) {
    CLEAN_CHAR_P *time_group = text_of(d->time_group), *comparison = text_of(d->comparison);

    RRD_ALERT_CONFIG *ac = callocz(1, sizeof(*ac));
    memcpy(ac->hash_id, d->hash, sizeof(ac->hash_id));
    ac->name = string_of(d->name);
    ac->exec = string_of(d->exec);
    ac->recipient = string_of(d->recipient);
    ac->classification = string_of(d->class_);
    ac->component = string_of(d->component);
    ac->type = string_of(d->type);
    ac->source = string_of(d->source);
    ac->summary = string_of(d->summary);
    ac->info = string_of(d->info);
    ac->update_every = d->every;
    ac->alert_action_options = d->no_clear_notification ? ALERT_ACTION_OPTION_NO_CLEAR_NOTIFICATION : ALERT_ACTION_OPTION_NONE;

    ac->dimensions = string_of(d->dimensions);
    ac->time_group = time_grouping_txt2id(time_group);
    ac->time_group_condition = alerts_group_condition2id(comparison);
    ac->time_group_value = d->operand;
    ac->time_group_options = string_of(d->condition);
    ac->after = d->after;
    ac->before = d->before;
    ac->options = d->options;

    const netdata_health_formula_t *from[] = { &d->calculation, &d->warning, &d->critical };
    struct rrd_alert_expression *to[] = { &ac->calculation, &ac->warning, &ac->critical };
    for(size_t i = 0; i < _countof(to); i++) {
        if(from[i]->printed.len) {
            to[i]->source = string_of(from[i]->source);
            to[i]->printed = string_of(from[i]->printed);
        }
    }

    ac->delay_up_duration = d->delay_up;
    ac->delay_down_duration = d->delay_down;
    ac->delay_max_duration = d->delay_max;
    ac->delay_multiplier = d->delay_multiplier;
    ac->warn_repeat_every = d->repeat_warning;
    ac->crit_repeat_every = d->repeat_critical;
    return ac;
}

static void expression_cleanup(struct rrd_alert_expression *expression) {
    string_freez(expression->source);
    string_freez(expression->printed);
}

void nd_health_config_free(RRD_ALERT_CONFIG *ac) {
    string_freez(ac->name);
    string_freez(ac->exec);
    string_freez(ac->recipient);
    string_freez(ac->classification);
    string_freez(ac->component);
    string_freez(ac->type);
    string_freez(ac->source);
    string_freez(ac->summary);
    string_freez(ac->info);
    string_freez(ac->dimensions);
    string_freez(ac->time_group_options);
    expression_cleanup(&ac->calculation);
    expression_cleanup(&ac->warning);
    expression_cleanup(&ac->critical);
    freez(ac);
}

void nd_health_store(const netdata_health_definition_t *definition) {
    sql_alert_store_config(definition);
}

void nd_health_tell_cloud(const uint8_t (*hash)[16]) {
    nd_uuid_t hash_id;
    memcpy(hash_id, *hash, sizeof(hash_id));
    if(alert_hash_has_transitioned(&hash_id))
        return;

    char text[UUID_STR_LEN];
    uuid_unparse_lower(hash_id, text);
    aclk_send_alert_configuration(text);
}

void nd_health_renew(netdata_health_bytes_t name) {
    CLEAN_STRING *alert = string_of(name);
    health_renew_alerts_of_all_hosts(alert);
}

struct metadata_visit {
    prototype_metadata_cb_t visit;
    void *data;
};

static void visit_metadata(void *context, netdata_health_bytes_t type, netdata_health_bytes_t component,
                           netdata_health_bytes_t class, netdata_health_bytes_t recipient) {
    struct metadata_visit *to = context;
    CLEAN_STRING *t = string_of(type), *co = string_of(component), *cl = string_of(class), *r = string_of(recipient);
    to->visit(to->data, t, co, cl, r);
}

void health_prototype_metadata_foreach(void *data, prototype_metadata_cb_t cb) {
    netdata_health_alerts(visit_metadata, &(struct metadata_visit){ cb, data });
}

// ----------------------------------------------------------------------------
// the configuration page

// free with freez()
static char *dyncfg_id_of(netdata_health_bytes_t name) {
    size_t size = strlen(DYNCFG_ALERTS ":") + name.len + 1;
    char *id = mallocz(size);
    snprintfz(id, size, DYNCFG_ALERTS "%s%.*s", name.len ? ":" : "", (int)name.len, (const char *)name.data);
    return id;
}

bool health_dyncfg_can_store(const char *id) {
    CLEAN_CHAR_P *file = dyncfg_escape_id_for_filename(id);
    return strlen(file) + strlen(".dyncfg") <= NAME_MAX;
}

static netdata_health_command_t command_of(DYNCFG_CMDS cmd) {
    switch(cmd) {
        case DYNCFG_CMD_GET: return NETDATA_HEALTH_COMMAND_GET;
        case DYNCFG_CMD_SCHEMA: return NETDATA_HEALTH_COMMAND_SCHEMA;
        case DYNCFG_CMD_TEST: return NETDATA_HEALTH_COMMAND_TEST;
        case DYNCFG_CMD_ADD: return NETDATA_HEALTH_COMMAND_ADD;
        case DYNCFG_CMD_UPDATE: return NETDATA_HEALTH_COMMAND_UPDATE;
        case DYNCFG_CMD_REMOVE: return NETDATA_HEALTH_COMMAND_REMOVE;
        case DYNCFG_CMD_ENABLE: return NETDATA_HEALTH_COMMAND_ENABLE;
        case DYNCFG_CMD_DISABLE: return NETDATA_HEALTH_COMMAND_DISABLE;
        case DYNCFG_CMD_USERCONFIG: return NETDATA_HEALTH_COMMAND_TO_FILE;
        case DYNCFG_CMD_RESTART:
        case DYNCFG_CMD_NONE: break;
    }
    return NETDATA_HEALTH_COMMAND_RESTART;
}

static void write_text(void *data, netdata_health_bytes_t text) {
    buffer_memcat(data, text.data, text.len);
}

int dyncfg_health_cb(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name,
                     BUFFER *payload, usec_t *stop_monotonic_ut __maybe_unused, bool *cancelled __maybe_unused,
                     BUFFER *result, HTTP_ACCESS access __maybe_unused, const char *source __maybe_unused,
                     void *data __maybe_unused) {
    // a name is one word: what follows another ':' is not looked at
    CLEAN_CHAR_P *copy = strdupz(id);
    char *words[100] = { NULL };
    size_t count = quoted_strings_splitter_dyncfg_id(copy, words, _countof(words));

    static const struct { const char *word, *error; } expected[] = {
        { "health", "first component of id is not 'health'" },
        { "alert", "second component of id is not 'alert'" },
        { "prototype", "third component of id is not 'prototype'" },
    };
    for(size_t i = 0; i < _countof(expected); i++) {
        const char *word = get_word(words, count, i);
        if(!word || strcmp(word, expected[i].word) != 0)
            return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, expected[i].error);
    }

    netdata_health_bytes_t json = { 0 };
    if(payload)
        json = (netdata_health_bytes_t){ .data = (const uint8_t *)buffer_tostring(payload), .len = buffer_strlen(payload) };

    const char *name = get_word(words, count, _countof(expected));
    if(cmd & (DYNCFG_CMD_ADD | DYNCFG_CMD_UPDATE | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE) &&
        !dyncfg_transaction_is_echo(transaction)) {
        CLEAN_CHAR_P *whole_id = dyncfg_id_of(bytes_of(name ? name : add_name));
        if(!health_dyncfg_can_store(whole_id))
            return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, "the name of the alert is too long");
    }

    CLEAN_BUFFER *answer = buffer_create(0, NULL);
    int status = netdata_health_configure(
        command_of(cmd), bytes_of(name), bytes_of(add_name), json,
        dyncfg_transaction_is_echo(transaction), write_text, answer);

    if(status != HTTP_RESP_OK || !(cmd & (DYNCFG_CMD_GET | DYNCFG_CMD_USERCONFIG)))
        return dyncfg_default_response(result, status, buffer_tostring(answer));

    buffer_flush(result);
    buffer_memcat(result, buffer_tostring(answer), buffer_strlen(answer));
    result->content_type = cmd == DYNCFG_CMD_GET ? CT_APPLICATION_JSON : CT_TEXT_PLAIN;
    return status;
}

void nd_health_list(netdata_health_bytes_t name, netdata_health_bytes_t source, netdata_health_author_t author, bool is_on) {
    CLEAN_CHAR_P *id = dyncfg_id_of(name), *place = text_of(source);
    DYNCFG_SOURCE_TYPE source_type = author == NETDATA_HEALTH_AUTHOR_STOCK ? DYNCFG_SOURCE_TYPE_STOCK :
                                     author == NETDATA_HEALTH_AUTHOR_USER  ? DYNCFG_SOURCE_TYPE_USER :
                                                                             DYNCFG_SOURCE_TYPE_DYNCFG;
    dyncfg_add(&(struct dyncfg_add_inline_spec) {
        .host = localhost,
        .id = id,
        .path = DYNCFG_PATH,
        .status = is_on ? DYNCFG_STATUS_ACCEPTED : DYNCFG_STATUS_DISABLED,
        .type = DYNCFG_TYPE_JOB,
        .source_type = source_type,
        .source = place,
        .cmds = DYNCFG_CMD_SCHEMA | DYNCFG_CMD_GET | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE | DYNCFG_CMD_UPDATE |
                DYNCFG_CMD_USERCONFIG | (source_type == DYNCFG_SOURCE_TYPE_DYNCFG ? DYNCFG_CMD_REMOVE : 0),
        .view_access = HTTP_ACCESS_NONE,
        .edit_access = HTTP_ACCESS_NONE,
        .cb = dyncfg_health_cb,
    });
}

void nd_health_list_place(void) {
    dyncfg_add(&(struct dyncfg_add_inline_spec) {
        .host = localhost,
        .id = DYNCFG_ALERTS,
        .path = DYNCFG_PATH,
        .status = DYNCFG_STATUS_ACCEPTED,
        .type = DYNCFG_TYPE_TEMPLATE,
        .source_type = DYNCFG_SOURCE_TYPE_INTERNAL,
        .source = "internal",
        .cmds = DYNCFG_CMD_SCHEMA | DYNCFG_CMD_ADD | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE | DYNCFG_CMD_USERCONFIG,
        .view_access = HTTP_ACCESS_NONE,
        .edit_access = HTTP_ACCESS_NONE,
        .cb = dyncfg_health_cb,
    });
}

void nd_health_unlist(netdata_health_bytes_t name) {
    CLEAN_CHAR_P *id = dyncfg_id_of(name);
    dyncfg_del(localhost, id);
}

void nd_health_show(netdata_health_bytes_t name, bool is_on) {
    CLEAN_CHAR_P *id = dyncfg_id_of(name);
    dyncfg_status(localhost, id, is_on ? DYNCFG_STATUS_ACCEPTED : DYNCFG_STATUS_DISABLED);
}

// ----------------------------------------------------------------------------
// the trace of a test

void nd_health_trace_file(netdata_health_bytes_t path __maybe_unused) {
#ifdef NETDATA_HEALTH_TRACE
    CLEAN_CHAR_P *filename = text_of(path);
    HEALTH_TRACE(file(filename));
#endif
}

void nd_health_trace_problem(netdata_health_bytes_t text __maybe_unused) {
#ifdef NETDATA_HEALTH_TRACE
    CLEAN_CHAR_P *message = text_of(text);
    HEALTH_TRACE(problem(message));
#endif
}

void nd_health_trace_definition(const netdata_health_definition_t *definition __maybe_unused, size_t line __maybe_unused,
                                netdata_health_bytes_t hashed __maybe_unused, netdata_health_bytes_t why __maybe_unused) {
#ifdef NETDATA_HEALTH_TRACE
    CLEAN_CHAR_P *text = text_of(hashed), *reason = text_of(why);
    HEALTH_TRACE(definition(definition, line, text, why.len ? reason : NULL));
#endif
}
