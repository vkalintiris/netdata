// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_INTERNALS_H
#define NETDATA_HEALTH_INTERNALS_H

#include "health.h"
#include "health-rust.h"
#include "daemon/rust-bytes.h"
#include "alert-rules.h"

// a text of netdata_health_settings()
static inline const char *health_setting(nd_agent_bytes_t text) {
    return (const char *)text.data;
}

// a number of a dimension
double health_read_dimension(RRDDIM *rd, netdata_health_reading_t reading);

// Writes to the log what is wrong with a database that the alerts of alerts.d use. It is a sqlite3 *, or NULL if there is none.
netdata_health_sql_end_t health_sql_failed(struct sqlite3 *db, int rc);

#endif //NETDATA_HEALTH_INTERNALS_H
