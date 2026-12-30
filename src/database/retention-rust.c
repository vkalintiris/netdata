// SPDX-License-Identifier: GPL-3.0-or-later

// Which metrics have stored samples or may get some, for the crate `netdata-agent`. The contract is in
// src/crates/netdata-agent/src/sys/retention.rs.

#include "rrd.h"
#include "netdata-agent.h"

void nd_agent_metrics_are_empty(const uint8_t (*uuids)[16], size_t count, bool *are_empty) {
#ifdef ENABLE_DBENGINE
    for(size_t i = 0; i < count; i++) {
        nd_uuid_t uuid;
        uuid_copy(uuid, uuids[i]);

        // a tier that could not be opened may have samples that nobody sees
        are_empty[i] = dbengine_enabled && !dbengine_tiers_missing;
        for(size_t tier = 0; are_empty[i] && tier < nd_profile.storage_tiers; tier++) {
            STORAGE_INSTANCE *si = (STORAGE_INSTANCE *)multidb_ctx[tier];
            if(rrdeng_metric_is_needed(si, &uuid))
                are_empty[i] = false;
        }
    }
#else
    // no storage engine that could tell
    (void)uuids;
    memset(are_empty, 0, count * sizeof(*are_empty));
#endif
}
