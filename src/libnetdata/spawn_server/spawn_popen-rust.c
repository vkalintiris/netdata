// SPDX-License-Identifier: GPL-3.0-or-later

// Processes for the crate `netdata-agent`. The contract is in src/crates/netdata-agent/src/sys/processes.rs.

#include "daemon/rust-bytes.h"

nd_agent_process_state_t nd_agent_process_wait(POPEN_INSTANCE *process, int timeout_ms, int *code) {
    switch(spawn_popen_timedwait(process, timeout_ms, code)) {
        case SPAWN_TIMEDWAIT_EXITED: return ND_AGENT_PROCESS_STATE_ENDED;
        case SPAWN_TIMEDWAIT_RUNNING: return ND_AGENT_PROCESS_STATE_RUNNING;
        case SPAWN_TIMEDWAIT_ERROR: break;
    }
    return ND_AGENT_PROCESS_STATE_LOST;
}
