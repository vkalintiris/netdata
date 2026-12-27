// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_API_V2_CONTEXTS_ALERTS_H
#define NETDATA_API_V2_CONTEXTS_ALERTS_H

#include "rrdcontext-internal.h"
#include "api_v2_contexts.h"

void contexts_v2_alerts_to_json(BUFFER *wb, struct rrdcontext_to_json_v2_data *ctl, bool debug);
bool rrdcontext_matches_alert(struct rrdcontext_to_json_v2_data *ctl, RRDCONTEXT *rc);

// Adds the alerts of alerts.d on this node. True when the request selects any.
bool rrdcontexts_v2_add_alert_rules(struct rrdcontext_to_json_v2_data *ctl, RRDHOST *host);

void contexts_v2_alert_transitions_to_json(BUFFER *wb, struct rrdcontext_to_json_v2_data *ctl);

bool rrdcontexts_v2_init_alert_dictionaries(struct rrdcontext_to_json_v2_data *ctl, struct api_v2_contexts_request *req);
void rrdcontexts_v2_alerts_cleanup(struct rrdcontext_to_json_v2_data *ctl);

#endif //NETDATA_API_V2_CONTEXTS_ALERTS_H
