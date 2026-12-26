// SPDX-License-Identifier: GPL-3.0-or-later

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"
#include "health-alert-entry.h"

static uint64_t health_evloop_iteration = 0;

uint64_t health_evloop_current_iteration(void) {
    return __atomic_load_n(&health_evloop_iteration, __ATOMIC_RELAXED);
}

uint64_t rrdhost_health_evloop_last_iteration(RRDHOST *host) {
    return __atomic_load_n(&host->health.evloop_iteration, __ATOMIC_RELAXED);
}

void rrdhost_set_health_evloop_iteration(RRDHOST *host) {
    __atomic_store_n(&host->health.evloop_iteration,
                     health_evloop_current_iteration(), __ATOMIC_RELAXED);
}

static inline uint64_t health_alert_status_snapshot_begin_update(RRDHOST *host) {
    // Make generation odd (writer in progress) so readers can safely retry/fallback.
    uint64_t generation = __atomic_add_fetch(&host->health.alert_status_snapshot.generation, 1, __ATOMIC_ACQ_REL);
    if(!(generation & 1))
        generation = __atomic_add_fetch(&host->health.alert_status_snapshot.generation, 1, __ATOMIC_ACQ_REL);

    __atomic_store_n(&host->health.alert_status_snapshot.valid, 0, __ATOMIC_RELEASE);
    return generation;
}

static inline void health_alert_status_snapshot_finish_update(
    RRDHOST *host,
    const struct health_alert_status_counts *counts,
    uint64_t odd_generation) {

    __atomic_store_n(&host->health.alert_status_snapshot.counts.clear, counts->clear, __ATOMIC_RELAXED);
    __atomic_store_n(&host->health.alert_status_snapshot.counts.warning, counts->warning, __ATOMIC_RELAXED);
    __atomic_store_n(&host->health.alert_status_snapshot.counts.critical, counts->critical, __ATOMIC_RELAXED);
    __atomic_store_n(&host->health.alert_status_snapshot.counts.undefined, counts->undefined, __ATOMIC_RELAXED);
    __atomic_store_n(&host->health.alert_status_snapshot.counts.uninitialized, counts->uninitialized, __ATOMIC_RELAXED);

    __atomic_store_n(&host->health.alert_status_snapshot.valid, 1, __ATOMIC_RELEASE);
    __atomic_store_n(&host->health.alert_status_snapshot.generation, odd_generation + 1, __ATOMIC_RELEASE);
}

// ----------------------------------------------------------------------------
// health main thread and friends

static void health_sleep(time_t next_run) {
    time_t now = now_realtime_sec();
    if(now < next_run) {
        worker_is_idle();
        while (now < next_run && service_running(SERVICE_HEALTH)) {
            sleep_usec(USEC_PER_SEC);
            now = now_realtime_sec();
        }
    }
}

static void health_execute_delayed_initializations(RRDHOST *host) {
    health_plugin_init();

    RRDSET *st;

    // Atomically snapshot + clear the host pending flags. A separate check-then-clear
    // would race with concurrent setters (e.g. label updaters in plugins/streaming),
    // and a flag set between check and clear would be lost.
    RRDHOST_FLAGS old_host_flags = rrdhost_flag_set_and_clear(
        host, 0,
        RRDHOST_FLAG_PENDING_HEALTH_INITIALIZATION | RRDHOST_FLAG_PENDING_LABEL_RECHECK);

    bool host_pending_init    = old_host_flags & RRDHOST_FLAG_PENDING_HEALTH_INITIALIZATION;
    bool host_pending_recheck = old_host_flags & RRDHOST_FLAG_PENDING_LABEL_RECHECK;

    if (!host_pending_init && !host_pending_recheck) return;

    rrdset_foreach_reentrant(st, host) {
        // Same race applies per-chart: snapshot + clear atomically so a concurrent
        // CLABEL stream commit or rrdset_update_rrdlabels() cannot have its
        // pending-recheck request swallowed by a separate clear.
        RRDSET_FLAGS old_st_flags = rrdset_flag_set_and_clear(
            st, 0,
            RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION | RRDSET_FLAG_PENDING_LABEL_RECHECK);

        bool needs_init    = old_st_flags & RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION;
        bool needs_recheck = host_pending_recheck || (old_st_flags & RRDSET_FLAG_PENDING_LABEL_RECHECK);

        if (!needs_init && !needs_recheck)
            continue;

        worker_is_busy(WORKER_HEALTH_JOB_DELAYED_INIT_RRDSET);
        HEALTH_TRACE(changed(st, needs_recheck));

        // recheck path subsumes init: reset detaches all current alerts on the
        // chart and reattaches by re-evaluating every prototype against the
        // current labels, which also picks up first-attach matches.
        if (needs_recheck)
            health_prototype_reset_alerts_for_rrdset(st);
        else
            health_prototype_alerts_for_rrdset_incrementally(st);

        if (!service_running(SERVICE_HEALTH))
            break;
    }
    rrdset_foreach_done(st);
}

static void health_initialize_rrdhost(RRDHOST *host) {
    health_plugin_init();

    if(!host->health.enabled ||
        rrdhost_flag_check(host, RRDHOST_FLAG_INITIALIZED_HEALTH) ||
        !service_running(SERVICE_HEALTH))
        return;

    host->health_log.max = health_globals.config.health_log_entries_max;
    // a child has that of stream.conf since it connected
    if(!host->health_log.health_log_retention_s)
        host->health_log.health_log_retention_s = health_globals.config.health_log_retention_s;
    host->health.default_exec = string_dup(health_globals.config.default_exec);
    host->health.default_recipient = string_dup(health_globals.config.default_recipient);
    host->health.use_summary_for_notifications = health_globals.config.use_summary_for_notifications;

    host->health_log.next_log_id = get_uint32_id();
    host->health_log.next_alarm_id = 0;

    sql_health_alarm_log_load(host);
    HEALTH_TRACE(loaded(host));
    health_rust_restore(host);
    rrdhost_flag_set(host, RRDHOST_FLAG_INITIALIZED_HEALTH);


    if (!service_running(SERVICE_HEALTH))
        return;

    health_apply_prototypes_to_host(host);
}

static inline int check_if_resumed_from_suspension(void) {
    static usec_t last_realtime = 0, last_monotonic = 0;
    usec_t realtime = now_realtime_usec(), monotonic = now_monotonic_usec();
    int ret = 0;

    // detect if monotonic and realtime have twice the difference
    // in which case we assume the system was just waken from hibernation

    if(last_realtime && last_monotonic && realtime > last_realtime && monotonic >= last_monotonic) {
        usec_t realtime_delta = realtime - last_realtime;
        usec_t monotonic_delta = monotonic - last_monotonic;

        // Equivalent to realtime_delta > 2 * monotonic_delta, without unsigned overflow.
        if(realtime_delta > monotonic_delta && realtime_delta - monotonic_delta > monotonic_delta)
            ret = 1;
    }

    last_realtime = realtime;
    last_monotonic = monotonic;

    return ret;
}

// Transitions created while a loop walks the alert dictionary are linked into the health log there, but saved to SQLite
// only after the walk: a save can take seconds on slow storage, and chart cleanup waits for this dictionary's write lock
// while it holds the chart dictionary's, so ML, collectors and the web API would stall behind every save. The saves
// stay synchronous and in creation order; each loop drains its own before the next loop starts. Only the health thread
// runs these loops, so one buffer is reused.
static __thread struct {
    struct {
        ALARM_ENTRY *update_ae;
        ALARM_ENTRY *ae;
    } *array;
    size_t used;
    size_t size;
} health_pending_saves = { 0 };

void health_pending_saves_add(RRDHOST *host, ALARM_ENTRY *ae) {
    if(unlikely(health_pending_saves.used == health_pending_saves.size)) {
        health_pending_saves.size = health_pending_saves.size ? health_pending_saves.size * 2 : 64;
        health_pending_saves.array = reallocz(
            health_pending_saves.array, health_pending_saves.size * sizeof(*health_pending_saves.array));
    }

    health_pending_saves.array[health_pending_saves.used].update_ae = health_alarm_log_add_entry_linked(host, ae);
    health_pending_saves.array[health_pending_saves.used].ae = ae;
    health_pending_saves.used++;
}

void health_pending_saves_drain(RRDHOST *host) {
    for(size_t i = 0; i < health_pending_saves.used; i++)
        health_alarm_log_save_linked(host, health_pending_saves.array[i].update_ae, health_pending_saves.array[i].ae);

    health_pending_saves.used = 0;
}

int health_query_alert(RRDCALC *rc, RRDSET *st, ONEWAYALLOC *owa, int *value_is_null) {
    worker_is_busy(WORKER_HEALTH_JOB_DB_QUERY);

    // the condition as the user wrote it; only the groupings
    // that take a bare number still need formatting
    char group_options_buf[100];
    const char *group_options = rrdcalc_time_group_options(rc);
    if(!group_options) {
        switch(rc->config.time_group) {
            case RRDR_GROUPING_PERCENTILE:
            case RRDR_GROUPING_TRIMMED_MEAN:
            case RRDR_GROUPING_TRIMMED_MEDIAN:
                snprintfz(group_options_buf, sizeof(group_options_buf),
                          NETDATA_DOUBLE_FORMAT_AUTO,
                          rc->config.time_group_value);
                group_options = group_options_buf;
                break;

            case RRDR_GROUPING_COUNTIF:
            case RRDR_GROUPING_PERCENTAGE_OF_TIME:
            case RRDR_GROUPING_NUMBER_OF_FLAPS:
            case RRDR_GROUPING_NUMBER_OF_TIMES:
                // an alert stored before the expression column
                // existed carries only the condition/value pair
                snprintfz(group_options_buf, sizeof(group_options_buf),
                          "%s" NETDATA_DOUBLE_FORMAT_AUTO,
                          alerts_group_conditions_id2txt(rc->config.time_group_condition),
                          rc->config.time_group_value);
                group_options = group_options_buf;
                break;

            default:
                break;
        }
    }

    int ret = rrdset2value_api_v1_with_owa(owa,
                                  st, NULL, &rc->value, rrdcalc_dimensions(rc), 1,
                                  rc->config.after, rc->config.before, rc->config.time_group, group_options,
                                  0, rc->config.options | RRDR_OPTION_SELECTED_TIER,
                                  &rc->db_after,&rc->db_before,
                                  NULL, NULL, NULL,
                                  value_is_null, NULL, 0, 0,
                                  QUERY_SOURCE_HEALTH, STORAGE_PRIORITY_SYNCHRONOUS);

    HEALTH_TRACE(lookup(rc, ret, *value_is_null));
    return ret;
}

// Everything before the evaluation of the alerts of a host. Returns false if they are not evaluated now.
static bool health_prepare_host(RRDHOST *host, bool apply_hibernation_delay, time_t now) {
    if(unlikely(!rrdhost_should_run_health(host))) {
        process_alert_pending_queue_of_alerts_d(host);
        return false;
    }

    rrdhost_set_health_evloop_iteration(host);

    //#define rrdhost_pending_alert_transitions(host) (__atomic_load_n(&((host)->aclk_config.alert_transition.pending), __ATOMIC_RELAXED))

    if (unlikely(__atomic_load_n(&host->health.pending_transitions, __ATOMIC_RELAXED))) {
        nd_log(NDLS_DAEMON, NDLP_DEBUG,
               "Host \"%s\" has pending alert transitions to save, postponing health checks",
               rrdhost_hostname(host));
        return false;
    }

    if (unlikely(!rrdhost_flag_check(host, RRDHOST_FLAG_INITIALIZED_HEALTH)))
        health_initialize_rrdhost(host);

    health_execute_delayed_initializations(host);

    if (unlikely(apply_hibernation_delay)) {
        nd_log(NDLS_DAEMON, NDLP_DEBUG,
               "[%s]: Postponing health checks for %"PRId32" seconds.",
               rrdhost_hostname(host),
               health_globals.config.postpone_alarms_during_hibernation_for_seconds);

        host->health.delay_up_to =
            nd_time_t_add_saturating(now, health_globals.config.postpone_alarms_during_hibernation_for_seconds);
    }

    if (unlikely(host->health.delay_up_to)) {
        if (unlikely(now < host->health.delay_up_to))
            return false;

        nd_log(NDLS_DAEMON, NDLP_DEBUG,
               "[%s]: Resuming health checks after delay.",
               rrdhost_hostname(host));

        host->health.delay_up_to = 0;
    }

    worker_is_busy(WORKER_HEALTH_JOB_HOST_LOCK);
    {
        struct aclk_sync_cfg_t *aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
        // the push sends the snapshot, within a second. When it cannot run, nobody else ends this state: alerts go on
        // then, and the snapshot has what is in the log when it is sent
        if (aclk_host_config && aclk_alert_snapshot_state_get(aclk_host_config) == ACLK_ALERT_SNAPSHOT_READY &&
            aclk_online_for_alerts() && aclk_alert_streaming_enabled(aclk_host_config))
            return false;
    }

    return true;
}

// Evaluates the alerts of a host and sends the notifications that are due. Returns false if health stopped, or the host stopped
// being collected. All hosts of an iteration share `owa`: the engine resets it before each query.
static bool health_evaluate_and_notify(RRDHOST *host, time_t now, time_t *next_run, ONEWAYALLOC *owa) {
    worker_is_busy(WORKER_HEALTH_JOB_CALC_EVAL);

    struct health_alert_status_counts status_counts = { 0 };
    if(likely(health_rust_pass(host, now, next_run, owa, &status_counts))) {
        uint64_t snapshot_generation = health_alert_status_snapshot_begin_update(host);
        health_alert_status_snapshot_finish_update(host, &status_counts, snapshot_generation);
    }

    if(unlikely(!service_running(SERVICE_HEALTH) || !rrdhost_should_run_health(host)))
        return false;

    worker_is_busy(WORKER_HEALTH_JOB_ALARM_LOG_PROCESS);
    health_alarm_log_free_finished(host);
    return true;
}

static void health_event_loop_for_host(RRDHOST *host, bool apply_hibernation_delay, time_t now, time_t *next_run, ONEWAYALLOC *owa) {
    if(!health_prepare_host(host, apply_hibernation_delay, now))
        return;

    if(!health_evaluate_and_notify(host, now, next_run, owa))
        return;

    int32_t pending = __atomic_load_n(&host->health.pending_transitions, __ATOMIC_RELAXED);
    if (pending)
        commit_alert_transitions(host);

    if (!__atomic_load_n(&host->health.pending_transitions, __ATOMIC_RELAXED)) {
        struct aclk_sync_cfg_t *aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
        if (aclk_host_config && aclk_alert_snapshot_mark_ready(aclk_host_config)) {
            rrdhost_flag_set(host, RRDHOST_FLAG_ACLK_STREAM_ALERTS);
        } else {
            worker_is_busy(WORKER_HEALTH_JOB_ALARM_LOG_QUEUE);
            if (process_alert_pending_queue(host))
                rrdhost_flag_set(host, RRDHOST_FLAG_ACLK_STREAM_ALERTS);
        }
    }
    worker_is_idle();
}

__thread bool is_health_thread = false;
static void health_event_loop(void) {

    is_health_thread = true;
    while(service_running(SERVICE_HEALTH)) {
        if(!stream_control_health_should_be_running()) {
            worker_is_idle();
            stream_control_throttle();
            continue;
        }

        time_t now = now_realtime_sec();
        bool apply_hibernation_delay = false;
        time_t next_run = nd_time_t_add_saturating(now, health_globals.config.run_at_least_every_seconds);

        if (unlikely(check_if_resumed_from_suspension())) {
            apply_hibernation_delay = true;
            // before the nodes, see alert_rules_tick()
            alert_rules_pause();

            nd_log(NDLS_DAEMON, NDLP_NOTICE,
                   "Postponing alarm checks for %"PRId32" seconds, "
                   "because it seems that the system was just resumed from suspension.",
                   (int32_t)health_globals.config.postpone_alarms_during_hibernation_for_seconds);
            schedule_node_state_update(localhost, 10);
        }

        HEALTH_TRACE(pass(now, apply_hibernation_delay));

        if (unlikely(health_silencers_all_alarms_disabled())) {
            static int logged=0;
            if (!logged) {
                nd_log(NDLS_DAEMON, NDLP_DEBUG,
                       "Skipping health checks, because all alarms are disabled via API command.");
                logged = 1;
            }
        }

        worker_is_busy(WORKER_HEALTH_JOB_RRD_LOCK);
        __atomic_add_fetch(&health_evloop_iteration, 1, __ATOMIC_RELAXED);

        // Bound retained query scratch to this iteration, across all hosts.
        ONEWAYALLOC *iter_owa = onewayalloc_create(0);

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

            health_event_loop_for_host(host, apply_hibernation_delay, now, &next_run, iter_owa);
            rrdhost_pin_release(host);
        }
        dfe_done(host);

        onewayalloc_destroy(iter_owa);

        if(unlikely(!service_running(SERVICE_HEALTH)))
            break;

        // wait for all notifications to finish before allowing health to be cleaned up
        worker_is_busy(WORKER_HEALTH_JOB_WAIT_EXEC);
        wait_for_all_notifications_to_finish_before_allowing_health_to_be_cleaned_up();
        worker_is_idle();

#ifdef NETDATA_HEALTH_TRACE
        if(health_trace_enabled) {
            if(!health_trace_wait(next_run))
                break;

            continue;
        }
#endif

        health_sleep(next_run);
    } // forever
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
    worker_register_job_name(WORKER_HEALTH_JOB_RRD_LOCK, "rrd lock");
    worker_register_job_name(WORKER_HEALTH_JOB_HOST_LOCK, "host lock");
    worker_register_job_name(WORKER_HEALTH_JOB_DB_QUERY, "db lookup");
    worker_register_job_name(WORKER_HEALTH_JOB_CALC_EVAL, "calc eval");
    worker_register_job_name(WORKER_HEALTH_JOB_ALARM_LOG_ENTRY, "alert log entry");
    worker_register_job_name(WORKER_HEALTH_JOB_ALARM_LOG_PROCESS, "alert log process");
    worker_register_job_name(WORKER_HEALTH_JOB_ALARM_LOG_QUEUE, "alert log queue");
    worker_register_job_name(WORKER_HEALTH_JOB_WAIT_EXEC, "alert wait exec");
    worker_register_job_name(WORKER_HEALTH_JOB_DELAYED_INIT_RRDSET, "rrdset init");

    CLEANUP_FUNCTION_REGISTER(health_main_cleanup) cleanup_ptr = ptr;
    health_event_loop();
    return NULL;
}
