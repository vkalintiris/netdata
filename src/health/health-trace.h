// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_TRACE_H
#define NETDATA_HEALTH_TRACE_H

#include "health_internals.h"
#include "netdata-health-engine.h"

// Plays a scenario against the health engine, while Rust writes down everything the engine reads and decides:
//   netdata -c <netdata.conf> -W health-trace=DIR
// reads DIR/scenario.jsonl and DIR/health.d, and writes DIR/trace.jsonl. See tests/health-engine/README.md.

// It looks into the engine with test functions of Rust, which only some of the builds with a test clock have.
#if defined(NETDATA_TEST_CLOCK) && defined(NETDATA_RUST_AGENT_TESTS)
#define NETDATA_HEALTH_TRACE 1

extern bool health_trace_enabled;

bool health_trace_open(const char *directory);
int health_trace_run(void);

// Called where the event loop would sleep. Plays the scenario until next_run; false when the scenario is over.
bool health_trace_wait(time_t next_run);

// Does each second of the scenario take a second now? Else nothing waits for the time, and scripts end before the next second.
bool health_trace_is_real(void);

// Does the metadata thread save only when the scenario says so?
bool health_trace_decides_scans(void);
// in sqlite_metadata.c
void metadata_scan_for_scenario(void);

// Takes the place of the connection to Cloud. Frees the message, and says as the connection whether it was taken.
int health_trace_to_cloud(const char *name, char *message, size_t size);
bool health_trace_is_cloud_online(void);
// Keeps a message that the engine wants to get again. False if it can have it at once.
bool health_trace_ask_later(const char *name, netdata_health_bytes_t message);

#endif

#endif // NETDATA_HEALTH_TRACE_H
