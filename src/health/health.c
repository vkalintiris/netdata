// SPDX-License-Identifier: GPL-3.0-or-later

#include "health.h"
#include "health_internals.h"
#include "health-configuration.h"
#include "health-trace.h"

#define HEALTH_LOG_ENTRIES_MAX 100000U
#define HEALTH_LOG_ENTRIES_MIN 10U

static struct {
    SPINLOCK spinlock;
    bool done;
} initialization = {
    .spinlock = SPINLOCK_INITIALIZER,
};

void health_load_config_defaults(void) {
    static bool done = false;
    if(done) return;
    done = true;

    char filename[FILENAME_MAX + 1];
    netdata_health_settings_t settings = *netdata_health_settings();

    netdata_health_switch(
        inicfg_get_boolean(&netdata_config, CONFIG_SECTION_HEALTH, "enabled", netdata_health_is_on()));

    settings.is_stock_used = inicfg_get_boolean(
        &netdata_config, CONFIG_SECTION_HEALTH, "enable stock health configuration", settings.is_stock_used);

    settings.is_summary_used = inicfg_get_boolean(
        &netdata_config, CONFIG_SECTION_HEALTH, "use summary for notifications", settings.is_summary_used);

    settings.repeat_warning = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "default repeat warning", settings.repeat_warning);

    settings.repeat_critical = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "default repeat critical", settings.repeat_critical);

    settings.log_entries = inicfg_get_number(
        &netdata_config, CONFIG_SECTION_HEALTH, "in memory max health log entries", settings.log_entries);

    settings.log_retention = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "health log retention", settings.log_retention);

    snprintfz(filename, FILENAME_MAX, "%s/alarm-notify.sh", netdata_configured_primary_plugins_dir);
    settings.script = nd_bytes_of_text(
        inicfg_get_filename(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm", filename));

    settings.enabled_alerts = nd_bytes_of_text(inicfg_get(&netdata_config, CONFIG_SECTION_HEALTH, "enabled alarms", "*"));

    settings.round_every = (int)inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "run at least every", settings.round_every);

    settings.pause_after_sleep = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "postpone alarms during hibernation for", settings.pause_after_sleep);

    // before it is narrowed: a huge value would become negative
    time_t script_time_limit = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "notification execution timeout", settings.script_time_limit);
    settings.script_time_limit = (int32_t)MIN(MAX(script_time_limit, 0), INT32_MAX);

    settings.recipient = nd_bytes_of_text("root");
    settings.user_directory = nd_bytes_of_text(netdata_configured_user_config_dir);

    // ------------------------------------------------------------------------
    // verify after loading

    if(settings.round_every < 1)
        settings.round_every = 1;

    if(settings.log_entries < HEALTH_LOG_ENTRIES_MIN || settings.log_entries > HEALTH_LOG_ENTRIES_MAX) {
        bool is_small = settings.log_entries < HEALTH_LOG_ENTRIES_MIN;
        uint32_t limit = is_small ? HEALTH_LOG_ENTRIES_MIN : HEALTH_LOG_ENTRIES_MAX;
        nd_log(NDLS_DAEMON, NDLP_WARNING,
               "Health configuration has invalid max log entries %u, using %s of %u",
               settings.log_entries, is_small ? "minimum" : "maximum", limit);

        settings.log_entries = limit;
        inicfg_set_number(&netdata_config, CONFIG_SECTION_HEALTH, "in memory max health log entries", limit);
    }

    if(settings.log_retention < HEALTH_LOG_MINIMUM_HISTORY) {
        nd_log(NDLS_DAEMON, NDLP_WARNING,
               "Health configuration has invalid health log retention %u. Using minimum %d",
               settings.log_retention, HEALTH_LOG_MINIMUM_HISTORY);

        settings.log_retention = HEALTH_LOG_MINIMUM_HISTORY;
        inicfg_set_duration_seconds(&netdata_config, CONFIG_SECTION_HEALTH, "health log retention", settings.log_retention);
    }

    nd_log(NDLS_DAEMON, NDLP_DEBUG,
           "Health log history is set to %u seconds (%u days)",
           settings.log_retention, settings.log_retention / 86400);

    netdata_health_set_settings(&settings);
}

inline const char *health_user_config_dir(void) {
    char buffer[FILENAME_MAX + 1];
    snprintfz(buffer, FILENAME_MAX, "%s/health.d", netdata_configured_user_config_dir);
    return inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "health config", buffer);
}

inline const char *health_stock_config_dir(void) {
    char buffer[FILENAME_MAX + 1];
    snprintfz(buffer, FILENAME_MAX, "%s/health.d", netdata_configured_stock_config_dir);
    return inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock health config", buffer);
}

void health_set_silencers_file(void) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/health.silencers.json", netdata_configured_varlib_dir);

    const char *file = inicfg_get_filename(&netdata_config, CONFIG_SECTION_HEALTH, "silencers file", filename);
    netdata_health_set_silencers_file(nd_bytes_of_text(file));
}

void health_plugin_init(void) {
    spinlock_lock(&initialization.spinlock);

    if(initialization.done)
        goto cleanup;

    initialization.done = true;

    health_load_config_defaults();

    if(!netdata_health_is_on())
        goto cleanup;

    health_configuration_load();
    netdata_health_load_silencers();

cleanup:
    spinlock_unlock(&initialization.spinlock);
}

void health_plugin_destroy(void) {
    if(!initialization.done)
        return;

    spinlock_lock(&initialization.spinlock);

    netdata_health_unload();
    initialization.done = false;

    spinlock_unlock(&initialization.spinlock);
}

void health_plugin_reload(void) {
    health_configuration_load();
    netdata_health_make_anew();
    alert_rules_load(NULL);
}

// ----------------------------------------------------------------------------
// The health thread. What it does is in Rust, see src/crates/netdata-health/src/round.rs. This is what that asks of the Agent; the
// contracts are in interface.rs, beside it.

__thread bool is_health_thread = false;

bool nd_health_may_run(void) {
    return service_running(SERVICE_HEALTH);
}

bool nd_health_must_wait(void) {
    return !stream_control_health_should_be_running();
}

void nd_health_wait(void) {
    stream_control_throttle();
}

void nd_health_after_sleep(void) {
    nd_log(NDLS_DAEMON, NDLP_NOTICE,
           "Postponing alarm checks for %"PRId32" seconds, "
           "because it seems that the system was just resumed from suspension.",
           netdata_health_settings()->pause_after_sleep);
    schedule_node_state_update(localhost, 10);
}

void nd_health_busy(netdata_health_job_t job) {
    worker_is_busy(job);
}

void nd_health_idle(void) {
    worker_is_idle();
}

void nd_health_save_soon(void) {
    commit_alert_transitions();
}

static void health_main_cleanup(void *pptr) {
    struct netdata_static_thread *static_thread = CLEANUP_FUNCTION_GET_PTR(pptr);
    if(!static_thread) return;

    worker_unregister();
    static_thread->enabled = NETDATA_MAIN_THREAD_EXITING;
    finalize_self_prepared_sql_statements();
    static_thread->enabled = NETDATA_MAIN_THREAD_EXITED;
    nd_log(NDLS_DAEMON, NDLP_DEBUG, "Health thread ended.");
}

void health_main(void *ptr) {
    worker_register("HEALTH");
    worker_register_job_name(NETDATA_HEALTH_JOB_HOSTS, "rrd lock");
    worker_register_job_name(NETDATA_HEALTH_JOB_HOST, "host lock");
    worker_register_job_name(NETDATA_HEALTH_JOB_QUERY, "db lookup");
    worker_register_job_name(NETDATA_HEALTH_JOB_EVALUATION, "calc eval");
    worker_register_job_name(NETDATA_HEALTH_JOB_ENTRY, "alert log entry");
    worker_register_job_name(NETDATA_HEALTH_JOB_LOG, "alert log process");
    worker_register_job_name(NETDATA_HEALTH_JOB_QUEUE, "alert log queue");
    worker_register_job_name(NETDATA_HEALTH_JOB_NEW_CHARTS, "rrdset init");

    CLEANUP_FUNCTION_REGISTER(health_main_cleanup) cleanup_ptr = ptr;
    is_health_thread = true;
    netdata_health_run();
}
