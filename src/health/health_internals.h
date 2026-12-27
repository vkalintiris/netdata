// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_INTERNALS_H
#define NETDATA_HEALTH_INTERNALS_H

#include "health.h"
#include "health-rust.h"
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

#define HEALTH_ALARM_KEY "alarm"
#define HEALTH_TEMPLATE_KEY "template"
#define HEALTH_CHART_KEY "chart"
#define HEALTH_CONTEXT_KEY "context"
#define HEALTH_HOST_KEY "hosts"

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

        STRING *silencers_filename;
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

void unlink_alarm_notify_in_progress(ALARM_ENTRY *ae);
void wait_for_all_notifications_to_finish_before_allowing_health_to_be_cleaned_up(void);

void health_alarm_wait_for_execution(ALARM_ENTRY *ae);

// The query of the lookup of an alert. Writes the value and the times of the result to rc; returns 200 if the
// query worked.
int health_query_alert(RRDCALC *rc, RRDSET *st, ONEWAYALLOC *owa, int *value_is_null);

// Transitions that a pass links into the health log now and saves to SQLite later.
void health_pending_saves_add(RRDHOST *host, ALARM_ENTRY *ae);
void health_pending_saves_drain(RRDHOST *host);

// What a notification says beside its entry of the health log.
struct health_notification {
    const char *expression, *error;     // what raised the alert, and what is wrong with it
    uint32_t raised_for;
    size_t warnings, criticals;         // how many other alerts of the host are raised
    const char *other_warnings, *other_criticals;
};

void health_notification_send(RRDHOST *host, ALARM_ENTRY *ae, const struct health_notification *n);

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
void health_notification_not_sent(RRDHOST *host, ALARM_ENTRY *ae, const char *reason);
int health_notification_last_sent(RRDHOST *host, ALARM_ENTRY *ae, RRDCALC_STATUS *status);
void health_alarm_log_free_finished(RRDHOST *host);

// Links a transition into the health log and pins it, and the earlier entry it marks UPDATED (returned, may be NULL).
// The caller MUST pass both to health_alarm_log_save_linked(), which saves them and drops the pins.
ALARM_ENTRY *health_alarm_log_add_entry_linked(RRDHOST *host, ALARM_ENTRY *ae);
void health_alarm_log_save_linked(RRDHOST *host, ALARM_ENTRY *update_ae, ALARM_ENTRY *ae);

// For a walk over all hosts that changes their alerts: keeps the host from being freed. False if it is gone or has no alerts.
// The caller holds no lock and releases the host with rrdhost_pin_release().
bool health_host_pin(const DICTIONARY_ITEM *item, RRDHOST *host);

// the lookup condition exactly as configured, or NULL when the alert did
// not carry one
static inline const char *rrdcalc_time_group_options(RRDCALC *rc) {
    return rc->config.time_group_options ? string2str(rc->config.time_group_options) : NULL;
}

#endif //NETDATA_HEALTH_INTERNALS_H
