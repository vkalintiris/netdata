// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_TRACE_H
#define NETDATA_HEALTH_TRACE_H

#include "health_internals.h"
#include "netdata-health-engine.h"
#ifdef ENABLE_PROMQL
#include "netdata-alerts.h"
#endif

// Plays a scenario against the health engine and writes down everything the engine reads and decides:
//   netdata -c <netdata.conf> -W health-trace=DIR
// reads DIR/scenario.jsonl and DIR/health.d, and writes DIR/trace.jsonl. See tests/health-engine/README.md.

// It looks into the engine with test functions of Rust, which only some of the builds with a test clock have.
#if defined(NETDATA_TEST_CLOCK) && defined(NETDATA_RUST_AGENT_TESTS)
#define NETDATA_HEALTH_TRACE 1

extern bool health_trace_enabled;

#define HEALTH_TRACE(call) do { if(unlikely(health_trace_enabled)) health_trace_##call; } while(0)

bool health_trace_open(const char *directory);
int health_trace_run(void);

// Called where the event loop would sleep. Plays the scenario until next_run; false when the scenario is over.
bool health_trace_wait(time_t next_run);

// Does each second of the scenario take a second now? Else nothing waits for the time, and scripts end before the next second.
bool health_trace_is_real(void);

// Does the metadata thread run, and does it save only when the scenario says so?
bool health_trace_has_metasync(void);
bool health_trace_decides_scans(void);
// in sqlite_metadata.c
void metadata_scan_for_scenario(void);

// Takes the place of the connection to Cloud. Frees the message, and says as the connection whether it was taken.
int health_trace_to_cloud(const char *name, char *message, size_t size);
bool health_trace_is_cloud_online(void);
// Keeps a message that the engine wants to get again. False if it can have it at once.
bool health_trace_ask_later(const char *name, netdata_health_bytes_t message);

// where another thread may come between two steps of this one: in a scenario with threads it gets the time to do so
void health_trace_pause(void);

void health_trace_file(const char *filename);
void health_trace_problem(const char *text);
// without `why` the rule is used
void health_trace_definition(const netdata_health_definition_t *d, size_t line, const char *hashed_text, const char *why);
void health_trace_pass(time_t now, bool resumed);
void health_trace_changed(RRDSET *st, bool labels);
void health_trace_lookup(uint32_t alert, int code, const netdata_health_answer_t *answer);
// without a source the name was not found
void health_trace_variable(uint32_t alert, const char *name, NETDATA_DOUBLE value, const char *source, RRDSET *st);
// without an error there is a value
void health_trace_expression(uint32_t alert, const char *part, NETDATA_DOUBLE value, const char *error);
void health_trace_entry(const netdata_health_entry_t *entry);
void health_trace_loaded(RRDHOST *host);
void health_trace_last_sent(uint32_t entry, bool has_failed, bool is_found, RRDCALC_STATUS status);
void health_trace_notification(uint32_t entry, const char *outcome);
void health_trace_message(const netdata_health_message_t *message);
#ifdef ENABLE_PROMQL
void health_trace_rule_problem(const char *text);
void health_trace_rule_message(netdata_alerts_bytes_t command);
void health_trace_rule_transition(const netdata_alerts_transition_t *t, const char *because);
#endif
#else
#define HEALTH_TRACE(call) do { } while(0)
#endif

#endif // NETDATA_HEALTH_TRACE_H
