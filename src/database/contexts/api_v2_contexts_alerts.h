// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_API_V2_CONTEXTS_ALERTS_H
#define NETDATA_API_V2_CONTEXTS_ALERTS_H

#include "rrdcontext-internal.h"
#include "api_v2_contexts.h"

// Begins the list of alerts. With a transition, only the node and the context of its alert are looked at.
// Returns false if there is no such transition. Free the list with netdata_health_list_free().
bool rrdcontexts_v2_alerts_begin(struct rrdcontext_to_json_v2_data *ctl, bool has_lines);

// Adds the alerts that the charts of a context have. Returns true when the request selects any.
bool rrdcontext_matches_alert(struct rrdcontext_to_json_v2_data *ctl, RRDCONTEXT *rc);

// The list is gone after it.
void contexts_v2_alerts_to_json(BUFFER *wb, struct rrdcontext_to_json_v2_data *ctl);

ssize_t contexts_v2_alert_transitions_to_json(BUFFER *wb, struct rrdcontext_to_json_v2_data *ctl);

#endif //NETDATA_API_V2_CONTEXTS_ALERTS_H
