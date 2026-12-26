// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_RUST_H
#define NETDATA_HEALTH_RUST_H

#include "database/rrd.h"

// The alert engine in Rust (src/crates/netdata-health). Every build with Rust uses it instead of the C one; test builds can
// still choose the C one with `engine = c` in the section [health] of netdata.conf. The engine decides which alerts exist, their
// values and statuses, and what is sent. The RRDCALC of an alert is what everybody else reads. The rules for the locks are in
// src/crates/netdata-health/src/interface.rs.

struct silencers;
struct health_alert_status_counts;

#ifdef ENABLE_HEALTH_RUST

// It cannot change once there are alerts.
bool health_rust_is_used(void);

// Gives the engine the prototypes as they are now, all or those of a name. Call it after each change, before any alert is
// deleted or made for it.
void health_rust_rules_changed(void);
void health_rust_rules_of_changed(STRING *name);
void health_rust_forget_rules(void);

// silencers may not change during the call.
void health_rust_set_silencers(const struct silencers *silencers);

// The engine of a host exists from the first open to the free, whatever engine is used. Between a close and the next open the
// host gets no alerts.
void health_rust_open(RRDHOST *host);
void health_rust_close(RRDHOST *host);
void health_rust_free(RRDHOST *host);

// Tells the engine which entries of the health log, just loaded, wait for their notification.
void health_rust_restore(RRDHOST *host);

// Makes the alerts that fit a chart and that it does not have; without a name, of all prototypes.
void health_rust_attach(RRDSET *st, STRING *name);
void health_rust_detach_chart(RRDSET *st);
void health_rust_detach_name(RRDHOST *host, STRING *name);
void health_rust_detach_all(RRDHOST *host);

// Evaluates the alerts of a host and sends the notifications that are due. Returns false if it did not look at all alerts; then
// counts is not written.
bool health_rust_pass(RRDHOST *host, time_t now, time_t *next_run, ONEWAYALLOC *owa, struct health_alert_status_counts *counts);

#else

static inline bool health_rust_is_used(void) { return false; }
static inline void health_rust_rules_changed(void) { }
static inline void health_rust_rules_of_changed(STRING *name __maybe_unused) { }
static inline void health_rust_forget_rules(void) { }
static inline void health_rust_set_silencers(const struct silencers *silencers __maybe_unused) { }
static inline void health_rust_open(RRDHOST *host __maybe_unused) { }
static inline void health_rust_close(RRDHOST *host __maybe_unused) { }
static inline void health_rust_free(RRDHOST *host __maybe_unused) { }
static inline void health_rust_restore(RRDHOST *host __maybe_unused) { }
static inline void health_rust_attach(RRDSET *st __maybe_unused, STRING *name __maybe_unused) { }
static inline void health_rust_detach_chart(RRDSET *st __maybe_unused) { }
static inline void health_rust_detach_name(RRDHOST *host __maybe_unused, STRING *name __maybe_unused) { }
static inline void health_rust_detach_all(RRDHOST *host __maybe_unused) { }

#endif

#endif // NETDATA_HEALTH_RUST_H
