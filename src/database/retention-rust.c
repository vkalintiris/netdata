// SPDX-License-Identifier: GPL-3.0-or-later

// Which metrics have stored samples, for the crate `netdata-agent`. The contract is in
// src/crates/netdata-agent/src/sys/retention.rs.

#include "rrd.h"
#include "netdata-agent.h"

void nd_agent_metrics_are_empty(const uint8_t (*uuids)[16], size_t count, bool *are_empty) {
#ifdef ENABLE_DBENGINE
    for(size_t i = 0; i < count; i++) {
        nd_uuid_t uuid;
        uuid_copy(uuid, uuids[i]);

        are_empty[i] = dbengine_enabled;
        for(size_t tier = 0; are_empty[i] && tier < nd_profile.storage_tiers; tier++) {
            STORAGE_INSTANCE *si = (STORAGE_INSTANCE *)multidb_ctx[tier];
            time_t first_s = 0, last_s = 0;
            // a tier that is not there cannot tell
            if(!si || (rrdeng_metric_retention_by_uuid(si, &uuid, &first_s, &last_s) && first_s > 0))
                are_empty[i] = false;
        }
    }
#else
    // no storage engine that could tell
    (void)uuids;
    memset(are_empty, 0, count * sizeof(*are_empty));
#endif
}
