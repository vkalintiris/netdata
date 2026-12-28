// SPDX-License-Identifier: GPL-3.0-or-later

// The Agent as a whole, for the crate `netdata-agent`. The contract of each function is in
// src/crates/netdata-agent/src/sys/services.rs.

#include "common.h"
#include "netdata-agent.h"

bool nd_agent_service_goes_on(nd_agent_service_t service) {
    switch(service) {
        case ND_AGENT_SERVICE_HEALTH:
            return service_running(SERVICE_HEALTH);
    }
    return false;
}

bool nd_agent_ends(void) {
    return exit_initiated_get() || nd_thread_signaled_to_cancel();
}
