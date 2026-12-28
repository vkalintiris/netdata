// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_RUST_H
#define NETDATA_HEALTH_RUST_H

#include "health.h"
#include "netdata-health-engine.h"

// The alert engine is in Rust (src/crates/netdata-health). It decides which alerts exist, their values and
// statuses, and what is sent. C gives it the host or the chart itself. The rules, also those for the locks, are in
// src/crates/netdata-health/src/interface.rs.

// For the alerts of a host that name none. Both are empty until its log is read.
static inline const char *health_script_of(RRDHOST *host) {
    return (const char *)netdata_health_settings_of(host)->script.data;
}

static inline const char *health_recipient_of(RRDHOST *host) {
    return (const char *)netdata_health_settings_of(host)->recipient.data;
}

// Writes as JSON what a name would stand for in the expressions of an alert on this chart, for /api/v1/variable.
void health_explain(RRDSET *st, const char *name, BUFFER *wb);

// A netdata_health_text_visitor_t that appends to a BUFFER.
void health_write_text(void *wb, nd_agent_bytes_t text);

// Where Rust writes members of the object that is open in a BUFFER, with the visitor above. It has to write at least one.
netdata_health_place_t health_place_in(BUFFER *wb);

// The alerts of a host or of a chart as they are now, in the order in which they were made:
//     CLEAN_HEALTH_ALERTS alerts = netdata_health_alerts_of_host(host);
//     health_foreach_alert(alerts, alert) { ... }
static inline void health_alerts_cleanup(netdata_health_alerts_t *alerts) {
    netdata_health_alerts_free(*alerts);
}

#define CLEAN_HEALTH_ALERTS _cleanup_(health_alerts_cleanup) netdata_health_alerts_t

#define health_foreach_alert(alerts, alert) \
    for(const netdata_health_alert_t *alert = (alerts).all; alert != (alerts).all + (alerts).count; alert++)

#endif // NETDATA_HEALTH_RUST_H
