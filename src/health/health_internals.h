// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_INTERNALS_H
#define NETDATA_HEALTH_INTERNALS_H

#include "health.h"
#include "health-rust.h"
#include "alert-rules.h"
#include "../web/api/queries/tg-expression.h"

// The legacy condition/value pair is DERIVED from the written expression,
// so every parser that accepts one - the .conf reader and DYNCFG - maps it
// the same way and the two can never disagree about what an alert does.
static inline ALERT_LOOKUP_TIME_GROUP_CONDITION alert_lookup_condition_from_expression(TG_EXPRESSION_CMP cmp) {
    switch(cmp) {
        case TG_EXPRESSION_NOTEQUAL:     return ALERT_LOOKUP_TIME_GROUP_CONDITION_NOT_EQUAL;
        case TG_EXPRESSION_LESS:         return ALERT_LOOKUP_TIME_GROUP_CONDITION_LESS;
        case TG_EXPRESSION_LESSEQUAL:    return ALERT_LOOKUP_TIME_GROUP_CONDITION_LESS_EQUAL;
        case TG_EXPRESSION_GREATER:      return ALERT_LOOKUP_TIME_GROUP_CONDITION_GREATER;
        case TG_EXPRESSION_GREATEREQUAL: return ALERT_LOOKUP_TIME_GROUP_CONDITION_GREATER_EQUAL;
        case TG_EXPRESSION_EQUAL:
        default:                         return ALERT_LOOKUP_TIME_GROUP_CONDITION_EQUAL;
    }
}

// what the health thread is busy with
#define WORKER_HEALTH_JOB_RRD_LOCK              0
#define WORKER_HEALTH_JOB_HOST_LOCK             1
#define WORKER_HEALTH_JOB_DB_QUERY              2
#define WORKER_HEALTH_JOB_CALC_EVAL             3
#define WORKER_HEALTH_JOB_WARNING_EVAL          4
#define WORKER_HEALTH_JOB_CRITICAL_EVAL         5
#define WORKER_HEALTH_JOB_ALARM_LOG_ENTRY       6
#define WORKER_HEALTH_JOB_ALARM_LOG_PROCESS     7
#define WORKER_HEALTH_JOB_ALARM_LOG_QUEUE       8
#define WORKER_HEALTH_JOB_WAIT_EXEC             9
#define WORKER_HEALTH_JOB_DELAYED_INIT_RRDSET   10
#define WORKER_HEALTH_JOB_DELAYED_INIT_RRDDIM   11

#if WORKER_UTILIZATION_MAX_JOB_TYPES < 10
#error WORKER_UTILIZATION_MAX_JOB_TYPES has to be at least 10
#endif

#define HEALTH_LOG_ENTRIES_DEFAULT 1000U
#define HEALTH_LOG_ENTRIES_MAX 100000U
#define HEALTH_LOG_ENTRIES_MIN 10U

#define HEALTH_LOG_RETENTION_DEFAULT (5 * 86400)

#define HEALTH_CONF_MAX_LINE 4096

#define HEALTH_ALARM_KEY "alarm"
#define HEALTH_TEMPLATE_KEY "template"
#define HEALTH_CHART_KEY "chart"
#define HEALTH_CONTEXT_KEY "context"
#define HEALTH_ON_KEY "on"
#define HEALTH_HOST_KEY "hosts"
#define HEALTH_OS_KEY "os"
#define HEALTH_PLUGIN_KEY "plugin"
#define HEALTH_MODULE_KEY "module"
#define HEALTH_LOOKUP_KEY "lookup"
#define HEALTH_CALC_KEY "calc"
#define HEALTH_EVERY_KEY "every"
#define HEALTH_GREEN_KEY "green"
#define HEALTH_RED_KEY "red"
#define HEALTH_WARN_KEY "warn"
#define HEALTH_CRIT_KEY "crit"
#define HEALTH_EXEC_KEY "exec"
#define HEALTH_RECIPIENT_KEY "to"
#define HEALTH_UNITS_KEY "units"
#define HEALTH_SUMMARY_KEY "summary"
#define HEALTH_INFO_KEY "info"
#define HEALTH_CLASS_KEY "class"
#define HEALTH_COMPONENT_KEY "component"
#define HEALTH_TYPE_KEY "type"
#define HEALTH_DELAY_KEY "delay"
#define HEALTH_OPTIONS_KEY "options"
#define HEALTH_REPEAT_KEY "repeat"
#define HEALTH_HOST_LABEL_KEY "host labels"
#define HEALTH_CHART_LABEL_KEY "chart labels"

static inline int health_delay_apply_multiplier(int delay, float multiplier, int maximum) {
    const float float_delay = (float)delay;

    // Prove the range widely, then preserve the existing float multiplication and truncation.
    const double wide = (double)float_delay * (double)multiplier;

    if(wide > (double)INT_MAX)
        return maximum;

    if(wide < (double)INT_MIN)
        return INT_MIN;

    const float multiplied = float_delay * multiplier;
    if((double)multiplied > (double)maximum)
        return maximum;

    if((double)multiplied < (double)INT_MIN)
        return INT_MIN;

    return (int)multiplied;
}

static inline bool health_delay_product_exceeds(int delay, float multiplier, int value) {
    const float float_delay = (float)delay;
    const double wide = (double)float_delay * (double)multiplier;

    if(wide > (double)FLT_MAX)
        return true;

    if(wide < -(double)FLT_MAX)
        return false;

    return (float)value < float_delay * multiplier;
}

void alert_action_options_to_buffer_json_array(BUFFER *wb, const char *key, ALERT_ACTION_OPTIONS options);
void alert_action_options_to_buffer(BUFFER *wb, ALERT_ACTION_OPTIONS options);
ALERT_ACTION_OPTIONS alert_action_options_parse(char *o);
ALERT_ACTION_OPTIONS alert_action_options_parse_one(const char *o);

typedef struct rrd_alert_prototype {
    struct rrd_alert_match match;
    struct rrd_alert_config config;

    struct {
        bool enabled;
        bool is_on_disk;
        RW_SPINLOCK rw_spinlock;
        struct rrd_alert_prototype *prev, *next;
    } _internal;
} RRD_ALERT_PROTOTYPE;
bool health_prototype_add(RRD_ALERT_PROTOTYPE *ap, const char **msg);
bool health_prototype_matches_rrdset(RRDSET *st, RRD_ALERT_PROTOTYPE *ap);
RRD_ALERT_PROTOTYPE *health_prototype_payload_parse(
    const char *payload, size_t payload_len, BUFFER *error, const char *name, unsigned flags);
bool health_prototype_exec_is_allowed(RRD_ALERT_PROTOTYPE *base, bool replay, BUFFER *error);
void health_prototype_cleanup(RRD_ALERT_PROTOTYPE *ap);
void health_prototype_free(RRD_ALERT_PROTOTYPE *ap);

struct health_plugin_globals {
    struct {
        SPINLOCK spinlock;
        bool done;
    } initialization;

    struct {
        bool enabled;
        bool stock_enabled;
        bool rust_engine;                       // alerts are evaluated by the Rust engine, not by the C one
        bool use_summary_for_notifications;

        unsigned int health_log_entries_max;
        uint32_t health_log_retention_s;        // the health log retention in seconds to be kept in db

        STRING *silencers_filename;
        STRING *default_exec;
        STRING *default_recipient;

        SIMPLE_PATTERN *enabled_alerts;

        uint32_t default_warn_repeat_every;     // the default value for the interval between repeating warning notifications
        uint32_t default_crit_repeat_every;     // the default value for the interval between repeating critical notifications

        int32_t run_at_least_every_seconds;
        int32_t postpone_alarms_during_hibernation_for_seconds;
        int32_t notification_execution_timeout_seconds; // kill notification commands running longer than this (0 = wait forever)
    } config;

    struct {
        DICTIONARY *dict;
        bool registering;
        uint32_t reloads; // odd while the files are being read again, and names can be missing
    } prototypes;
};

extern struct health_plugin_globals health_globals;

int health_readfile(const char *filename, void *data, bool stock_config);

// for unit testing
int health_parse_db_lookup(size_t line, const char *filename, char *string, struct rrd_alert_config *ac);
int health_parse_delay(size_t line, const char *filename, char *string,
                       int *delay_up_duration, int *delay_down_duration,
                       int *delay_max_duration, float *delay_multiplier);
void unlink_alarm_notify_in_progress(ALARM_ENTRY *ae);
void wait_for_all_notifications_to_finish_before_allowing_health_to_be_cleaned_up(void);

void health_alarm_wait_for_execution(ALARM_ENTRY *ae);

bool rrdcalc_add_from_prototype(RRDHOST *host, RRDSET *st, RRD_ALERT_PROTOTYPE *ap);

int dyncfg_health_cb(const char *transaction, const char *id, DYNCFG_CMDS cmd, const char *add_name,
                     BUFFER *payload, usec_t *stop_monotonic_ut, bool *cancelled,
                     BUFFER *result, HTTP_ACCESS access, const char *source, void *data);

void health_dyncfg_unregister_all_prototypes(void);
void health_dyncfg_register_all_prototypes(void);
void health_prototype_to_json(BUFFER *wb, RRD_ALERT_PROTOTYPE *ap, bool for_hashing);

bool alert_variable_lookup(STRING *variable, void *data, NETDATA_DOUBLE *result);

// The query of the lookup of an alert, for both engines. Writes the value and the times of the result to rc; returns 200 if the
// query worked.
int health_query_alert(RRDCALC *rc, RRDSET *st, ONEWAYALLOC *owa, int *value_is_null);

// Transitions that a pass links into the health log now and saves to SQLite later, for both engines.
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

struct health_raised_summary;
struct health_raised_summary *alerts_raised_summary_create(RRDHOST *host);
void alerts_raised_summary_populate(struct health_raised_summary *hrm);
void alerts_raised_summary_free(struct health_raised_summary *hrm);
void health_send_notification(RRDHOST *host, ALARM_ENTRY *ae, struct health_raised_summary *hrm);
// Collect pins the host's due entries into a per-thread buffer. On the same thread, each collect MUST be followed by
// exactly one send (or discard) for the same host before the next collect: a second collect drops the buffer and leaks
// its pins. Only builds with internal checks catch that.
void health_alarm_log_collect_notifications(RRDHOST *host);
bool health_alarm_log_notifications_collected(void);
void health_alarm_log_send_notifications(RRDHOST *host, struct health_raised_summary *hrm);
void health_alarm_log_discard_notifications(void);

// Links a transition into the health log and pins it, and the earlier entry it marks UPDATED (returned, may be NULL).
// The caller MUST pass both to health_alarm_log_save_linked(), which saves them and drops the pins.
ALARM_ENTRY *health_alarm_log_add_entry_linked(RRDHOST *host, ALARM_ENTRY *ae);
void health_alarm_log_save_linked(RRDHOST *host, ALARM_ENTRY *update_ae, ALARM_ENTRY *ae);

void health_apply_prototype_to_host(RRDHOST *host, RRD_ALERT_PROTOTYPE *ap);
void health_prototype_apply_to_all_hosts(RRD_ALERT_PROTOTYPE *ap);

// For a walk over all hosts that changes their alerts: keeps the host from being freed. False if it is gone or has no alerts.
// The caller holds no lock and releases the host with rrdhost_pin_release().
bool health_host_pin(const DICTIONARY_ITEM *item, RRDHOST *host);

// the lookup condition exactly as configured, or NULL when the alert did
// not carry one
static inline const char *rrdcalc_time_group_options(RRDCALC *rc) {
    return rc->config.time_group_options ? string2str(rc->config.time_group_options) : NULL;
}

#endif //NETDATA_HEALTH_INTERNALS_H
