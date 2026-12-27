// SPDX-License-Identifier: GPL-3.0-or-later

#include "health_internals.h"
#include "health-trace.h"

// ----------------------------------------------------------------------------
// the scripts that were started and not waited for yet; only the health thread has any

struct health_script {
    POPEN_INSTANCE *popen;
    STRING *name;           // of the alert
    const void *token;      // what Rust knows the message by
    struct health_script *prev, *next;
};

static struct health_script *scripts_in_progress = NULL;

// how often the notification wait loop wakes up to re-check shutdown and the deadline
#define HEALTH_NOTIFICATION_WAIT_SLICE_MS 1000

void nd_health_wait_for(struct health_script *script) {
    int code = 0;

    // bound the wait so a hung notification process (seen on Windows, where msys children can
    // wedge during startup) cannot block the single health thread - and with it all health
    // evaluation. Each slice is always bounded; the overall wait is bounded only when a non-zero
    // timeout is configured. timeout == 0 means "wait forever" - the loop then breaks only on
    // child exit or shutdown. The deadline is monotonic, so a wall-clock jump cannot extend it.
    int32_t timeout = health_globals.config.notification_execution_timeout_seconds;
    usec_t deadline_ut = now_monotonic_usec() + (usec_t)timeout * USEC_PER_SEC;

    while(true) {
        SPAWN_TIMEDWAIT_RESULT r = spawn_popen_timedwait(script->popen, HEALTH_NOTIFICATION_WAIT_SLICE_MS, &code);
        if(r == SPAWN_TIMEDWAIT_EXITED)
            break;

        // RUNNING: keep waiting unless we should stop. ERROR: the wait broke and must never be
        // looped on (it would spin forever at timeout == 0), so always fall through to the kill.
        // re-check shutdown every slice, so a slow notification cannot block agent exit.
        bool deadline_reached = (timeout > 0 && now_monotonic_usec() >= deadline_ut);
        if(r == SPAWN_TIMEDWAIT_ERROR || unlikely(!service_running(SERVICE_HEALTH)) || deadline_reached) {
            nd_log(NDLS_DAEMON, NDLP_ERR,
                   "HEALTH: alert notification '%s' (pid %d) %s - killing it",
                   string2str(script->name), (int)spawn_popen_pid(script->popen),
                   (r == SPAWN_TIMEDWAIT_ERROR) ? "could not be waited for (status channel error)"
                                                : "is still running past its execution timeout");

            spawn_popen_kill(script->popen, 0);
            code = 128;
            break;
        }
    }

    DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(scripts_in_progress, script, prev, next);
    netdata_health_script_ended(script->token, code);
    string_freez(script->name);
    freez(script);
}

void health_wait_for_all_scripts(void) {
    while(scripts_in_progress && service_running(SERVICE_HEALTH))
        nd_health_wait_for(scripts_in_progress);
}

// ----------------------------------------------------------------------------
// the command

char *health_edit_command_from_source(const char *source)
{
    char buffer[FILENAME_MAX + 1];
    char *temp = strdupz(source);
    char *line_num = strchr(temp, '@');
    char *line_p = temp;
    char *file_no_path = strrchr(temp, '/');

    // Check for the 'line=' format if '@' is not found
    if (!line_num) {
        line_num = strstr(temp, "line=");
        file_no_path = strstr(temp, "file=/");
    }

    if (likely(file_no_path && line_num)) {
        if (line_num == strchr(temp, '@')) {
            *line_num = '\0';  // Handle the old format
        } else {
            line_num += strlen("line=");
            file_no_path = strrchr(file_no_path + strlen("file="), '/');
            char *line_end = strchr(line_num, ',');
            if (line_end) {
                line_p = line_num;
                *line_end = '\0';
            }
        }

        // the files of alerts.d can be in directories below it
        const char *rules = strstr(source, "/alerts.d/");
        char file[FILENAME_MAX + 1];
        snprintfz(file, FILENAME_MAX, "%s%s", rules ? "" : "health.d/", (rules ? rules : file_no_path) + 1);

        snprintfz(
            buffer,
            FILENAME_MAX,
            "sudo %s/edit-config %s=%s=%s",
            netdata_configured_user_config_dir,
            file,
            line_p,
            rrdhost_registry_hostname(localhost));
    } else {
        buffer[0] = '\0';
    }

    freez(temp);
    return strdupz(buffer);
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

// ----------------------------------------------------------------------------
// what the alert engine in Rust decided. The contract is in src/crates/netdata-health/src/interface.rs.

void nd_health_not_sent(RRDHOST *host, const netdata_health_entry_t *entry, const char *reason) {
    CLEAN_STRING *name = health_string_of(entry->name), *chart = health_string_of(entry->chart);
    nd_log(NDLS_DAEMON, NDLP_DEBUG,
           "[%s]: Health not sending notification for alarm '%s.%s' status %s (%s)",
           rrdhost_hostname(host), string2str(chart), string2str(name), rrdcalc_status2string(entry->status), reason);

    HEALTH_TRACE(notification(entry->number, reason));
}

netdata_health_sent_t nd_health_send(
    RRDHOST *host, const netdata_health_entry_t *entry, const netdata_health_message_t *message, const void *token) {
    CLEAN_STRING *name = health_string_of(entry->name);
    CLEAN_STRING *chart = health_string_of(entry->chart);
    CLEAN_STRING *own_exec = health_string_of(entry->exec);
    CLEAN_STRING *own_recipient = health_string_of(entry->recipient);
    CLEAN_STRING *source = health_string_of(entry->source);
    CLEAN_STRING *own_summary = health_string_of(entry->summary);
    CLEAN_STRING *units = health_string_of(entry->units);
    CLEAN_STRING *info = health_string_of(entry->info);
    CLEAN_STRING *class = health_string_of(entry->class_);
    CLEAN_STRING *context = health_string_of(entry->context);
    CLEAN_STRING *component = health_string_of(entry->component);
    CLEAN_STRING *type = health_string_of(entry->type);

    nd_log(NDLS_DAEMON, NDLP_DEBUG,
           "[%s]: Sending notification for alarm '%s.%s' status %s.",
           rrdhost_hostname(host), string2str(chart), string2str(name), rrdcalc_status2string(entry->status));

    const char *exec = string2str(own_exec ? own_exec : host->health.default_exec);
    const char *recipient = string2str(own_recipient ? own_recipient : host->health.default_recipient);
    const char *summary = string2str(host->health.use_summary_for_notifications && own_summary ? own_summary : name);
    CLEAN_CHAR_P *edit_command = source ? health_edit_command_from_source(string2str(source)) : strdupz("UNKNOWN=0=UNKNOWN");

    char new_value[HEALTH_VALUE_SIZE], old_value[HEALTH_VALUE_SIZE];
    format_value_and_unit(new_value, sizeof(new_value) - 1, entry->value, string2str(units), -1);
    format_value_and_unit(old_value, sizeof(old_value) - 1, entry->old_value, string2str(units), -1);

    nd_uuid_t transition;
    memcpy(transition, entry->transition, sizeof(transition));

    BUFFER *wb = buffer_create(8192, &netdata_buffers_statistics.buffers_health);
    bool ok = health_notification_command(wb,
                                          exec,
                                          recipient,
                                          rrdhost_registry_hostname(host),
                                          entry->number,
                                          entry->alert,
                                          entry->event,
                                          (uint32_t)entry->when,
                                          string2str(name),
                                          chart ? string2str(chart) : "NOCHART",
                                          rrdcalc_status2string(entry->status),
                                          rrdcalc_status2string(entry->old_status),
                                          entry->value,
                                          entry->old_value,
                                          source ? string2str(source) : "UNKNOWN",
                                          nd_duration_to_uint32_saturating(entry->duration),
                                          message->raised_for,
                                          string2str(units),
                                          string2str(info),
                                          new_value,
                                          old_value,
                                          message->expression,
                                          message->log,
                                          (int)message->warning_count,
                                          (int)message->critical_count,
                                          message->warnings,
                                          message->criticals,
                                          class ? string2str(class) : "Unknown",
                                          edit_command,
                                          host->machine_guid,
                                          &transition,
                                          summary,
                                          string2str(context),
                                          string2str(component),
                                          string2str(type)
    );

    HEALTH_TRACE(notification(entry->number, ok ? "sent" : "an argument of the command is too long"));
    HEALTH_TRACE(message(entry, exec, recipient, summary, message));

    netdata_health_sent_t sent = { .is_too_long = !ok };
    if(ok) {
        sent.at = now_realtime_sec();
        POPEN_INSTANCE *popen = spawn_popen_run(buffer_tostring(wb));
        if(popen) {
            sent.script = callocz(1, sizeof(*sent.script));
            sent.script->popen = popen;
            sent.script->name = string_dup(name);
            sent.script->token = token;
            DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(scripts_in_progress, sent.script, prev, next);
        }
        else
            netdata_log_error("Failed to execute alarm notification");
    }
    else
        netdata_log_error("Failed to format command arguments");

    buffer_free(wb);
    return sent;
}
