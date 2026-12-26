// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ALERT_RULES_H
#define NETDATA_ALERT_RULES_H

#include "database/rrd.h"

struct sql_alert_instance_v2_entry;
struct sql_alert_transition_data;
struct sql_alert_config_data;
struct web_client;

// Gets an alert, and its summary before the labels were put into it. The strings of the entry are the receiver's to free.
typedef void (*alert_rules_show_t)(struct sql_alert_instance_v2_entry *entry, STRING *summary, void *data);

// The alert rules of alerts.d, which src/crates/netdata-alerts runs on their own thread. The alerts of health.d are not
// involved: the two kinds only MUST NOT share a name.

// Their numbers begin here, and those of the alerts of health.d stay below. Both are in the tables for Netdata Cloud.
#define ALERT_RULES_FIRST_NUMBER (1U << 31)

#ifdef ENABLE_HEALTH_RUST

void alert_rules_main(void *ptr);

// Reads the files again; the alerts go on.
void alert_rules_load(void);

// The same, and returns what is wrong in the files, a line for each problem, or NULL. Free it with freez().
char *alert_rules_load_and_tell(void);

// Evaluates the rules that are due now.
void alert_rules_tick(void);

// As after a sleep of the computer: for some time there is no run, and it does not count.
void alert_rules_pause(void);

// Stores the state. No run comes after it.
void alert_rules_stop(void);

// The alerts of a node as the last run left them. These never wait for a run.
void alert_rules_foreach(RRDHOST *host, alert_rules_show_t show, void *data);
struct health_alert_status_counts alert_rules_counts(RRDHOST *host);

// Adds numbers that change with the alerts of the node and with their transitions.
void alert_rules_add_versions(RRDHOST *host, uint64_t *alerts, uint64_t *transitions);

// The log and what the rules said, for those that also ask sql_alert_transitions(), sql_find_alert_transition() and
// sql_get_alert_configuration(), with the same meaning. The last one returns how many it found.
void alert_rules_transitions(DICTIONARY *nodes, time_t after, time_t before, const char *context, const char *name,
                             const char *transition, void (*show)(struct sql_alert_transition_data *, void *), void *data);
bool alert_rules_find_transition(const char *transition,
                                 void (*found)(const char *machine_guid, const char *context, time_t alert_id, void *data),
                                 void *data);
int alert_rules_configs(DICTIONARY *ids, void (*show)(struct sql_alert_config_data *, void *), void *data);

// /api/v1/rules and /api/v1/alerts of Prometheus. They have no alerts of health.d.
int api_v1_rules(RRDHOST *host, struct web_client *w, char *url);
int api_v1_alerts(RRDHOST *host, struct web_client *w, char *url);

#else

static inline void alert_rules_load(void) { }
static inline void alert_rules_pause(void) { }
static inline void alert_rules_stop(void) { }
static inline void alert_rules_foreach(RRDHOST *host __maybe_unused, alert_rules_show_t show __maybe_unused,
                                       void *data __maybe_unused) { }
static inline struct health_alert_status_counts alert_rules_counts(RRDHOST *host __maybe_unused) {
    return (struct health_alert_status_counts){ 0 };
}
static inline void alert_rules_add_versions(RRDHOST *host __maybe_unused, uint64_t *alerts __maybe_unused,
                                            uint64_t *transitions __maybe_unused) { }
static inline void alert_rules_transitions(
    DICTIONARY *nodes __maybe_unused, time_t after __maybe_unused, time_t before __maybe_unused,
    const char *context __maybe_unused, const char *name __maybe_unused, const char *transition __maybe_unused,
    void (*show)(struct sql_alert_transition_data *, void *) __maybe_unused, void *data __maybe_unused) { }
static inline bool alert_rules_find_transition(
    const char *transition __maybe_unused,
    void (*found)(const char *machine_guid, const char *context, time_t alert_id, void *data) __maybe_unused,
    void *data __maybe_unused) { return false; }
static inline int alert_rules_configs(
    DICTIONARY *ids __maybe_unused, void (*show)(struct sql_alert_config_data *, void *) __maybe_unused,
    void *data __maybe_unused) { return 0; }

#endif

#endif // NETDATA_ALERT_RULES_H
