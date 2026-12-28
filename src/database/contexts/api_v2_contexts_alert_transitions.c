// SPDX-License-Identifier: GPL-3.0-or-later

#include "api_v2_contexts_alerts.h"
#include "health/health_internals.h"

struct alert_transitions_facets alert_transition_facets[] = {
    [ATF_STATUS] = {
        .id = "f_status",
        .name = "Alert Status",
        .query_param = "f_status",
        .order = 1,
    },
    [ATF_TYPE] = {
        .id = "f_type",
        .name = "Alert Type",
        .query_param = "f_type",
        .order = 2,
    },
    [ATF_ROLE] = {
        .id = "f_role",
        .name = "Recipient Role",
        .query_param = "f_role",
        .order = 3,
    },
    [ATF_CLASS] = {
        .id = "f_class",
        .name = "Alert Class",
        .query_param = "f_class",
        .order = 4,
    },
    [ATF_COMPONENT] = {
        .id = "f_component",
        .name = "Alert Component",
        .query_param = "f_component",
        .order = 5,
    },
    [ATF_NODE] = {
        .id = "f_node",
        .name = "Alert Node",
        .query_param = "f_node",
        .order = 6,
    },
    [ATF_ALERT_NAME] = {
        .id = "f_alert",
        .name = "Alert Name",
        .query_param = "f_alert",
        .order = 7,
    },
    [ATF_CHART_NAME] = {
        .id = "f_instance",
        .name = "Instance Name",
        .query_param = "f_instance",
        .order = 8,
    },
    [ATF_CONTEXT] = {
        .id = "f_context",
        .name = "Context",
        .query_param = "f_context",
        .order = 9,
    },

    // terminator
    [ATF_TOTAL_ENTRIES] = {
        .id = NULL,
        .name = NULL,
        .query_param = NULL,
        .order = 9999,
    }
};

static netdata_health_filter_t filter_of(struct rrdcontext_to_json_v2_data *ctl, ALERT_TRANSITION_FACET which) {
    const struct alert_transitions_facets *facet = &alert_transition_facets[which];
    return (netdata_health_filter_t){
        .id = nd_bytes_of_text(facet->id),
        .name = nd_bytes_of_text(facet->name),
        .order = facet->order,
        .pattern = nd_bytes_of_text(ctl->request->alerts.facets[which]),
    };
}

// Returns a negative number if nobody waits for the answer any more, or if there is no such page (-3).
ssize_t contexts_v2_alert_transitions_to_json(BUFFER *wb, struct rrdcontext_to_json_v2_data *ctl) {
    CLEAN_BUFFER *nodes = buffer_create(0, NULL);
    void *t;
    dfe_start_read(ctl->nodes.dict, t) {
        nd_uuid_t node;
        if(uuid_parse(t_dfe.name, node) == 0)
            buffer_memcat(nodes, node, sizeof(node));
    }
    dfe_done(t);

    netdata_health_question_t question = {
        .after = ctl->window.after,
        .before = ctl->window.before,
        .scope_contexts = nd_bytes_of_text(ctl->request->scope_contexts),
        .contexts = nd_bytes_of_text(ctl->request->contexts),
        .alerts = nd_bytes_of_text(ctl->request->alerts.alert),
        .transition = nd_bytes_of_text(ctl->request->alerts.transition),
        .nodes = (const void *)buffer_tostring(nodes),
        .node_count = buffer_strlen(nodes) / sizeof(nd_uuid_t),
        .status = filter_of(ctl, ATF_STATUS),
        .class_ = filter_of(ctl, ATF_CLASS),
        .type = filter_of(ctl, ATF_TYPE),
        .component = filter_of(ctl, ATF_COMPONENT),
        .recipient = filter_of(ctl, ATF_ROLE),
        .node = filter_of(ctl, ATF_NODE),
        .alert_name = filter_of(ctl, ATF_ALERT_NAME),
        .chart = filter_of(ctl, ATF_CHART_NAME),
        .chart_context = filter_of(ctl, ATF_CONTEXT),
        .anchor = ctl->request->alerts.global_id_anchor,
        .cursor = nd_bytes_of_text(ctl->request->alerts.cursor),
        .most = ctl->request->alerts.last,
        .default_script = nd_bytes_of_text(health_script_of(localhost)),
        .default_recipient = nd_bytes_of_text(health_recipient_of(localhost)),
        .is_mcp = ctl->options & CONTEXTS_OPTION_MCP,
        .is_rfc3339 = ctl->options & CONTEXTS_OPTION_RFC3339,
        .has_long_names = ctl->options & CONTEXTS_OPTION_JSON_LONG_KEYS,
        .has_definitions = ctl->options & CONTEXTS_OPTION_CONFIGURATIONS,
        .is_debug = ctl->options & CONTEXTS_OPTION_DEBUG,
    };
    nd_agent_poll_t poll = { .context = ctl, .go_on = rrdcontext_to_json_v2_goes_on };
    switch(netdata_health_history(&question, poll, health_place_in(wb), health_write_text, wb)) {
        case NETDATA_HEALTH_PAGE_OVER:
            return ctl->stopped;
        case NETDATA_HEALTH_PAGE_BAD_CURSOR:
            return -3;
        default:
            return 0;
    }
}
