// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_RUST_H
#define NETDATA_HEALTH_RUST_H

#include "database/rrd.h"
#include "netdata-health-engine.h"

// The alert engine is in Rust (src/crates/netdata-health). It decides which alerts exist, their values and
// statuses, and what is sent. The rules for the locks are in src/crates/netdata-health/src/interface.rs.

// The engine of a host exists from the first open to the free, Between a close and the next open the
// host gets no alerts.
void health_rust_open(RRDHOST *host);
void health_rust_close(RRDHOST *host);
void health_rust_free(RRDHOST *host);

// Makes the alerts that fit a chart and that it does not have; without a name, of all prototypes.
void health_rust_attach(RRDSET *st, STRING *name);
void health_rust_detach_chart(RRDSET *st);
// Before a chart leaves the index of its host, with RRDSET_FLAG_INDEXED_ID cleared already. Takes over the reference `item`.
void health_rust_chart_leaves(RRDSET *st, const DICTIONARY_ITEM *item);
// After it: deletes its alerts, or leaves that to who has the engine. Never waits for an evaluation.
void health_rust_end_left(RRDHOST *host);
// Before a chart is freed: waits for those who read its alerts.
void health_rust_chart_goes(RRDSET *st);
void health_rust_detach_name(RRDHOST *host, STRING *name);
void health_rust_detach_all(RRDHOST *host);
// The host is not collected any more: it gets its alerts again when it is back.
void health_rust_disconnected(RRDHOST *host);

// Evaluates the alerts of a host and sends the notifications that are due. Makes next_run earlier if one is
// due before it.
void health_rust_pass(RRDHOST *host, time_t now, time_t *next_run, ONEWAYALLOC *owa);

// Writes as JSON what a name would stand for in the expressions of an alert on this chart, for /api/v1/variable.
void health_rust_explain(RRDSET *st, const char *name, BUFFER *wb);

// NULL for an empty text
STRING *health_string_of(netdata_health_bytes_t text);

// The alerts of a host or of a chart as they are now, in the order in which they were made:
//     CLEAN_HEALTH_WALK *walk = health_walk_host(host);
//     health_foreach_alert(walk, alert) { ... }
// The caller of health_walk_chart() holds a reference to the chart.
netdata_health_walk_t *health_walk_host(RRDHOST *host);
netdata_health_walk_t *health_walk_chart(RRDSET *st);

static inline void health_walk_cleanup(netdata_health_walk_t **walk) {
    netdata_health_walk_end(*walk);
}

#define CLEAN_HEALTH_WALK _cleanup_(health_walk_cleanup) netdata_health_walk_t

#define health_foreach_alert(walk, alert) \
    for(const netdata_health_alert_t *alert; (alert = netdata_health_walk_next(walk)) != NULL; )

// How many alerts of a chart have each status. The caller holds a reference to the chart.
netdata_health_chart_counts_t health_chart_counts(RRDSET *st);

netdata_health_versions_t health_versions(RRDHOST *host);

#endif // NETDATA_HEALTH_RUST_H
