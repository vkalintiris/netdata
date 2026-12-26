// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ALERT_RULES_H
#define NETDATA_ALERT_RULES_H

#include "libnetdata/libnetdata.h"

// The alert rules of alerts.d, which src/crates/netdata-alerts runs on their own thread. The alerts of health.d are not
// involved: the two kinds only MUST NOT share a name.

#ifdef ENABLE_HEALTH_RUST

void alert_rules_main(void *ptr);

// Reads the files again; the alerts go on.
void alert_rules_load(void);

// Evaluates the rules that are due now.
void alert_rules_tick(void);

void alert_rules_forget(void);

#else

static inline void alert_rules_load(void) { }
static inline void alert_rules_forget(void) { }

#endif

#endif // NETDATA_ALERT_RULES_H
