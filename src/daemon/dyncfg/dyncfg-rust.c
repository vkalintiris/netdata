// SPDX-License-Identifier: GPL-3.0-or-later

// The configuration page for the crate `netdata-agent`. The contract of each function is in
// src/crates/netdata-agent/src/sys/page.rs.

#include "dyncfg.h"
#include "daemon/rust-bytes.h"

static nd_agent_page_command_t command_of(DYNCFG_CMDS cmd) {
    switch(cmd) {
        case DYNCFG_CMD_GET: return ND_AGENT_PAGE_COMMAND_GET;
        case DYNCFG_CMD_SCHEMA: return ND_AGENT_PAGE_COMMAND_SCHEMA;
        case DYNCFG_CMD_TEST: return ND_AGENT_PAGE_COMMAND_TEST;
        case DYNCFG_CMD_ADD: return ND_AGENT_PAGE_COMMAND_ADD;
        case DYNCFG_CMD_UPDATE: return ND_AGENT_PAGE_COMMAND_UPDATE;
        case DYNCFG_CMD_REMOVE: return ND_AGENT_PAGE_COMMAND_REMOVE;
        case DYNCFG_CMD_ENABLE: return ND_AGENT_PAGE_COMMAND_ENABLE;
        case DYNCFG_CMD_DISABLE: return ND_AGENT_PAGE_COMMAND_DISABLE;
        case DYNCFG_CMD_USERCONFIG: return ND_AGENT_PAGE_COMMAND_TO_FILE;
        case DYNCFG_CMD_RESTART:
        case DYNCFG_CMD_NONE: break;
    }
    return ND_AGENT_PAGE_COMMAND_RESTART;
}

static int ask(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name, BUFFER *payload,
               usec_t *stop_monotonic_ut __maybe_unused, bool *cancelled __maybe_unused, BUFFER *result,
               HTTP_ACCESS access __maybe_unused, const char *source, void *data) {
    nd_agent_page_request_t request = {
        .id = nd_bytes_of_text(id),
        .command = command_of(cmd),
        .added = nd_bytes_of_text(add_name),
        .source = nd_bytes_of_text(source),
        .is_saved = dyncfg_transaction_is_echo(transaction),
    };
    if(payload)
        request.payload = nd_bytes_of_buffer(payload);

    nd_agent_page_answer_t answer = (nd_agent_page_answer_t)data;
    return answer(&request, result);
}

static DYNCFG_STATUS status_of(nd_agent_page_status_t status) {
    switch(status) {
        case ND_AGENT_PAGE_STATUS_ACCEPTED: return DYNCFG_STATUS_ACCEPTED;
        case ND_AGENT_PAGE_STATUS_RUNNING: return DYNCFG_STATUS_RUNNING;
        case ND_AGENT_PAGE_STATUS_DISABLED: break;
    }
    return DYNCFG_STATUS_DISABLED;
}

static DYNCFG_SOURCE_TYPE origin_of(nd_agent_page_origin_t origin) {
    switch(origin) {
        case ND_AGENT_PAGE_ORIGIN_STOCK: return DYNCFG_SOURCE_TYPE_STOCK;
        case ND_AGENT_PAGE_ORIGIN_USER: return DYNCFG_SOURCE_TYPE_USER;
        case ND_AGENT_PAGE_ORIGIN_PAGE: return DYNCFG_SOURCE_TYPE_DYNCFG;
        case ND_AGENT_PAGE_ORIGIN_INTERNAL: break;
    }
    return DYNCFG_SOURCE_TYPE_INTERNAL;
}

void nd_agent_page_list(const nd_agent_page_item_t *item) {
    DYNCFG_CMDS cmds = DYNCFG_CMD_SCHEMA | DYNCFG_CMD_ENABLE | DYNCFG_CMD_DISABLE | DYNCFG_CMD_USERCONFIG;
    cmds |= item->is_place ? DYNCFG_CMD_ADD : DYNCFG_CMD_GET | DYNCFG_CMD_UPDATE;
    if(!item->is_place && item->origin == ND_AGENT_PAGE_ORIGIN_PAGE)
        cmds |= DYNCFG_CMD_REMOVE;
    if(item->has_test)
        cmds |= DYNCFG_CMD_TEST;

    dyncfg_add(&(struct dyncfg_add_inline_spec) {
        .host = localhost,
        .id = item->id,
        .path = item->path,
        .status = status_of(item->status),
        .type = item->is_place ? DYNCFG_TYPE_TEMPLATE : DYNCFG_TYPE_JOB,
        .source_type = origin_of(item->origin),
        .source = item->source,
        .cmds = cmds,
        .view_access = HTTP_ACCESS_NONE,
        .edit_access = HTTP_ACCESS_NONE,
        .cb = ask,
        .data = (void *)item->answer,
    });
}

void nd_agent_page_unlist(const char *id) {
    dyncfg_del(localhost, id);
}

void nd_agent_page_show(const char *id, nd_agent_page_status_t status) {
    dyncfg_status(localhost, id, status_of(status));
}

bool nd_agent_page_can_store(const char *id) {
    CLEAN_CHAR_P *file = dyncfg_escape_id_for_filename(id);
    return strlen(file) + strlen(".dyncfg") <= NAME_MAX;
}

int nd_agent_page_reply(BUFFER *to, uint16_t status, nd_agent_page_form_t form, nd_agent_bytes_t text) {
    if(form == ND_AGENT_PAGE_FORM_MESSAGE) {
        CLEAN_CHAR_P *message = strndupz((const char *)text.data, text.len);
        return dyncfg_default_response(to, status, message);
    }

    buffer_flush(to);
    buffer_memcat(to, text.data, text.len);
    to->content_type = form == ND_AGENT_PAGE_FORM_JSON ? CT_APPLICATION_JSON :
                       form == ND_AGENT_PAGE_FORM_YAML ? CT_APPLICATION_YAML :
                                                         CT_TEXT_PLAIN;
    return status;
}
