// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the configuration of the alerts, which is in Rust: the files of health.d, and the configuration page (DynCfg) of
// both kinds of alerts. The contract of each function that Rust calls (nd_health_*) is in
// src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"
#include "health-configuration.h"

// free with freez()
static char *text_of(netdata_health_bytes_t text) {
    return text.len ? strndupz((const char *)text.data, text.len) : strdupz("");
}

// ----------------------------------------------------------------------------
// files

void health_configuration_load(void) {
    netdata_health_load(health_bytes_of(health_user_config_dir()),
                        health_bytes_of(netdata_health_settings()->is_stock_used ? health_stock_config_dir() : NULL));
}

// ----------------------------------------------------------------------------
// the configuration page

// How the kinds differ there.
static const struct kind {
    const char *root;       // the id of the place for new ones, and what those of the alerts begin with
    const char *path;
    DYNCFG_CMDS more;       // what the other one cannot do
    DYNCFG_STATUS on;       // of an alert that somebody switched on
} kinds[] = {
    // the first one is that of a caller without data
    [NETDATA_HEALTH_KIND_HEALTH_D] = {
        .root = "health:alert:prototype",
        .path = "/health/alerts/prototypes",
        .on = DYNCFG_STATUS_ACCEPTED,
    },
    [NETDATA_HEALTH_KIND_ALERTS_D] = {
        .root = "health:alert:rule",
        .path = "/alerts/rules",
        .more = DYNCFG_CMD_TEST,
        .on = DYNCFG_STATUS_RUNNING,
    },
};

// free with freez()
static char *dyncfg_id_of(netdata_health_kind_t kind, netdata_health_bytes_t name) {
    const char *root = kinds[kind].root;
    size_t size = strlen(root) + 1 + name.len + 1;
    char *id = mallocz(size);
    snprintfz(id, size, "%s%s%.*s", root, name.len ? ":" : "", (int)name.len, (const char *)name.data);
    return id;
}

// Whether DynCfg can store a change of this id. The change must be refused before it is used: else it is gone after a restart.
static bool can_store(const char *id) {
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

// The name in the id of an alert of health.d, or NULL. It is one word: what follows another ':' is not looked at. Sets the error if
// the id is not one of theirs. Changes the id.
static const char *name_in(char *id, const char **error) {
    char *words[100] = { NULL };
    size_t count = quoted_strings_splitter_dyncfg_id(id, words, _countof(words));

    static const struct { const char *word, *error; } expected[] = {
        { "health", "first component of id is not 'health'" },
        { "alert", "second component of id is not 'alert'" },
        { "prototype", "third component of id is not 'prototype'" },
    };
    for(size_t i = 0; i < _countof(expected); i++) {
        const char *word = get_word(words, count, i);
        if(!word || strcmp(word, expected[i].word) != 0) {
            *error = expected[i].error;
            return NULL;
        }
    }
    return get_word(words, count, _countof(expected));
}

int dyncfg_health_cb(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name,
                     BUFFER *payload, usec_t *stop_monotonic_ut __maybe_unused, bool *cancelled __maybe_unused,
                     BUFFER *result, HTTP_ACCESS access __maybe_unused, const char *source, void *data) {
    netdata_health_kind_t kind = (netdata_health_kind_t)(uintptr_t)data;
    CLEAN_CHAR_P *copy = strdupz(id);
    const char *name = NULL, *error = NULL;
    if(kind == NETDATA_HEALTH_KIND_HEALTH_D)
        name = name_in(copy, &error);
    else if(strlen(id) > strlen(kinds[kind].root))
        name = id + strlen(kinds[kind].root) + 1; // all of it
    if(error)
        return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, error);

    bool is_saved = dyncfg_transaction_is_echo(transaction);
    if(cmd & (DYNCFG_CMD_ADD | DYNCFG_CMD_UPDATE | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE) && !is_saved) {
        CLEAN_CHAR_P *whole_id = dyncfg_id_of(kind, health_bytes_of(name ? name : add_name));
        if(!can_store(whole_id))
            return dyncfg_default_response(result, HTTP_RESP_BAD_REQUEST, "the name of the alert is too long");
    }

    netdata_health_bytes_t json = { 0 };
    if(payload)
        json = (netdata_health_bytes_t){ .data = (const uint8_t *)buffer_tostring(payload), .len = buffer_strlen(payload) };

    CLEAN_BUFFER *answer = buffer_create(0, NULL);
    netdata_health_answered_t answered = netdata_health_configure(
        kind, command_of(cmd), health_bytes_of(name), health_bytes_of(add_name), json, health_bytes_of(source), is_saved,
        health_write_text, answer);
    if(answered.form == NETDATA_HEALTH_FORM_MESSAGE)
        return dyncfg_default_response(result, answered.status, buffer_tostring(answer));

    buffer_flush(result);
    buffer_memcat(result, buffer_tostring(answer), buffer_strlen(answer));
    result->content_type = answered.form == NETDATA_HEALTH_FORM_JSON ? CT_APPLICATION_JSON :
                           answered.form == NETDATA_HEALTH_FORM_YAML ? CT_APPLICATION_YAML :
                                                                       CT_TEXT_PLAIN;
    return answered.status;
}

static void list(netdata_health_kind_t kind, const char *id, DYNCFG_TYPE type, DYNCFG_STATUS status,
                 DYNCFG_SOURCE_TYPE source_type, const char *source, DYNCFG_CMDS cmds) {
    dyncfg_add(&(struct dyncfg_add_inline_spec) {
        .host = localhost,
        .id = id,
        .path = kinds[kind].path,
        .status = status,
        .type = type,
        .source_type = source_type,
        .source = source,
        .cmds = DYNCFG_CMD_SCHEMA | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE | DYNCFG_CMD_USERCONFIG | kinds[kind].more | cmds,
        .view_access = HTTP_ACCESS_NONE,
        .edit_access = HTTP_ACCESS_NONE,
        .cb = dyncfg_health_cb,
        .data = (void *)(uintptr_t)kind,
    });
}

void nd_health_list(netdata_health_kind_t kind, netdata_health_bytes_t name, netdata_health_bytes_t source,
                    netdata_health_author_t author, bool is_on) {
    CLEAN_CHAR_P *id = dyncfg_id_of(kind, name), *place = text_of(source);
    DYNCFG_SOURCE_TYPE source_type = author == NETDATA_HEALTH_AUTHOR_STOCK ? DYNCFG_SOURCE_TYPE_STOCK :
                                     author == NETDATA_HEALTH_AUTHOR_USER  ? DYNCFG_SOURCE_TYPE_USER :
                                                                             DYNCFG_SOURCE_TYPE_DYNCFG;
    list(kind, id, DYNCFG_TYPE_JOB, is_on ? DYNCFG_STATUS_ACCEPTED : DYNCFG_STATUS_DISABLED, source_type, place,
         DYNCFG_CMD_GET | DYNCFG_CMD_UPDATE | (source_type == DYNCFG_SOURCE_TYPE_DYNCFG ? DYNCFG_CMD_REMOVE : 0));
}

void nd_health_list_place(netdata_health_kind_t kind) {
    list(kind, kinds[kind].root, DYNCFG_TYPE_TEMPLATE, DYNCFG_STATUS_ACCEPTED, DYNCFG_SOURCE_TYPE_INTERNAL, "internal",
         DYNCFG_CMD_ADD);
}

bool nd_health_is_listed(netdata_health_kind_t kind, netdata_health_bytes_t name) {
    CLEAN_CHAR_P *id = dyncfg_id_of(kind, name);
    return dyncfg_exists(id);
}

void nd_health_unlist(netdata_health_kind_t kind, netdata_health_bytes_t name) {
    CLEAN_CHAR_P *id = dyncfg_id_of(kind, name);
    dyncfg_del(localhost, id);
}

void nd_health_show(netdata_health_kind_t kind, netdata_health_bytes_t name, bool is_on) {
    CLEAN_CHAR_P *id = dyncfg_id_of(kind, name);
    dyncfg_status(localhost, id, is_on ? kinds[kind].on : DYNCFG_STATUS_DISABLED);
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
