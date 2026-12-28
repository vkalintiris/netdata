// SPDX-License-Identifier: GPL-3.0-or-later

#include "api_v2_contexts.h"
#include "health/health_internals.h"

bool rrdcontext_matches_alert(struct rrdcontext_to_json_v2_data *ctl, RRDCONTEXT *rc) {
    bool matches = false;
    RRDINSTANCE *ri;
    dfe_start_read(rc->rrdinstances, ri) {
        RRDSET_ACQUIRED *rsa = rrdinstance_rrdset_acquire((RRDINSTANCE_ACQUIRED *)ri_dfe.item);
        if(rsa) {
            if(netdata_health_list_chart(ctl->alerts, rrdset_acquired_to_rrdset(rsa)))
                matches = true;
            rrdset_acquired_release(rsa);
        }
    }
    dfe_done(ri);

    return matches;
}

static SIMPLE_PATTERN *pattern_of(netdata_health_bytes_t text) {
    CLEAN_CHAR_P *list = strndupz((const char *)text.data, text.len);
    return string_to_simple_pattern(list);
}

// Shows only the alert that a transition is about.
static void select_alert(void *data, netdata_health_bytes_t node, netdata_health_bytes_t context) {
    struct rrdcontext_to_json_v2_data *ctl = data;

    simple_pattern_free(ctl->nodes.scope_pattern);
    simple_pattern_free(ctl->nodes.pattern);
    ctl->nodes.scope_pattern = pattern_of(node);
    ctl->nodes.pattern = NULL;

    if(context.len) {
        simple_pattern_free(ctl->contexts.scope_pattern);
        simple_pattern_free(ctl->contexts.pattern);
        ctl->contexts.scope = NULL;
        ctl->contexts.scope_pattern = pattern_of(context);
        ctl->contexts.pattern = NULL;
    }
}

bool rrdcontexts_v2_alerts_begin(struct rrdcontext_to_json_v2_data *ctl, bool has_lines) {
    const struct api_v2_contexts_request *req = ctl->request;
    const CONTEXTS_ALERT_STATUS status = req->alerts.status;

    netdata_health_list_question_t question = {
        .scope_contexts = health_bytes_of(req->scope_contexts),
        .contexts = health_bytes_of(req->contexts),
        .alerts = health_bytes_of(req->alerts.alert),
        .transition = health_bytes_of(req->alerts.transition),
        .statuses = {
            .uninitialized = status & CONTEXT_ALERT_UNINITIALIZED,
            .undefined = status & CONTEXT_ALERT_UNDEFINED,
            .clear = status & CONTEXT_ALERT_CLEAR,
            .raised = status & CONTEXT_ALERT_RAISED,
            .warning = status & CONTEXT_ALERT_WARNING,
            .critical = status & CONTEXT_ALERT_CRITICAL,
        },
        .has_names = req->options & CONTEXTS_OPTION_SUMMARY,
        .has_alerts = req->options & CONTEXTS_OPTION_INSTANCES,
        .has_values = req->options & CONTEXTS_OPTION_VALUES,
        .is_mcp = req->options & CONTEXTS_OPTION_MCP,
        .is_rfc3339 = req->options & CONTEXTS_OPTION_RFC3339,
        .has_long_names = req->options & CONTEXTS_OPTION_JSON_LONG_KEYS,
        .has_lines = has_lines,
        .most = req->cardinality_limit,
    };
    ctl->alerts = netdata_health_list_new(&question, select_alert, ctl);
    return ctl->alerts != NULL;
}

void contexts_v2_alerts_to_json(BUFFER *wb, struct rrdcontext_to_json_v2_data *ctl) {
    // without any of these the answer has no members
    if(!(ctl->request->options & (CONTEXTS_OPTION_SUMMARY | CONTEXTS_OPTION_INSTANCES | CONTEXTS_OPTION_VALUES)))
        return;

    netdata_health_list_write(ctl->alerts, health_place_in(wb), health_write_text, wb);
    ctl->alerts = NULL;
}
