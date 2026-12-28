// SPDX-License-Identifier: GPL-3.0-or-later

// Queries that give one value of a chart, for the crate `netdata-agent`. The contract of each function is in
// src/crates/netdata-agent/src/sys/lookup.rs.

#include "web/api/formatters/rrd2json.h"
#include "netdata-agent.h"

nd_agent_lookup_answer_t nd_agent_chart_lookup(RRDSET *chart, const nd_agent_lookup_t *lookup, void *scratch) {
    // the result of the previous query is not used any more
    onewayalloc_reset(scratch);

    nd_agent_lookup_answer_t answer = { .value = NAN };
    int is_empty = 0;
    time_t after = 0, before = 0;
    answer.status = rrdset2value_api_v1_with_owa(scratch,
                                  chart, NULL, &answer.value, lookup->dimensions, 1,
                                  lookup->after, lookup->before,
                                  time_grouping_txt2id(lookup->time_group), lookup->condition,
                                  0, lookup->options | RRDR_OPTION_SELECTED_TIER,
                                  &after, &before,
                                  NULL, NULL, NULL,
                                  &is_empty, NULL, 0, 0,
                                  QUERY_SOURCE_HEALTH, STORAGE_PRIORITY_SYNCHRONOUS);

    answer.is_empty = is_empty;
    answer.after = after;
    answer.before = before;
    return answer;
}
