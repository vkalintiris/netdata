// SPDX-License-Identifier: GPL-3.0-or-later

#include "health_internals.h"
#include "health-alert-entry.h"
#include "health-trace.h"

// the queue of executed alarm notifications that haven't been waited for yet
static ALARM_ENTRY *alarm_notifications_in_progress = NULL;

// how often the notification wait loop wakes up to re-check shutdown and the deadline
#define HEALTH_NOTIFICATION_WAIT_SLICE_MS 1000

void health_alarm_wait_for_execution(ALARM_ENTRY *ae) {
    // this has to ALWAYS remove the given alarm entry from the queue

    int code = 0;

    bool in_process = atomic_flags_check(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS);
    if (!in_process) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "attempted to wait for the execution of alert that has not an execution in progress");
        code = 128;
        goto cleanup;
    }

    if(!ae->popen_instance) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "attempted to wait for the execution of alert that has not spawn a notification");
        code = 128;
        goto cleanup;
    }

    // bound the wait so a hung notification process (seen on Windows, where msys children can
    // wedge during startup) cannot block the single health thread - and with it all health
    // evaluation. Each slice is always bounded; the overall wait is bounded only when a non-zero
    // timeout is configured. timeout == 0 means "wait forever" - the loop then breaks only on
    // child exit or shutdown. The deadline is monotonic, so a wall-clock jump cannot extend it.
    int32_t timeout = health_globals.config.notification_execution_timeout_seconds;
    usec_t deadline_ut = now_monotonic_usec() + (usec_t)timeout * USEC_PER_SEC;

    while(true) {
        SPAWN_TIMEDWAIT_RESULT r = spawn_popen_timedwait(ae->popen_instance, HEALTH_NOTIFICATION_WAIT_SLICE_MS, &code);
        if(r == SPAWN_TIMEDWAIT_EXITED)
            break;

        // RUNNING: keep waiting unless we should stop. ERROR: the wait broke and must never be
        // looped on (it would spin forever at timeout == 0), so always fall through to the kill.
        // re-check shutdown every slice, so a slow notification cannot block agent exit.
        bool deadline_reached = (timeout > 0 && now_monotonic_usec() >= deadline_ut);
        if(r == SPAWN_TIMEDWAIT_ERROR || unlikely(!service_running(SERVICE_HEALTH)) || deadline_reached) {
            nd_log(NDLS_DAEMON, NDLP_ERR,
                   "HEALTH: alert notification '%s' (pid %d) %s - killing it",
                   ae_name(ae), (int)spawn_popen_pid(ae->popen_instance),
                   (r == SPAWN_TIMEDWAIT_ERROR) ? "could not be waited for (status channel error)"
                                                : "is still running past its execution timeout");

            spawn_popen_kill(ae->popen_instance, 0);
            code = 128;
            break;
        }
    }
    ae->popen_instance = NULL;

cleanup:
    if (in_process)
        unlink_alarm_notify_in_progress(ae);

    // Clearing EXEC_IN_PROGRESS is this function's last access to the entry: retention cleanup, on another thread,
    // may free it as soon as it sees the flag cleared. exec_code is stored before it (release), so a concurrent save
    // sees both or neither.
    __atomic_store_n(&ae->exec_code, code, __ATOMIC_RELAXED);
    if(code != 0)
        atomic_flags_set_and_clear(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_FAILED, HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS);
    else
        atomic_flags_clear(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS);
}

void wait_for_all_notifications_to_finish_before_allowing_health_to_be_cleaned_up(void) {
    ALARM_ENTRY *ae;
    while (NULL != (ae = alarm_notifications_in_progress)) {
        if(unlikely(!service_running(SERVICE_HEALTH)))
            break;

        health_alarm_wait_for_execution(ae);
    }
}

void unlink_alarm_notify_in_progress(ALARM_ENTRY *ae)
{
    fatal_assert(ae->prev_in_progress || ae->next_in_progress);
    DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(alarm_notifications_in_progress, ae, prev_in_progress, next_in_progress);
}

static inline void enqueue_alarm_notify_in_progress(ALARM_ENTRY *ae)
{
    fatal_assert(!ae->prev_in_progress && !ae->next_in_progress);
    DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(alarm_notifications_in_progress, ae, prev_in_progress, next_in_progress);
}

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
) {
    char buf[NOTIFICATION_ARGUMENT_SIZE];
    size_t n = sizeof(buf);

    buffer_strcat(wb, "exec");

    if (!sanitize_command_argument_string(buf, exec, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, recipient, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, registry_hostname, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    buffer_sprintf(wb, " '%u'", unique_id);

    buffer_sprintf(wb, " '%u'", alarm_id);

    buffer_sprintf(wb, " '%u'", alarm_event_id);

    buffer_sprintf(wb, " '%u'", when);

    if (!sanitize_command_argument_string(buf, alert_name, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, alert_chart_name, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, new_status, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, old_status, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    buffer_sprintf(wb, " '" NETDATA_DOUBLE_FORMAT_ZERO "'", new_value);

    buffer_sprintf(wb, " '" NETDATA_DOUBLE_FORMAT_ZERO "'", old_value);

    if (!sanitize_command_argument_string(buf, alert_source, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    buffer_sprintf(wb, " '%u'", duration);

    buffer_sprintf(wb, " '%u'", non_clear_duration);

    if (!sanitize_command_argument_string(buf, alert_units, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, alert_info, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, new_value_string, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, old_value_string, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, source, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, error_msg, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    buffer_sprintf(wb, " '%d'", n_warn);

    buffer_sprintf(wb, " '%d'", n_crit);

    if (!sanitize_command_argument_string(buf, warn_alarms, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, crit_alarms, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, classification, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, edit_command, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, machine_guid, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    char tr_id[UUID_STR_LEN];
    uuid_unparse_lower(*transition_id, tr_id);
    if (!sanitize_command_argument_string(buf, tr_id, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, summary, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, context, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, component, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    if (!sanitize_command_argument_string(buf, type, n))
        return false;
    buffer_sprintf(wb, " '%s'", buf);

    return true;
}

// Only the health thread decides notifications. The entry is published in the health log and no health-log lock is held
// here: other threads set UPDATED (a newer transition) and SAVED (the metadata worker) on it concurrently, so every flag
// change is atomic.

void health_notification_not_sent(RRDHOST *host, ALARM_ENTRY *ae, const char *reason) {
    atomic_flags_set(&ae->flags, HEALTH_ENTRY_FLAG_PROCESSED);

    nd_log(NDLS_DAEMON, NDLP_DEBUG,
           "[%s]: Health not sending notification for alarm '%s.%s' status %s (%s)",
           rrdhost_hostname(host), ae_chart_id(ae), ae_name(ae), rrdcalc_status2string(ae->new_status), reason);

    HEALTH_TRACE(notification(ae, reason));
    health_alarm_log_save(host, ae, false);
}

// Finds the previous notification of the same alert that ran the script. Returns 1 if there is one.
int health_notification_last_sent(RRDHOST *host, ALARM_ENTRY *ae, RRDCALC_STATUS *status) {
    int ret = sql_health_get_last_executed_event(host, ae, status);
    HEALTH_TRACE(last_notified(ae, ret, *status));
    return ret;
}

void health_notification_send(RRDHOST *host, ALARM_ENTRY *ae, const struct health_notification *n) {
    atomic_flags_set(&ae->flags, HEALTH_ENTRY_FLAG_PROCESSED);

    nd_log(NDLS_DAEMON, NDLP_DEBUG,
           "[%s]: Sending notification for alarm '%s.%s' status %s.",
           rrdhost_hostname(host), ae_chart_id(ae), ae_name(ae), rrdcalc_status2string(ae->new_status));

    const char *exec      = (ae->exec)      ? ae_exec(ae)      : string2str(host->health.default_exec);
    const char *recipient = (ae->recipient) ? ae_recipient(ae) : string2str(host->health.default_recipient);

    char *edit_command = ae->source ? health_edit_command_from_source(ae_source(ae)) : strdupz("UNKNOWN=0=UNKNOWN");

    const char *summary = host->health.use_summary_for_notifications && ae->summary ? ae_summary(ae) : ae_name(ae);

    BUFFER *wb = buffer_create(8192, &netdata_buffers_statistics.buffers_health);
    bool ok = health_notification_command(wb,
                                          exec,
                                          recipient,
                                          rrdhost_registry_hostname(host),
                                          ae->unique_id,
                                          ae->alarm_id,
                                          ae->alarm_event_id,
                                          (unsigned long)ae->when,
                                          ae_name(ae),
                                          ae->chart?ae_chart_id(ae):"NOCHART",
                                          rrdcalc_status2string(ae->new_status),
                                          rrdcalc_status2string(ae->old_status),
                                          ae->new_value,
                                          ae->old_value,
                                          ae->source?ae_source(ae):"UNKNOWN",
                                          nd_duration_to_uint32_saturating(ae->duration),
                                          n->raised_for,
                                          ae_units(ae),
                                          ae_info(ae),
                                          ae_new_value_string(ae),
                                          ae_old_value_string(ae),
                                          n->expression,
                                          n->error,
                                          n->warnings,
                                          n->criticals,
                                          n->other_warnings,
                                          n->other_criticals,
                                          ae->classification?ae_classification(ae):"Unknown",
                                          edit_command,
                                          host->machine_guid,
                                          &ae->transition_id,
                                          summary,
                                          string2str(ae->chart_context),
                                          string2str(ae->component),
                                          string2str(ae->type)
    );

    HEALTH_TRACE(notification(ae, ok ? "sent" : "an argument of the command is too long"));
    HEALTH_TRACE(message(ae, exec, recipient, summary, n));

    const char *command_to_run = buffer_tostring(wb);
    if (ok) {
        __atomic_store_n(&ae->exec_run_timestamp, now_realtime_sec(), __ATOMIC_RELAXED);
        atomic_flags_set(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_RUN);

        ae->popen_instance = spawn_popen_run(command_to_run);
        if(ae->popen_instance) {
            atomic_flags_set(&ae->flags, HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS);
            enqueue_alarm_notify_in_progress(ae);
        }
        else
            netdata_log_error("Failed to execute alarm notification");

        health_alarm_log_save(host, ae, false);
    }
    else
        netdata_log_error("Failed to format command arguments");

    buffer_free(wb);
    freez(edit_command);
}

// Free the log entries that are updated, have no execution in progress, and are not repeating.
void health_alarm_log_free_finished(RRDHOST *host) {
    rw_spinlock_write_lock(&host->health_log.spinlock);

    ALARM_ENTRY *ae = host->health_log.alarms;
    while(ae) {
        ALARM_ENTRY *next = ae->next; // set it here, for the next iteration

        uint32_t flags = atomic_flags_get(&ae->flags);
        if((likely(!(flags & HEALTH_ENTRY_FLAG_IS_REPEATING)) &&
             (flags & HEALTH_ENTRY_FLAG_UPDATED) &&
             (flags & HEALTH_ENTRY_FLAG_SAVED) &&
             !(flags & HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS))
            ||
            ((ae->new_status == RRDCALC_STATUS_REMOVED) &&
             (flags & HEALTH_ENTRY_FLAG_SAVED) &&
             (nd_time_t_add_compare(ae->when, 86400, now_realtime_sec()) < 0)))
        {
            DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(host->health_log.alarms, ae, prev, next);
            health_alarm_log_free_one_nochecks_nounlink(ae);
        }

        ae = next;
    }

    rw_spinlock_write_unlock(&host->health_log.spinlock);
}
