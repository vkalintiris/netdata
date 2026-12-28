// SPDX-License-Identifier: GPL-3.0-or-later

// Operations for the crate `netdata-agent`. The contract of each function is in
// src/crates/netdata-agent/src/sys/operations.rs.

#include "operations.h"
#include "netdata-agent.h"

PROMQL_OPERATION *nd_agent_operation_begin(void) {
    PROMQL_OPERATION *operation = mallocz(sizeof(*operation));
    if(!promql_operation_begin(operation, -1)) {
        freez(operation);
        return NULL;
    }
    return operation;
}

bool *nd_agent_operation_stop(PROMQL_OPERATION *operation) {
    return &operation->stop;
}

void nd_agent_operation_end(PROMQL_OPERATION *operation) {
    promql_operation_end(operation);
    freez(operation);
}
