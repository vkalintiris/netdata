// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_INTERNALS_H
#define NETDATA_HEALTH_INTERNALS_H

#include "health.h"
#include "health-rust.h"
#include "alert-rules.h"

static inline netdata_health_bytes_t health_bytes_of(const char *text) {
    return (netdata_health_bytes_t){ .data = (const uint8_t *)text, .len = text ? strlen(text) : 0 };
}

// a text of netdata_health_settings()
static inline const char *health_setting(netdata_health_bytes_t text) {
    return (const char *)text.data;
}

// Writes to the log what is wrong with a database that the alerts of alerts.d use. It is a sqlite3 *, or NULL if there is none.
netdata_health_sql_end_t health_sql_failed(struct sqlite3 *db, int rc);

#ifdef ENABLE_UNITTESTS
extern void (*health_sql_test_hook)(const char *sql);
#endif

#endif //NETDATA_HEALTH_INTERNALS_H
