// SPDX-License-Identifier: GPL-3.0-or-later

// Statistics for the crate `netdata-agent`. The contract is in src/crates/netdata-agent/src/sys/statistics.rs.

#include "pulse-sqlite3.h"
#include "netdata-agent.h"

void nd_agent_count_sql(const nd_agent_sql_counts_t *counts) {
    internal_fatal(!nd_thread_runs_sql(), "THIS THREAD CANNOT RUN SQL");
    pulse_sqlite3_add(counts->ok, counts->failed, counts->busy, counts->locked, counts->rows);
}
