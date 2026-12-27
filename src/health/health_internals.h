// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_INTERNALS_H
#define NETDATA_HEALTH_INTERNALS_H

#include "health.h"
#include "health-rust.h"
#include "netdata-health-engine.h"
#include "alert-rules.h"

// what the health thread is busy with
#define WORKER_HEALTH_JOB_RRD_LOCK              0
#define WORKER_HEALTH_JOB_HOST_LOCK             1
#define WORKER_HEALTH_JOB_DB_QUERY              2
#define WORKER_HEALTH_JOB_CALC_EVAL             3
#define WORKER_HEALTH_JOB_ALARM_LOG_ENTRY       4
#define WORKER_HEALTH_JOB_ALARM_LOG_PROCESS     5
#define WORKER_HEALTH_JOB_ALARM_LOG_QUEUE       6
#define WORKER_HEALTH_JOB_WAIT_EXEC             7
#define WORKER_HEALTH_JOB_DELAYED_INIT_RRDSET   8

#if WORKER_UTILIZATION_MAX_JOB_TYPES < 10
#error WORKER_UTILIZATION_MAX_JOB_TYPES has to be at least 10
#endif

#define HEALTH_LOG_ENTRIES_DEFAULT 1000U
#define HEALTH_LOG_ENTRIES_MAX 100000U
#define HEALTH_LOG_ENTRIES_MIN 10U

#define HEALTH_LOG_RETENTION_DEFAULT (5 * 86400)

struct health_plugin_globals {
    struct {
        SPINLOCK spinlock;
        bool done;
    } initialization;

    struct {
        bool enabled;
        bool stock_enabled;
        bool use_summary_for_notifications;

        unsigned int health_log_entries_max;
        uint32_t health_log_retention_s;        // the health log retention in seconds to be kept in db

        STRING *default_exec;
        STRING *default_recipient;
        STRING *enabled_alerts;                 // a pattern

        uint32_t default_warn_repeat_every;     // the default value for the interval between repeating warning notifications
        uint32_t default_crit_repeat_every;     // the default value for the interval between repeating critical notifications

        int32_t run_at_least_every_seconds;
        int32_t postpone_alarms_during_hibernation_for_seconds;
        int32_t notification_execution_timeout_seconds; // kill notification commands running longer than this (0 = wait forever)
    } config;
};

extern struct health_plugin_globals health_globals;

// Waits for the scripts that were started, until health stops.
void health_wait_for_all_scripts(void);

// NULL for an empty text
STRING *health_string_of(netdata_health_bytes_t text);

// a value with its unit, as text
#define HEALTH_VALUE_SIZE 101

#ifdef ENABLE_UNITTESTS
extern void (*health_sql_test_hook)(const char *sql);
#endif

// The query of the lookup of an alert. Writes the value and the times of the result to rc; returns 200 if the
// query worked.
int health_query_alert(RRDCALC *rc, RRDSET *st, ONEWAYALLOC *owa, int *value_is_null);

// the size of an argument of the notification command, with its terminating zero
#define NOTIFICATION_ARGUMENT_SIZE 8191

// Writes the command that sends a notification. False when an argument is too long.
bool health_notification_command(BUFFER *wb,
                                 const char *exec,
                                 const char *recipient,
                                 const char *registry_hostname,
                                 uint32_t unique_id,
                                 uint32_t alarm_id,
                                 uint32_t alarm_event_id,
                                 uint32_t when,
                                 const char *alert_name,
                                 const char *alert_chart_name,
                                 const char *new_status,
                                 const char *old_status,
                                 NETDATA_DOUBLE new_value,
                                 NETDATA_DOUBLE old_value,
                                 const char *alert_source,
                                 uint32_t duration,
                                 uint32_t non_clear_duration,
                                 const char *alert_units,
                                 const char *alert_info,
                                 const char *new_value_string,
                                 const char *old_value_string,
                                 const char *source,
                                 const char *error_msg,
                                 int n_warn,
                                 int n_crit,
                                 const char *warn_alarms,
                                 const char *crit_alarms,
                                 const char *classification,
                                 const char *edit_command,
                                 const char *machine_guid,
                                 nd_uuid_t *transition_id,
                                 const char *summary,
                                 const char *context,
                                 const char *component,
                                 const char *type
);

// For a walk over all hosts that changes their alerts: keeps the host from being freed. False if it is gone or has no alerts.
// The caller holds no lock and releases the host with rrdhost_pin_release().
bool health_host_pin(const DICTIONARY_ITEM *item, RRDHOST *host);

// the lookup condition exactly as configured, or NULL when the alert did
// not carry one
static inline const char *rrdcalc_time_group_options(RRDCALC *rc) {
    return rc->config.time_group_options ? string2str(rc->config.time_group_options) : NULL;
}

#endif //NETDATA_HEALTH_INTERNALS_H
