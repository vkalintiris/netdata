// SPDX-License-Identifier: GPL-3.0-or-later

#include "health.h"
#include "health_internals.h"
#include "health-configuration.h"
#include "health-trace.h"
#include "aclk/aclk_alarm_api.h"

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
    settings.script = health_bytes_of(
        inicfg_get_filename(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm", filename));

    settings.enabled_alerts = health_bytes_of(inicfg_get(&netdata_config, CONFIG_SECTION_HEALTH, "enabled alarms", "*"));

    settings.round_every = (int)inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "run at least every", settings.round_every);

    settings.pause_after_sleep = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "postpone alarms during hibernation for", settings.pause_after_sleep);

    // before it is narrowed: a huge value would become negative
    time_t script_time_limit = inicfg_get_duration_seconds(
        &netdata_config, CONFIG_SECTION_HEALTH, "notification execution timeout", settings.script_time_limit);
    settings.script_time_limit = (int32_t)MIN(MAX(script_time_limit, 0), INT32_MAX);

    settings.recipient = health_bytes_of("root");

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
    netdata_health_set_silencers_file(health_bytes_of(file));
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

    alert_rules_stop();
    netdata_health_unload();
    initialization.done = false;

    spinlock_unlock(&initialization.spinlock);
}

void health_plugin_reload(void) {
    health_configuration_load();
    netdata_health_make_anew();
    alert_rules_load();
}

// ----------------------------------------------------------------------------
// The health thread. What it does is in Rust, see src/crates/netdata-health/src/round.rs. This is what that asks of the Agent; the
// contracts are in interface.rs, beside it.

__thread bool is_health_thread = false;

uint64_t nd_health_monotonic_us(void) {
    return now_monotonic_usec();
}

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
    alert_rules_pause();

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

void nd_health_round(netdata_health_host_visitor_t visit, void *context) {
    // Bound retained query scratch to this iteration, across all hosts.
    ONEWAYALLOC *scratch = onewayalloc_create(0);

    RRDHOST *host;
    dfe_start_reentrant(rrdhost_root_index, host) {
        if(unlikely(!service_running(SERVICE_HEALTH)))
            break;

        // Pin the host for the whole pass. The index reference held by this traversal does not
        // keep the RRDHOST allocated, and the pass waits for notifications with no alert
        // dictionary lock held, so a remover (orphan cleanup, remove-stale-node) could otherwise
        // free the host under us. The lookup and the pin happen under the rrd read lock, as
        // rrdhost_pin_try() requires; a host being removed fails the pin and is skipped.
        rrd_rdlock();
        bool pinned = rrdhost_find_by_guid(host_dfe.name) == host && rrdhost_pin_try(host);
        rrd_rdunlock();
        if(unlikely(!pinned))
            continue;

        visit(context, host, host->health_engine, scratch);
        rrdhost_pin_release(host);

#ifdef NETDATA_HEALTH_TRACE
        if(health_trace_enabled && !health_trace_is_real())
            continue;
#endif
        netdata_health_tend_scripts();
    }
    dfe_done(host);

    onewayalloc_destroy(scratch);
}

// Keeps the host from being freed. False if it is gone or has no alerts. The caller holds no lock.
static bool pin_host_in_use(const DICTIONARY_ITEM *item, RRDHOST *host) {
    while(true) {
        // the walk keeps the item, not the host: see query_scope_foreach_host_pinned()
        rrd_rdlock();
        // an archived host has none, and who removes it may wait for Netdata Cloud
        bool has_alerts = !dictionary_acquired_item_is_deleted(item) && netdata_health_is_in_use(host->health_engine) &&
                          !rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED);
        bool pinned = has_alerts && rrdhost_pin_try(host);
        rrd_rdunlock();

        if(pinned || !has_alerts)
            return pinned;

        // somebody tries to remove the host: it either goes or stays, and then it needs the change
        microsleep(1000);
    }
}

void nd_health_hosts_in_use(netdata_health_host_visitor_t visit, void *context) {
    RRDHOST *host;
    dfe_start_reentrant(rrdhost_root_index, host) {
        if(!pin_host_in_use(host_dfe.item, host))
            continue;

        visit(context, host, host->health_engine, NULL);
        rrdhost_pin_release(host);
    }
    dfe_done(host);
}

void nd_health_charts(RRDHOST *host, netdata_health_chart_step_t visit, void *context) {
    RRDSET *st;
    rrdset_foreach_reentrant(st, host) {
        if(!visit(context, st))
            break;
    }
    rrdset_foreach_done(st);
}

bool nd_health_is_online(RRDHOST *host) {
    return rrdhost_should_run_health(host);
}

void nd_health_tell_cloud_of_rules(RRDHOST *host) {
    process_alert_pending_queue_of_alerts_d(host);
}

bool nd_health_waits_for_snapshot(RRDHOST *host) {
    struct aclk_sync_cfg_t *aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
    // the push sends the snapshot, within a second. When it cannot run, nobody else ends this state: alerts go on
    // then, and the snapshot has what is in the log when it is sent
    return aclk_host_config && aclk_alert_snapshot_state_get(aclk_host_config) == ACLK_ALERT_SNAPSHOT_READY &&
           aclk_online_for_alerts() && aclk_alert_streaming_enabled(aclk_host_config);
}

void nd_health_tell_cloud_of_events(RRDHOST *host) {
    struct aclk_sync_cfg_t *aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
    if(!aclk_host_config || !aclk_alert_snapshot_mark_ready(aclk_host_config)) {
        worker_is_busy(NETDATA_HEALTH_JOB_QUEUE);
        if(!process_alert_pending_queue(host))
            return;
    }
    rrdhost_flag_set(host, RRDHOST_FLAG_ACLK_STREAM_ALERTS);
}

void nd_health_cloud_agent(netdata_health_cloud_node_visitor_t visit, void *context) {
    struct aclk_sync_cfg_t *config = __atomic_load_n(&localhost->aclk_host_config, __ATOMIC_ACQUIRE);
    if(!config)
        return;

    char id[UUID_STR_LEN];
    aclk_node_id_copy(config, id);
    RRDHOST *host = rrdhost_find_by_node_id(id);
    if(!host || !(config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE)))
        return;

    aclk_node_id_copy(config, id);
    netdata_health_cloud_node_t node = {
        .id = health_bytes_of(id),
        .name = health_bytes_of(config->host ? rrdhost_hostname(config->host) : "N/A"),
    };
    visit(context, &node);
}

void nd_health_send_to_cloud(netdata_health_bytes_t message) {
    aclk_send_alarm_configuration(message.data, message.len);
}

void nd_health_ask_later(netdata_health_bytes_t message) {
    aclk_add_alert_message(message.data, message.len);
}

void nd_health_lookup_options(int32_t options, netdata_health_text_visitor_t visit, void *context) {
    CLEAN_BUFFER *names = buffer_create(0, &netdata_buffers_statistics.buffers_sqlite);
    rrdr_options_to_buffer(names, options);
    visit(context, (netdata_health_bytes_t){ .data = (const uint8_t *)buffer_tostring(names), .len = buffer_strlen(names) });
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

void *health_main(void *ptr) {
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
    return NULL;
}
