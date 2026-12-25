// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_TRACE_H
#define NETDATA_HEALTH_TRACE_H

#include "health_internals.h"

// Plays a scenario against the health engine and writes down everything the engine reads and decides:
//   netdata -c <netdata.conf> -W health-trace=DIR
// reads DIR/scenario.jsonl and DIR/health.d, and writes DIR/trace.jsonl. See tests/health-engine/README.md.

#ifdef NETDATA_TEST_CLOCK
#define NETDATA_HEALTH_TRACE 1

extern bool health_trace_enabled;

// what the engine adds to the texts of the alert when it sends a notification
struct health_trace_message {
    const char *exec, *recipient;
    const char *summary;
    const char *expression, *error;
    uint32_t raised_for;
    size_t warnings, criticals;
    const char *other_warnings, *other_criticals;
};

#define HEALTH_TRACE(call) do { if(unlikely(health_trace_enabled)) health_trace_##call; } while(0)

bool health_trace_open(const char *directory);
int health_trace_run(void);

// Called where the event loop would sleep. Plays the scenario until next_run; false when the scenario is over.
bool health_trace_wait(time_t next_run);

void health_trace_file(const char *filename);
void health_trace_problem(const char *format, ...) PRINTFLIKE(1, 2);
void health_trace_config(RRD_ALERT_PROTOTYPE *ap, const char *hashed_text);
void health_trace_rejected(RRD_ALERT_PROTOTYPE *ap, const char *reason);
void health_trace_pass(time_t now, bool resumed);
void health_trace_changed(RRDSET *st, bool labels);
void health_trace_lookup(RRDCALC *rc, int code, bool is_null);
void health_trace_variable(RRDCALC *rc, STRING *name, bool found, NETDATA_DOUBLE value, const char *source, RRDSET *st);
void health_trace_expression(RRDCALC *rc, EVAL_EXPRESSION *expression, bool evaluated);
void health_trace_entry(ALARM_ENTRY *ae);
void health_trace_loaded(RRDHOST *host);
void health_trace_last_notified(ALARM_ENTRY *ae, int found, RRDCALC_STATUS status);
void health_trace_notification(ALARM_ENTRY *ae, const char *outcome);
void health_trace_message(ALARM_ENTRY *ae, const struct health_trace_message *message);
#else
#define HEALTH_TRACE(call) do { } while(0)
#endif

#endif // NETDATA_HEALTH_TRACE_H
