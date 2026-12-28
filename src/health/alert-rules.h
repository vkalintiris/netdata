// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ALERT_RULES_H
#define NETDATA_ALERT_RULES_H

#include "database/rrd.h"
#include "netdata-health-engine.h"

struct web_client;

// The alert rules of alerts.d, which src/crates/netdata-alerts runs on their own thread. The alerts of health.d are not
// involved: the two kinds only MUST NOT share a name.

#ifdef ENABLE_PROMQL

void alert_rules_main(void *ptr);

// Reads the files again; the alerts go on. `problems` gets what is wrong in them, a line for each problem. It can be NULL.
void alert_rules_load(BUFFER *problems);

// /api/v1/rules and /api/v1/alerts of Prometheus. They have no alerts of health.d.
int api_v1_rules(RRDHOST *host, struct web_client *w, char *url);
int api_v1_alerts(RRDHOST *host, struct web_client *w, char *url);

#else

static inline void alert_rules_load(BUFFER *problems __maybe_unused) { }

#endif

#endif // NETDATA_ALERT_RULES_H
