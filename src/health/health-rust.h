// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_RUST_H
#define NETDATA_HEALTH_RUST_H

#include "database/rrd.h"
#include "netdata-health-engine.h"

// The alert engine is in Rust (src/crates/netdata-health). It decides which alerts exist, their values and
// statuses, and what is sent. The rules for the locks are in src/crates/netdata-health/src/interface.rs.

// The engine of a host exists from the first open, before others can see the host, to the free. Between a close and the next open
// the host gets no alerts.
void health_rust_open(RRDHOST *host);
void health_rust_close(RRDHOST *host);
void health_rust_free(RRDHOST *host);

// Before a chart leaves the index of its host, with RRDSET_FLAG_INDEXED_ID cleared already. Takes over the reference `item`.
void health_rust_chart_leaves(RRDSET *st, const DICTIONARY_ITEM *item);
// After it: deletes its alerts, or leaves that to who has the engine. Never waits for an evaluation.
void health_rust_end_left(RRDHOST *host);
// Before a chart is freed: waits for those who read its alerts.
void health_rust_chart_goes(RRDSET *st);
// The host is not collected any more: it gets its alerts again when it is back.
void health_rust_disconnected(RRDHOST *host);

// Health looks at a chart again in its next round over the hosts: it is new, or something of it changed that rules look at. After
// a change of its labels or its name, its alerts are made anew.
void health_chart_changed(RRDSET *st);
void health_chart_relabeled(RRDSET *st);

// Whether a host may have alerts. It may not when nobody wants them, without a database, and while it is away.
static inline bool health_is_on(RRDHOST *host) {
    return netdata_health_is_host_on(host->health_engine);
}

// For the alerts of a host that name none. Both are empty until its log is read.
static inline const char *health_script_of(RRDHOST *host) {
    return (const char *)netdata_health_settings_of(host->health_engine)->script.data;
}

static inline const char *health_recipient_of(RRDHOST *host) {
    return (const char *)netdata_health_settings_of(host->health_engine)->recipient.data;
}

// Writes as JSON what a name would stand for in the expressions of an alert on this chart, for /api/v1/variable.
void health_rust_explain(RRDSET *st, const char *name, BUFFER *wb);

// NULL for an empty text
STRING *health_string_of(netdata_health_bytes_t text);

// A netdata_health_text_visitor_t that appends to a BUFFER.
void health_write_text(void *wb, netdata_health_bytes_t text);

// Where Rust writes members of the object that is open in a BUFFER, with the visitor above. It has to write at least one.
netdata_health_place_t health_place_in(BUFFER *wb);

// The alerts of a host or of a chart as they are now, in the order in which they were made:
//     CLEAN_HEALTH_ALERTS alerts = health_alerts_of_host(host);
//     health_foreach_alert(alerts, alert) { ... }
// The caller of health_alerts_of_chart() holds a reference to the chart.
netdata_health_alerts_t health_alerts_of_host(RRDHOST *host);
netdata_health_alerts_t health_alerts_of_chart(RRDSET *st);

static inline void health_alerts_cleanup(netdata_health_alerts_t *alerts) {
    netdata_health_alerts_free(*alerts);
}

#define CLEAN_HEALTH_ALERTS _cleanup_(health_alerts_cleanup) netdata_health_alerts_t

#define health_foreach_alert(alerts, alert) \
    for(const netdata_health_alert_t *alert = (alerts).all; alert != (alerts).all + (alerts).count; alert++)

// How many alerts of a chart have each status. The caller holds a reference to the chart.
netdata_health_chart_counts_t health_chart_counts(RRDSET *st);

// Of both kinds of alerts.
netdata_health_node_counts_t health_counts(RRDHOST *host);
netdata_health_versions_t health_versions(RRDHOST *host);

#endif // NETDATA_HEALTH_RUST_H
