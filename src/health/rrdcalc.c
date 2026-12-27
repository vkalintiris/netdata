// SPDX-License-Identifier: GPL-3.0-or-later

#include "database/rrd.h"
#include "health_internals.h"
#include "health-alert-entry.h"

// ----------------------------------------------------------------------------
// RRDCALC helpers

void rrdcalc_flags_to_json_array(BUFFER *wb, const char *key, RRDCALC_FLAGS flags) {
    buffer_json_member_add_array(wb, key);

    if(flags & RRDCALC_FLAG_DB_ERROR)
        buffer_json_add_array_item_string(wb, "DB_ERROR");
    if(flags & RRDCALC_FLAG_DB_NAN)
        buffer_json_add_array_item_string(wb, "DB_NAN");
    if(flags & RRDCALC_FLAG_CALC_ERROR)
        buffer_json_add_array_item_string(wb, "CALC_ERROR");
    if(flags & RRDCALC_FLAG_WARN_ERROR)
        buffer_json_add_array_item_string(wb, "WARN_ERROR");
    if(flags & RRDCALC_FLAG_CRIT_ERROR)
        buffer_json_add_array_item_string(wb, "CRIT_ERROR");
    if(flags & RRDCALC_FLAG_RUNNABLE)
        buffer_json_add_array_item_string(wb, "RUNNABLE");
    if(flags & RRDCALC_FLAG_DISABLED)
        buffer_json_add_array_item_string(wb, "DISABLED");
    if(flags & RRDCALC_FLAG_SILENCED)
        buffer_json_add_array_item_string(wb, "SILENCED");
    if(flags & RRDCALC_FLAG_RUN_ONCE)
        buffer_json_add_array_item_string(wb, "RUN_ONCE");

    buffer_json_array_close(wb);
}

void rrdcalc_runtime_snapshot_publish(RRDCALC *rc, usec_t global_id, const nd_uuid_t *transition_id) {
    rw_spinlock_write_lock(&rc->runtime_snapshot.spinlock);

    RRDCALC_RUNTIME_SNAPSHOT *state = &rc->runtime_snapshot.state;
    state->status = rc->status;
    state->run_flags = rc->run_flags;
    state->value = rc->value;
    state->last_updated = rc->last_updated;
    state->last_status_change = rc->last_status_change;
    state->last_status_change_value = rc->last_status_change_value;
    state->next_update = rc->next_update;
    state->db_after = rc->db_after;
    state->db_before = rc->db_before;
    state->delay_up_to_timestamp = rc->delay_up_to_timestamp;
    state->last_repeat = rc->last_repeat;
    state->delay_last = rc->delay_last;
    state->times_repeat = rc->times_repeat;

    if(transition_id) {
        state->global_id = global_id;
        uuid_copy(state->last_transition_id, *transition_id);
    }

    rw_spinlock_write_unlock(&rc->runtime_snapshot.spinlock);
}

void rrdcalc_runtime_snapshot_get(RRDCALC *rc, RRDCALC_RUNTIME_SNAPSHOT *snapshot) {
    rw_spinlock_read_lock(&rc->runtime_snapshot.spinlock);
    *snapshot = rc->runtime_snapshot.state;
    rw_spinlock_read_unlock(&rc->runtime_snapshot.spinlock);
}

void rrdcalc_runtime_strings_acquire(RRDCALC *rc, STRING **summary, STRING **info) {
    rw_spinlock_read_lock(&rc->runtime_snapshot.spinlock);

    if(summary)
        *summary = string_dup(rc->summary);
    if(info)
        *info = string_dup(rc->info);

    rw_spinlock_read_unlock(&rc->runtime_snapshot.spinlock);
}

inline const char *rrdcalc_status2string(RRDCALC_STATUS status) {
    switch(status) {
        case RRDCALC_STATUS_REMOVED:
            return "REMOVED";

        case RRDCALC_STATUS_UNDEFINED:
            return "UNDEFINED";

        case RRDCALC_STATUS_UNINITIALIZED:
            return "UNINITIALIZED";

        case RRDCALC_STATUS_CLEAR:
            return "CLEAR";

        case RRDCALC_STATUS_RAISED:
            return "RAISED";

        case RRDCALC_STATUS_WARNING:
            return "WARNING";

        case RRDCALC_STATUS_CRITICAL:
            return "CRITICAL";

        default:
            netdata_log_error("Unknown alarm status %d", status);
            return "UNKNOWN";
    }
}

static ALARM_ENTRY *rrdcalc_find_alarm_entry(RRDHOST *host, STRING *chart, STRING *name, nd_uuid_t *config_hash_id) {
    for(ALARM_ENTRY *ae = host->health_log.alarms; ae ;ae = ae->next) {
        if(unlikely(name == ae->name && chart == ae->chart && uuid_eq(ae->config_hash_id, *config_hash_id)))
            return ae;
    }

    return NULL;
}

void rrdcalc_alarm_id_prepare(RRDHOST *host, STRING *chart, STRING *name, nd_uuid_t *config_hash_id,
                              struct rrdcalc_alarm_id_prep *prep) {
    prep->from_log = false;
    prep->alarm_id = 0;
    prep->next_event_id = 1;

    rw_spinlock_read_lock(&host->health_log.spinlock);
    ALARM_ENTRY *ae = rrdcalc_find_alarm_entry(host, chart, name, config_hash_id);
    if(ae) {
        // copied: the entry can be pruned from the log before commit
        prep->from_log = true;
        prep->alarm_id = ae->alarm_id;
        prep->next_event_id = ae->alarm_event_id + 1;
    }
    rw_spinlock_read_unlock(&host->health_log.spinlock);

    if(prep->alarm_id)
        return;

    uint32_t sql_next_event_id = prep->next_event_id;
    uint32_t sql_alarm_id = sql_get_alarm_id(host, chart, name, &sql_next_event_id);
    if(sql_alarm_id) {
        prep->alarm_id = sql_alarm_id;
        prep->next_event_id = sql_next_event_id;
    }
}

// Returns false, picking nothing, when prepare copied a log entry that has been pruned since: the database may
// hold newer events for that alarm id (from another config of the same alert), so prepare must look again.
static bool rrdcalc_alarm_id_commit(RRDHOST *host, STRING *chart, STRING *name, nd_uuid_t *config_hash_id,
                                    const struct rrdcalc_alarm_id_prep *prep, uint32_t *alarm_id_out,
                                    uint32_t *next_event_id) {
    rw_spinlock_write_lock(&host->health_log.spinlock);

    // the log may have gained an entry for this alert since prepare: it is the newest
    ALARM_ENTRY *ae = rrdcalc_find_alarm_entry(host, chart, name, config_hash_id);

    uint32_t alarm_id;
    if(ae) {
        alarm_id = ae->alarm_id;
        *next_event_id = ae->alarm_event_id + 1;
    }
    else if(prep->from_log) {
        rw_spinlock_write_unlock(&host->health_log.spinlock);
        return false;
    }
    else if(prep->alarm_id) {
        alarm_id = prep->alarm_id;
        *next_event_id = prep->next_event_id;
    }
    else {
        if (unlikely(!host->health_log.next_alarm_id))
            host->health_log.next_alarm_id = get_uint32_id();
        alarm_id = host->health_log.next_alarm_id++;
    }

    rw_spinlock_write_unlock(&host->health_log.spinlock);
    *alarm_id_out = alarm_id;
    return true;
}

static void rrdcalc_runtime_string_replace(RRDCALC *rc, STRING **field, STRING *replacement) {
    rw_spinlock_write_lock(&rc->runtime_snapshot.spinlock);
    STRING *old = *field;
    *field = replacement;
    rw_spinlock_write_unlock(&rc->runtime_snapshot.spinlock);

    string_freez(old);
}

void rrdcalc_set_texts(RRDCALC *rc, STRING *summary, STRING *info) {
    rrdcalc_runtime_string_replace(rc, &rc->summary, summary);
    rrdcalc_runtime_string_replace(rc, &rc->info, info);
}

// ----------------------------------------------------------------------------
// RRDCALC index management for RRDSET

// the dictionary requires a unique key for every item
// we use {chart id}.{alert name} for both the RRDHOST and RRDSET alert indexes.

#define RRDCALC_MAX_KEY_SIZE 1024
static size_t rrdcalc_key(char *dst, size_t dst_len, const char *chart, const char *alert) {
    return snprintfz(dst, dst_len, "%s,on[%s]", alert, chart);
}

const RRDCALC_ACQUIRED *rrdcalc_from_rrdset_get(RRDSET *st, const char *alert_name) {
    char key[RRDCALC_MAX_KEY_SIZE + 1];
    size_t key_len = rrdcalc_key(key, RRDCALC_MAX_KEY_SIZE, rrdset_id(st), alert_name);

    const RRDCALC_ACQUIRED *rca = (const RRDCALC_ACQUIRED *)dictionary_get_and_acquire_item_advanced(st->rrdhost->rrdcalc_root_index, key, (ssize_t)key_len);

    if(!rca) {
        STRING *name = rrdset_text_dup(st, &st->name);
        key_len = rrdcalc_key(key, RRDCALC_MAX_KEY_SIZE, string2str(name), alert_name);
        string_freez(name);
        rca = (const RRDCALC_ACQUIRED *)dictionary_get_and_acquire_item_advanced(st->rrdhost->rrdcalc_root_index, key, (ssize_t)key_len);
    }

    return rca;
}

void rrdcalc_from_rrdset_release(RRDSET *st, const RRDCALC_ACQUIRED *rca) {
    if(!rca) return;

    dictionary_acquired_item_release(st->rrdhost->rrdcalc_root_index, (const DICTIONARY_ITEM *)rca);
}

RRDCALC *rrdcalc_acquired_to_rrdcalc(const RRDCALC_ACQUIRED *rca) {
    if(rca)
        return dictionary_acquired_item_value((const DICTIONARY_ITEM *)rca);

    return NULL;
}

// ----------------------------------------------------------------------------
// RRDCALC managing the linking with RRDSET

static void rrdcalc_link_to_rrdset(RRDCALC *rc) {
    RRDSET *st = rc->rrdset;

    rw_spinlock_write_lock(&st->alerts.spinlock);
    DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(st->alerts.base, rc, prev, next);
    rw_spinlock_write_unlock(&st->alerts.spinlock);

    rrdset_flag_set(st, RRDSET_FLAG_HAS_RRDCALC_LINKED);
}

static void rrdcalc_unlink_from_rrdset(RRDCALC *rc) {
    RRDSET *st = rc->rrdset;

    rw_spinlock_write_lock(&st->alerts.spinlock);

    if(rc->prev)
        DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(st->alerts.base, rc, prev, next);

    rc->rrdset = NULL;

    rw_spinlock_write_unlock(&st->alerts.spinlock);
}

// ----------------------------------------------------------------------------
// RRDCALC rrdhost index management - constructor

struct rrdcalc_constructor {
    RRDSET *rrdset;
    const RRD_ALERT_CONFIG *config;
    struct rrdcalc_alarm_id_prep id_prep;

    enum {
        RRDCALC_REACT_NONE,
        RRDCALC_REACT_NEW,
    } react_action;
};

static void rrdcalc_rrdhost_insert_callback(const DICTIONARY_ITEM *item, void *rrdcalc, void *constructor_data) {
    RRDCALC *rc = rrdcalc;
    struct rrdcalc_constructor *ctr = constructor_data;
    RRDSET *st = ctr->rrdset;
    RRDHOST *host = st->rrdhost;

    rc->key = string_strdupz(dictionary_acquired_item_name(item));
    rc->rrdset = st;
    rc->chart = string_dup(st->id);

    rrd_alert_config_copy(&rc->config, ctr->config);

    rc->next_event_id = 1;
    rc->value = NAN;
    rc->old_value = NAN;
    rc->last_repeat = 0;
    rc->times_repeat = 0;
    rc->last_status_change_value = rc->value;
    rc->last_status_change = now_realtime_sec();
    rw_spinlock_init(&rc->runtime_snapshot.spinlock);

    if(!rc->config.units)
        rc->config.units = string_dup(st->units);

    // the following interferes with replication, changing the alert frequency to unexpected values
    // let's respect user configuration, so we disable it
    
//    if(rc->config.update_every < rc->rrdset->update_every) {
//        netdata_log_info(
//            "HEALTH: alert '%s.%s' has update every %d, less than chart update every %d. "
//            "Setting alarm update frequency to %d.",
//            string2str(st->id), string2str(rc->config.name),
//            rc->config.update_every, rc->rrdset->update_every, rc->rrdset->update_every);
//
//        rc->config.update_every = st->update_every;
//    }

    while(!rrdcalc_alarm_id_commit(host, rc->chart, rc->config.name, &rc->config.hash_id, &ctr->id_prep,
                                   &rc->id, &rc->next_event_id))
        rrdcalc_alarm_id_prepare(host, rc->chart, rc->config.name, &rc->config.hash_id, &ctr->id_prep);

    // until the engine has filled in the labels
    rc->summary = string_dup(rc->config.summary);
    rc->info = string_dup(rc->config.info);

    rrdcalc_runtime_snapshot_publish(rc, 0, NULL);

    ctr->react_action = RRDCALC_REACT_NEW;
}

static bool rrdcalc_rrdhost_conflict_callback(const DICTIONARY_ITEM *item __maybe_unused, void *rrdcalc __maybe_unused, void *rrdcalc_new __maybe_unused, void *constructor_data) {
    struct rrdcalc_constructor *ctr = constructor_data;
    ctr->react_action = RRDCALC_REACT_NONE;
    return false;
}

static void rrdcalc_rrdhost_react_callback(const DICTIONARY_ITEM *item __maybe_unused, void *rrdcalc, void *constructor_data) {
    RRDCALC *rc = rrdcalc;
    struct rrdcalc_constructor *ctr = constructor_data;

    if(ctr->react_action == RRDCALC_REACT_NEW)
        rrdcalc_link_to_rrdset(rc);
}

// ----------------------------------------------------------------------------
// RRDCALC rrdhost index management - destructor

static void rrdcalc_rrdhost_delete_callback(const DICTIONARY_ITEM *item __maybe_unused, void *rrdcalc, void *rrdhost __maybe_unused) {
    RRDCALC *rc = rrdcalc;
    internal_fatal(rc->rrdset, "HEALTH: an alert is freed that is still linked to its chart");

    rrd_alert_config_cleanup(&rc->config);

    string_freez(rc->key);
    string_freez(rc->chart);

    string_freez(rc->info);
    string_freez(rc->summary);

    memset(rc, 0, sizeof(*rc));
}

// ----------------------------------------------------------------------------
// RRDCALC rrdhost index management - index API

void rrdcalc_rrdhost_index_init(RRDHOST *host) {
    // called more than once per host
    if(!host->rrdcalc_root_index) {
        host->rrdcalc_root_index = dictionary_create_advanced(DICT_OPTION_DONT_OVERWRITE_VALUE | DICT_OPTION_FIXED_SIZE,
                                                              &dictionary_stats_category_rrdhealth, sizeof(RRDCALC));

        dictionary_register_insert_callback(host->rrdcalc_root_index, rrdcalc_rrdhost_insert_callback, NULL);
        dictionary_register_conflict_callback(host->rrdcalc_root_index, rrdcalc_rrdhost_conflict_callback, NULL);
        dictionary_register_react_callback(host->rrdcalc_root_index, rrdcalc_rrdhost_react_callback, NULL);
        dictionary_register_delete_callback(host->rrdcalc_root_index, rrdcalc_rrdhost_delete_callback, host);

        health_rust_open(host);
    }
}

void rrdcalc_rrdhost_index_destroy(RRDHOST *host) {
    health_rust_close(host);
    rrdcalc_delete_all(host);
    dictionary_destroy(host->rrdcalc_root_index);
    host->rrdcalc_root_index = NULL;

}

extern __thread bool is_health_thread;

// The id lookup may run without the alert index write lock only when the host cannot be archived meanwhile:
// the health thread pins the hosts it works on, and localhost lives until shutdown. Other callers (DynCfg,
// reload) rely on that lock to hold off the host's teardown, so they keep looking up under it.
bool rrdcalc_caller_owns_host(RRDHOST *host) {
    return is_health_thread || host == localhost;
}

// a child that went offline while the health thread was looking up the id has had its alerts deleted
// already (rrdcalc_child_disconnected() takes the lock of the index after clearing the online flag): do not add one back.
// Only the atomic flag: the full eligibility check takes the receiver lock, which can wait on network I/O.
// This pass may already have consumed the pending flags that cleanup raised for the reconnect: raise them
// again (chart first, host last, as cleanup does), or a child that re-sends identical charts gets no alerts.
static bool rrdcalc_host_went_offline(RRDHOST *host, RRDSET *st) {
    if(!is_health_thread || rrdhost_flag_check(host, RRDHOST_FLAG_COLLECTOR_ONLINE))
        return false;

    rrdset_flag_set(st, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION);
    rrdhost_flag_set(host, RRDHOST_FLAG_PENDING_HEALTH_INITIALIZATION);
    return true;
}

RRDCALC *rrdcalc_make(RRDHOST *host, RRDSET *st, const RRD_ALERT_CONFIG *config, const struct rrdcalc_alarm_id_prep *id) {
    char key[RRDCALC_MAX_KEY_SIZE + 1];
    size_t key_len = rrdcalc_key(key, RRDCALC_MAX_KEY_SIZE, string2str(st->id), string2str(config->name));

    struct rrdcalc_constructor tmp = {
        .config = config,
        .rrdset = st,
        .id_prep = *id,
        .react_action = RRDCALC_REACT_NONE,
    };

    DICTIONARY *dict = host->rrdcalc_root_index;
    if(unlikely(!dict))
        return NULL;

    // the react callback links the new alert to its chart after the dictionary has released its own locks;
    // hold the write lock across the whole set, so that no walker can find the alert half-linked
    dictionary_write_lock(dict);
    RRDCALC *rc = NULL;
    if(!rrdcalc_host_went_offline(host, st))
        rc = dictionary_set_advanced(dict, key, (ssize_t)key_len, NULL, sizeof(RRDCALC), &tmp);
    dictionary_write_unlock(dict);

    return tmp.react_action == RRDCALC_REACT_NEW ? rc : NULL;
}

void rrdcalc_unmake(RRDHOST *host, RRDCALC *rc) {
    // NULL once the host is archived
    DICTIONARY *dict = host->rrdcalc_root_index;
    if(unlikely(!dict))
        return;

    dictionary_write_lock(dict);
    rrdcalc_unlink_from_rrdset(rc);
    dictionary_del_advanced(dict, string2str(rc->key), (ssize_t)string_strlen(rc->key));
    dictionary_write_unlock(dict);
}

// ----------------------------------------------------------------------------
// RRDCALC cleanup API functions

void rrdcalc_delete_all(RRDHOST *host) {
    health_rust_detach_all(host);
    dictionary_garbage_collect(host->rrdcalc_root_index);
}

void rrdcalc_delete_all_of_name(RRDHOST *host, STRING *name) {
    health_rust_detach_name(host, name);
    dictionary_garbage_collect(host->rrdcalc_root_index);
}

void rrdcalc_child_disconnected(RRDHOST *host) {
    rrdcalc_delete_all(host);

    // We just deleted every alert of this host, so we must also ask health to re-create them when
    // the child comes back. We cannot rely on chart re-registration to do it: rrdset_conflict_callback()
    // only raises these flags when a chart definition actually changed, and a reconnecting child
    // normally re-sends identical definitions. RRDHOST_FLAG_INITIALIZED_HEALTH is never cleared, so
    // health_initialize_rrdhost() will not re-apply the prototypes either.
    //
    // This is the initialization flag rather than the label-recheck one on purpose: the alert lists
    // are now empty, so the incremental apply path is correct and cheaper than detach-and-reattach.
    //
    // The flags stay pending, inert, for as long as the child is away: our caller clears
    // RRDHOST_FLAG_COLLECTOR_ONLINE before calling us, so rrdhost_should_run_health() is already
    // false by the time we raise them and nothing consumes them (health.enabled = false, set later
    // in the same caller, only reinforces this). They are consumed on the first health pass after
    // the host is online again, whichever path brings it back.
    RRDSET *st;
    rrdset_foreach_read(st, host) {
        rrdset_flag_set(st, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION);
    }
    rrdset_foreach_done(st);

    // last: health_execute_delayed_initializations() consumes the host flag before walking the
    // charts, so raising it first would let a pass slip through with the chart flags still unset
    rrdhost_flag_set(host, RRDHOST_FLAG_PENDING_HEALTH_INITIALIZATION);
}

static struct rrd_alert_expression expression_dup(struct rrd_alert_expression expression) {
    return (struct rrd_alert_expression){
        .source = string_dup(expression.source),
        .printed = string_dup(expression.printed),
    };
}

static void expression_cleanup(struct rrd_alert_expression *expression) {
    string_freez(expression->source);
    string_freez(expression->printed);
}

void rrd_alert_config_copy(RRD_ALERT_CONFIG *dst, const RRD_ALERT_CONFIG *src) {
    *dst = *src;

    dst->name = string_dup(src->name);
    dst->time_group_options = string_dup(src->time_group_options);

    dst->exec = string_dup(src->exec);
    dst->recipient = string_dup(src->recipient);

    dst->classification = string_dup(src->classification);
    dst->component = string_dup(src->component);
    dst->type = string_dup(src->type);

    dst->source = string_dup(src->source);
    dst->units = string_dup(src->units);
    dst->summary = string_dup(src->summary);
    dst->info = string_dup(src->info);

    dst->dimensions = string_dup(src->dimensions);

    dst->calculation = expression_dup(src->calculation);
    dst->warning = expression_dup(src->warning);
    dst->critical = expression_dup(src->critical);
}

void rrd_alert_config_cleanup(RRD_ALERT_CONFIG *ac) {
    string_freez(ac->name);
    string_freez(ac->time_group_options);

    string_freez(ac->exec);
    string_freez(ac->recipient);

    string_freez(ac->classification);
    string_freez(ac->component);
    string_freez(ac->type);

    string_freez(ac->source);
    string_freez(ac->units);
    string_freez(ac->summary);
    string_freez(ac->info);

    string_freez(ac->dimensions);

    expression_cleanup(&ac->calculation);
    expression_cleanup(&ac->warning);
    expression_cleanup(&ac->critical);

    memset(ac, 0, sizeof(*ac));
}
