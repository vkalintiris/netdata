// SPDX-License-Identifier: GPL-3.0-or-later

#include "sqlite_health.h"
#include "sqlite_functions.h"
#include "sqlite_db_migration.h"
#include "sqlite_metadata.h"
#include "health/health_internals.h"
#include "health/health-alert-entry.h"
#include "health/health-trace.h"
#include "database/contexts/api_v2_contexts_alerts.h"

extern __thread bool is_health_thread;

#define MAX_HEALTH_SQL_SIZE 2048

// The tables also have a copy of the alerts of alerts.d, for Netdata Cloud (src/crates/netdata-alerts/src/cloud.rs). Nothing
// here cares for them, but a build without them ends them as its own.
#ifdef ENABLE_PROMQL
#define SQL_NOT_OF_ALERTS_D(table) " AND " table ".kind IS NOT 1 "
#else
#define SQL_NOT_OF_ALERTS_D(table) " "
#endif

#define SQLITE3_BIND_STRING_OR_NULL(res, param, key)                                                                   \
    ((key) ? sqlite3_bind_text((res), (param), string2str(key), -1, SQLITE_STATIC) : sqlite3_bind_null((res), (param)))

#define SQLITE3_BIND_TRANSIENT_STRING_OR_NULL(res, param, key)                                                                   \
    ((key) ? sqlite3_bind_text((res), (param), string2str(key), -1, SQLITE_TRANSIENT) : sqlite3_bind_null((res), (param)))

#define SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, param)                                                                   \
    ({                                                                                                                 \
        int _param = (param);                                                                                          \
        sqlite3_column_type((res), (_param)) != SQLITE_NULL ?                                                          \
            string_strdupz((char *)sqlite3_column_text((res), (_param))) :                                             \
            NULL;                                                                                                      \
    })

/* Health related SQL queries
   Updates an entry in the table
*/
#define SQL_UPDATE_HEALTH_LOG                                                                                          \
    "UPDATE health_log_detail SET updated_by_id = @updated_by, flags = @flags, exec_run_timestamp = @exec_time, "      \
    "exec_code = @exec_code WHERE unique_id = @unique_id AND alarm_id = @alarm_id AND transition_id = @transaction"

// The fields of a published entry that other threads change while it is saved: a newer transition sets UPDATED
// and updated_by_id, the notification sets the EXEC_* flags, exec_run_timestamp and exec_code, and the savers set
// SAVED. Each writer stores its field before the flags change that announces it (release), so loading the flags
// first (acquire) never gives a flag without its field. A save that races a writer can persist an intermediate
// row; the entry's next save persists the final one.
struct health_ae_mutable_fields {
    uint32_t flags;
    uint32_t updated_by_id;
    time_t exec_run_timestamp;
    int exec_code;
};

static inline struct health_ae_mutable_fields health_ae_mutable_fields_get(ALARM_ENTRY *ae)
{
    struct health_ae_mutable_fields f;
    f.flags = atomic_flags_get(&ae->flags);
    f.updated_by_id = __atomic_load_n(&ae->updated_by_id, __ATOMIC_RELAXED);
    f.exec_run_timestamp = __atomic_load_n(&ae->exec_run_timestamp, __ATOMIC_RELAXED);
    f.exec_code = __atomic_load_n(&ae->exec_code, __ATOMIC_RELAXED);
    return f;
}

static void sql_health_alarm_log_update(RRDHOST *host, ALARM_ENTRY *ae)
{
    static __thread sqlite3_stmt *compiled_res = NULL;
    sqlite3_stmt *res = NULL;

    if (!SQLITE_ACQUIRE_STATEMENT(is_health_thread, db_meta, SQL_UPDATE_HEALTH_LOG, &compiled_res, &res))
        return;

    int rc;
    struct health_ae_mutable_fields f = health_ae_mutable_fields_get(ae);

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) f.updated_by_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) f.flags));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) f.exec_run_timestamp));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, f.exec_code));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) ae->unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) ae->alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &ae->transition_id, sizeof(ae->transition_id), SQLITE_STATIC));

    param = 0;
    rc = sqlite3_step_monitored(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("HEALTH [%s]: Failed to update health log, rc = %d", rrdhost_hostname(host), rc);
    }

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_RELEASE_STATEMENT(is_health_thread, res);
}

/* Health related SQL queries
 *
 * Inserts an entry in the tables
 *   alert_queue
 *   health_log
 *   health_log_detail
 *
*/

int calculate_delay(RRDCALC_STATUS old_status, RRDCALC_STATUS new_status)
{
    int delay = ALERT_TRANSITION_DELAY_NONE;
    switch(old_status) {
        case RRDCALC_STATUS_REMOVED:
            switch (new_status) {
                case RRDCALC_STATUS_UNINITIALIZED:
                    delay = ALERT_TRANSITION_DELAY_LONG;
                    break;
                case RRDCALC_STATUS_CLEAR:
                    delay = ALERT_TRANSITION_DELAY_SHORT;
                    break;
                default:
                    delay = ALERT_TRANSITION_DELAY_NONE;
                    break;
            }
            break;
        case RRDCALC_STATUS_UNDEFINED:
        case RRDCALC_STATUS_UNINITIALIZED:
            switch (new_status) {
                case RRDCALC_STATUS_REMOVED:
                case RRDCALC_STATUS_UNINITIALIZED:
                case RRDCALC_STATUS_UNDEFINED:
                    delay = ALERT_TRANSITION_DELAY_LONG;
                    break;
                case RRDCALC_STATUS_CLEAR:
                    delay = ALERT_TRANSITION_DELAY_SHORT;
                    break;
                default:
                    delay = ALERT_TRANSITION_DELAY_NONE;
                    break;
            }
            break;
        case RRDCALC_STATUS_CLEAR:
            switch (new_status) {
                case RRDCALC_STATUS_REMOVED:
                case RRDCALC_STATUS_UNINITIALIZED:
                case RRDCALC_STATUS_UNDEFINED:
                    delay = ALERT_TRANSITION_DELAY_LONG;
                    break;
                case RRDCALC_STATUS_WARNING:
                case RRDCALC_STATUS_CRITICAL:
                default:
                    delay = ALERT_TRANSITION_DELAY_NONE;
                    break;

            }
            break;
        case RRDCALC_STATUS_WARNING:
        case RRDCALC_STATUS_CRITICAL:
            switch (new_status) {
                case RRDCALC_STATUS_UNINITIALIZED:
                case RRDCALC_STATUS_UNDEFINED:
                    delay = ALERT_TRANSITION_DELAY_LONG;
                    break;
                case RRDCALC_STATUS_REMOVED:
                case RRDCALC_STATUS_CLEAR:
                    delay = ALERT_TRANSITION_DELAY_SHORT;
                    break;
                default:
                    delay = ALERT_TRANSITION_DELAY_NONE;
                    break;
            }
            break;
        default:
            delay = ALERT_TRANSITION_DELAY_NONE;
            break;
    }
    return delay;
}

// Queues the transition only while it is the alert's latest saved one (health_log.last_transition_id). An alert's
// transitions can be saved out of order (the metadata thread saves link/unlink entries, the health thread its own),
// so an older transition saved late must not replace a newer one here, nor be queued again after the newer one was
// already drained.
#define SQL_INSERT_ALERT_PENDING_QUEUE                                                                                 \
    "INSERT INTO alert_queue (host_id, health_log_id, unique_id, alarm_id, status, date_scheduled)"                    \
    "  SELECT @host_id, @health_log_id, @unique_id, @alarm_id, @new_status, @delay FROM health_log hl"                 \
    "  WHERE hl.health_log_id = @health_log_id AND hl.last_transition_id = @transition_id"                             \
    "  AND EXISTS (SELECT 1 FROM health_log_detail hld WHERE hld.transition_id = @transition_id)"                      \
    " ON CONFLICT (host_id, health_log_id, alarm_id)"                                                                  \
    " DO UPDATE SET status = excluded.status, unique_id = excluded.unique_id, "                                        \
    " date_scheduled = MIN(date_scheduled, excluded.date_scheduled)"

void insert_alert_queue(
    RRDHOST *host,
    uint64_t health_log_id,
    int64_t unique_id,
    uint32_t alarm_id,
    nd_uuid_t *transition_id,
    RRDCALC_STATUS old_status,
    RRDCALC_STATUS new_status,
    time_t trigger_time)
{
    // check before preparing: an early return after PREPARE_STATEMENT would leak the statement
    struct aclk_sync_cfg_t *aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
    if (!aclk_host_config)
        return;

    static __thread sqlite3_stmt *compiled_res = NULL;
    sqlite3_stmt *res = NULL;

    if (!SQLITE_ACQUIRE_STATEMENT(is_health_thread, db_meta, SQL_INSERT_ALERT_PENDING_QUEUE, &compiled_res, &res))
        return;

    int rc;

    time_t submit_delay = nd_time_t_add_saturating(trigger_time, calculate_delay(old_status, new_status));

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)health_log_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, new_status));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, submit_delay));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, transition_id, sizeof(*transition_id), SQLITE_STATIC));

    param = 0;
    rc = sqlite3_step_monitored(res);
    // also when the gate queued nothing: an early due time only costs one drain that finds nothing
    if (rc == SQLITE_DONE)
        alert_queue_next_due_lower(host, submit_delay);
    else
        error_report(
            "HEALTH [%s]: Failed to execute insert_alert_queue, rc = %d", rrdhost_hostname(host), rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_RELEASE_STATEMENT(is_health_thread, res);
}

#define SQL_INSERT_HEALTH_LOG_DETAIL                                                                                         \
    "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, "                                    \
    "updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, "  \
    "info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, summary) " \
    " VALUES (@health_log_id,@unique_id,@alarm_id,@alarm_event_id,@updated_by_id,@updates_id,@when_key,@duration,"           \
    "@non_clear_duration,@flags,@exec_run_timestamp,@delay_up_to_timestamp, @info,@exec_code,@new_status,@old_status,"       \
    "@delay,@new_value,@old_value,@last_repeat,@transition_id,@global_id,@summary)"

static bool sql_health_alarm_log_insert_detail(RRDHOST *host, uint64_t health_log_id, ALARM_ENTRY *ae)
{
    static __thread sqlite3_stmt *compiled_res = NULL;
    sqlite3_stmt *res = NULL;

    if (!SQLITE_ACQUIRE_STATEMENT(is_health_thread, db_meta, SQL_INSERT_HEALTH_LOG_DETAIL, &compiled_res, &res))
        return false;

    int rc = SQLITE_ERROR;
    struct health_ae_mutable_fields f = health_ae_mutable_fields_get(ae);

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)health_log_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->alarm_event_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)f.updated_by_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->updates_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->when));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->duration));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->non_clear_duration));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)f.flags));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)f.exec_run_timestamp));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->delay_up_to_timestamp));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->info));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, f.exec_code));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, ae->new_status));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, ae->old_status));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, ae->delay));
    SQLITE_BIND_FAIL(done, sqlite3_bind_double(res, ++param, ae->new_value));
    SQLITE_BIND_FAIL(done, sqlite3_bind_double(res, ++param, ae->old_value));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->last_repeat));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &ae->transition_id, sizeof(ae->transition_id), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->global_id));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->summary));

    param = 0;
    rc = sqlite3_step_monitored(res);
    if (rc == SQLITE_DONE)
        atomic_flags_set(&ae->flags, HEALTH_ENTRY_FLAG_SAVED);
    else
        error_report(
            "HEALTH [%s]: Failed to execute SQL_INSERT_HEALTH_LOG_DETAIL, rc = %d", rrdhost_hostname(host), rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_RELEASE_STATEMENT(is_health_thread, res);

    return rc == SQLITE_DONE;
}

// The alert's latest transition only moves forward: an older transition saved after a newer one (see
// SQL_INSERT_ALERT_PENDING_QUEUE) leaves it alone. It is set only once the transition's detail row exists, so the
// unique_id it is compared with is always there; a pointer to a missing row (NULL, cleaned up) gives way.
// unique_id is a uint32_t that starts from the epoch (rrd.h), so the comparison holds until it wraps, around 2106.
#define SQL_SET_LATEST_TRANSITION                                                                                      \
    "UPDATE health_log SET last_transition_id = @transition_id, chart_name = @chart_name, "                            \
    " config_hash_id = @config_hash_id WHERE health_log_id = @health_log_id"                                           \
    " AND IFNULL((SELECT hld.unique_id FROM health_log_detail hld"                                                     \
    "   WHERE hld.transition_id = health_log.last_transition_id), 0) <= @unique_id"

static void sql_health_alarm_log_set_latest(RRDHOST *host, uint64_t health_log_id, ALARM_ENTRY *ae)
{
    static __thread sqlite3_stmt *compiled_res = NULL;
    sqlite3_stmt *res = NULL;

    if (!SQLITE_ACQUIRE_STATEMENT(is_health_thread, db_meta, SQL_SET_LATEST_TRANSITION, &compiled_res, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &ae->transition_id, sizeof(ae->transition_id), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->chart_name));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &ae->config_hash_id, sizeof(ae->config_hash_id), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)health_log_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)ae->unique_id));

    param = 0;
    int rc = sqlite3_step_monitored(res);
    if (rc != SQLITE_DONE)
        error_report("HEALTH [%s]: Failed to execute SQL_SET_LATEST_TRANSITION, rc = %d", rrdhost_hostname(host), rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_RELEASE_STATEMENT(is_health_thread, res);
}

// A new alert starts without a latest transition: sql_health_alarm_log_set_latest() names it once its detail is saved.
#define SQL_INSERT_HEALTH_LOG                                                                                          \
    "INSERT INTO health_log (host_id, alarm_id, "                                                                      \
    "config_hash_id, name, chart, exec, recipient, units, chart_context, chart_name) "                                 \
    "VALUES (@host_id,@alarm_id, @config_hash_id,@name,@chart,@exec,@recipient,@units,@chart_context,"                 \
    "@chart_name) ON CONFLICT (host_id, alarm_id) DO UPDATE "                                                          \
    "SET alarm_id = excluded.alarm_id RETURNING health_log_id"

static void sql_health_alarm_log_insert(RRDHOST *host, ALARM_ENTRY *ae)
{
    static __thread sqlite3_stmt *compiled_res = NULL;
    sqlite3_stmt *res = NULL;
    int rc;
    uint64_t health_log_id;

    if (!SQLITE_ACQUIRE_STATEMENT(is_health_thread, db_meta, SQL_INSERT_HEALTH_LOG, &compiled_res, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) ae->alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &ae->config_hash_id, sizeof(ae->config_hash_id), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->name));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->chart));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->exec));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->recipient));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->units));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->chart_context));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, ae->chart_name));

    param = 0;
    rc = sqlite3_step_monitored(res);
    if (rc == SQLITE_ROW) {
        health_log_id = (size_t)sqlite3_column_int64(res, 0);
        if (sql_health_alarm_log_insert_detail(host, health_log_id, ae)) {
            sql_health_alarm_log_set_latest(host, health_log_id, ae);
            insert_alert_queue(
                host,
                health_log_id,
                (int64_t)ae->unique_id,
                (int64_t)ae->alarm_id,
                &ae->transition_id,
                ae->old_status,
                ae->new_status,
                ae->when);
        }
    } else
        error_report("HEALTH [%s]: Failed to execute SQL_INSERT_HEALTH_LOG, rc = %d", rrdhost_hostname(host), rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_RELEASE_STATEMENT(is_health_thread, res);
}

// The same entry can be saved by two threads at once: the metadata worker saves queued transitions while the
// health thread saves the entry it just notified. Both would see SAVED clear and insert the transition twice, so
// the SAVED decision and the insert or update it picks run under one lock. db_meta is a single connection that runs
// one statement at a time, so this costs no parallelism. Nothing under this lock takes a health-log, alert or chart
// lock.
static netdata_mutex_t health_log_save_mutex;

static void __attribute__((constructor)) health_log_save_mutex_init(void) {
    netdata_mutex_init(&health_log_save_mutex);
}

void sql_health_alarm_log_save(RRDHOST *host, ALARM_ENTRY *ae)
{
    if (!REQUIRE_HEALTH_DB_OPEN())
        return;

    netdata_mutex_lock(&health_log_save_mutex);

    if (atomic_flags_check(&ae->flags, HEALTH_ENTRY_FLAG_SAVED))
        sql_health_alarm_log_update(host, ae);
    else
        sql_health_alarm_log_insert(host, ae);

    netdata_mutex_unlock(&health_log_save_mutex);
}

/*
 *
 * Health related SQL queries
 * Cleans up the health_log_detail table on a non-claimed or claimed host
 *
 */

// An alert whose first transition is not saved yet has no latest transition (NULL), and a NULL in a NOT IN list
// would make it match nothing, stopping the cleanup of the whole host.
// No later transition updates a reminder (last_repeat): only the latest one is kept.
#define SQL_CLEANUP_HEALTH_LOG_DETAIL                                                                                  \
    "DELETE FROM health_log_detail WHERE health_log_id IN "                                                            \
    " (SELECT health_log_id FROM health_log WHERE host_id = @host_id) AND when_key < UNIXEPOCH() - @history "          \
    " AND (updated_by_id <> 0 OR last_repeat <> 0) AND transition_id NOT IN "                                                                \
    " (SELECT last_transition_id FROM health_log hl WHERE hl.host_id = @host_id AND hl.last_transition_id IS NOT NULL)"

void sql_health_alarm_log_cleanup(RRDHOST *host)
{
    // a child that did not connect yet since the start: stream.conf may keep its history for longer than netdata.conf says
    if (!host->health_log.health_log_retention_s)
        return;

    sqlite3_stmt *res = NULL;
    int rc;

    if (!PREPARE_STATEMENT(db_meta, SQL_CLEANUP_HEALTH_LOG_DETAIL, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)host->health_log.health_log_retention_s));

    param = 0;
    rc = sqlite3_step_monitored(res);
    if (unlikely(rc != SQLITE_DONE))
        error_report("Failed to cleanup health log detail table, rc = %d", rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    
    // After cleaning up SQLite entries, also clean up in-memory entries
    health_alarm_log_cleanup(host);
}

#define SQL_UPDATE_TRANSITION_IN_HEALTH_LOG                                                                            \
    "UPDATE health_log SET last_transition_id = @transition WHERE alarm_id = @alarm_id AND "                           \
    " last_transition_id = @prev_trans AND host_id = @host_id"

bool sql_update_transition_in_health_log(RRDHOST *host, uint32_t alarm_id, nd_uuid_t *transition_id, nd_uuid_t *last_transition)
{
    int rc = 0;
    sqlite3_stmt *res;

    if (!PREPARE_STATEMENT(db_meta, SQL_UPDATE_TRANSITION_IN_HEALTH_LOG, &res))
        return false;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, transition_id, sizeof(*transition_id), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, last_transition, sizeof(*last_transition), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));

    param = 0;
    rc = sqlite3_step_monitored(res);
    if (unlikely(rc != SQLITE_DONE))
        error_report("HEALTH [N/A]: Failed to execute SQL_INJECT_REMOVED_UPDATE_DETAIL, rc = %d", rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);

    return (param == 0 && rc == SQLITE_DONE);
}

#define SQL_SET_UPDATED_BY_IN_HEALTH_LOG_DETAIL                                                                        \
    "UPDATE health_log_detail SET flags = flags | @flag, updated_by_id = @updated_by WHERE"                            \
    " unique_id = @unique_id AND transition_id = @transition_id"

bool sql_set_updated_by_in_health_log_detail(uint32_t unique_id, uint32_t max_unique_id, nd_uuid_t *prev_transition_id)
{
    int rc = 0;
    sqlite3_stmt *res;

    if (!PREPARE_STATEMENT(db_meta, SQL_SET_UPDATED_BY_IN_HEALTH_LOG_DETAIL, &res))
        return false;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) HEALTH_ENTRY_FLAG_UPDATED));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) max_unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, prev_transition_id, sizeof(*prev_transition_id), SQLITE_STATIC));

    param = 0;
    rc = sqlite3_step_monitored(res);
    if (unlikely(rc != SQLITE_DONE))
        error_report("HEALTH [N/A]: Failed to execute SQL_INJECT_REMOVED_UPDATE_DETAIL, rc = %d", rc);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);

    return (param == 0 && rc == SQLITE_DONE);
}

#define SQL_INJECT_REMOVED                                                                                                      \
    "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, "  \
    "duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, " \
    "delay, new_value, old_value, last_repeat, transition_id, global_id, summary) "                                             \
    "SELECT health_log_id, @max_unique_id, @alarm_id, @alarm_event_id, 0, @unique_id, UNIXEPOCH(), 0, 0, flags, "               \
    " exec_run_timestamp, UNIXEPOCH(), info, exec_code, -2, "                                                                   \
    " new_status, delay, NULL, new_value, 0, @transition_id, NOW_USEC(0), summary FROM health_log_detail "                      \
    " WHERE unique_id = @unique_id AND transition_id = @last_transition_id RETURNING health_log_id, old_status"

static void sql_inject_removed_status(
    RRDHOST *host,
    uint32_t alarm_id,
    uint32_t alarm_event_id,
    uint32_t unique_id,
    uint32_t max_unique_id,
    nd_uuid_t *last_transition)
{
    if (!alarm_id || !alarm_event_id || !unique_id || !max_unique_id)
        return;

    sqlite3_stmt *res = NULL;

    if (!PREPARE_STATEMENT(db_meta, SQL_INJECT_REMOVED, &res))
        return;

    nd_uuid_t transition_id;
    uuid_generate_random(transition_id);

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) max_unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) alarm_event_id + 1));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &transition_id, sizeof(transition_id), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, last_transition, sizeof(*last_transition), SQLITE_STATIC));

    param = 0;
    time_t now = now_realtime_sec();
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        //update the old entry in health_log_detail
        sql_set_updated_by_in_health_log_detail(unique_id, max_unique_id, last_transition);
        //update the old entry in health_log
        sql_update_transition_in_health_log(host, alarm_id, &transition_id, last_transition);

        int64_t health_log_id = sqlite3_column_int64(res, 0);
        RRDCALC_STATUS old_status = (RRDCALC_STATUS)sqlite3_column_double(res, 1);
        insert_alert_queue(
            host,
            health_log_id,
            (int64_t)max_unique_id,
            (int64_t)alarm_id,
            &transition_id,
            old_status,
            RRDCALC_STATUS_REMOVED,
            now);
    }

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
}

#define SQL_SELECT_MAX_UNIQUE_ID                                                                                       \
    "SELECT MAX(hld.unique_id) FROM health_log_detail hld, health_log hl "                                             \
    "WHERE hl.host_id = @host_id AND hl.health_log_id = hld.health_log_id"

uint32_t sql_get_max_unique_id (RRDHOST *host)
{
    uint32_t max_unique_id = 0;

    sqlite3_stmt *res = NULL;

    if (!PREPARE_STATEMENT(db_meta, SQL_SELECT_MAX_UNIQUE_ID, &res))
        return 0;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));

    param = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW)
        max_unique_id = (uint32_t)sqlite3_column_int64(res, 0);

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    return max_unique_id;
}

#define SQL_SELECT_LAST_STATUSES                                                                                       \
     "SELECT hld.new_status, hld.unique_id, hld.alarm_id, hld.alarm_event_id, hld.transition_id FROM health_log hl, "  \
     "health_log_detail hld WHERE hl.host_id = @host_id AND hl.last_transition_id = hld.transition_id"                 \
     SQL_NOT_OF_ALERTS_D("hl")

void sql_check_removed_alerts_state(RRDHOST *host)
{
    sqlite3_stmt *res = NULL;
    nd_uuid_t transition_id;

    struct removed_alert_candidate {
        uint32_t unique_id;
        uint32_t alarm_id;
        uint32_t alarm_event_id;
        nd_uuid_t transition_id;
    } *candidates = NULL;
    size_t candidates_used = 0;
    size_t candidates_size = 0;

    if (!PREPARE_STATEMENT(db_meta, SQL_SELECT_LAST_STATUSES, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));

    param = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        const nd_uuid_t *transition_uuid = sqlite3_column_uuid_ptr(res, 4);

        RRDCALC_STATUS status = (RRDCALC_STATUS)sqlite3_column_int(res, 0);
        uint32_t unique_id = (uint32_t)sqlite3_column_int64(res, 1);
        uint32_t alarm_id = (uint32_t)sqlite3_column_int64(res, 2);
        uint32_t alarm_event_id = (uint32_t)sqlite3_column_int64(res, 3);

        if (unlikely(!transition_uuid)) {
            error_report("HEALTH [%s]: Got invalid transition id while checking removed alerts. Ignoring it.",
                         rrdhost_hostname(host));
            continue;
        }

        uuid_copy(transition_id, *transition_uuid);

        if (unlikely(status != RRDCALC_STATUS_REMOVED)) {
            if (unlikely(candidates_used == candidates_size)) {
                if (unlikely(candidates_size > SIZE_MAX / 2)) {
                    error_report("HEALTH [%s]: Too many removed alert candidates. Stopping removed alert check.",
                                 rrdhost_hostname(host));
                    break;
                }

                size_t new_size = candidates_size ? candidates_size * 2 : 16;
                if (unlikely(new_size > SIZE_MAX / sizeof(*candidates))) {
                    error_report("HEALTH [%s]: Too many removed alert candidates. Stopping removed alert check.",
                                 rrdhost_hostname(host));
                    break;
                }

                candidates = reallocz(candidates, new_size * sizeof(*candidates));
                candidates_size = new_size;
            }

            candidates[candidates_used].unique_id = unique_id;
            candidates[candidates_used].alarm_id = alarm_id;
            candidates[candidates_used].alarm_event_id = alarm_event_id;
            uuid_copy(candidates[candidates_used].transition_id, transition_id);
            candidates_used++;
        }
        if (!service_running(SERVICE_HEALTH))
            break;
    }
done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);

    if (candidates_used) {
        uint32_t max_unique_id = sql_get_max_unique_id(host);
        for (size_t i = 0; i < candidates_used; i++) {
            sql_inject_removed_status(
                host,
                candidates[i].alarm_id,
                candidates[i].alarm_event_id,
                candidates[i].unique_id,
                ++max_unique_id,
                &candidates[i].transition_id);
        }
    }

    freez(candidates);
}

#define SQL_DELETE_MISSING_CHART_ALERT                                                                                 \
    "DELETE FROM health_log WHERE host_id = @host_id AND chart NOT IN "                                                \
    "(SELECT type||'.'||id FROM chart WHERE host_id = @host_id)" SQL_NOT_OF_ALERTS_D("health_log")

static void sql_remove_alerts_from_deleted_charts(RRDHOST *host, nd_uuid_t *host_uuid)
{
    sqlite3_stmt *res = NULL;
    int ret;

    nd_uuid_t *actual_uuid = host ? &host->host_id.uuid : host_uuid;
    if (!actual_uuid)
        return;

    if (!PREPARE_STATEMENT(db_meta, SQL_DELETE_MISSING_CHART_ALERT, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, actual_uuid, sizeof(*actual_uuid), SQLITE_STATIC));

    param = 0;
    ret = sqlite3_step_monitored(res);
    if (ret != SQLITE_DONE)
        error_report("Failed to execute command to delete missing charts from health_log");

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
}

#define SQL_HEALTH_CHECK_ALL_HOSTS "SELECT host_id, hostname FROM host"

void sql_alert_cleanup(bool cli)
{
    UNUSED(cli);

    errno_clear();
    if (sql_init_meta_database(DB_CHECK_NONE, 0)) {
        netdata_log_error("Failed to open database");
        return;
    }
    netdata_log_info("Alert cleanup running ...");

    sqlite3_stmt *res = NULL;
    if (!PREPARE_STATEMENT(db_meta, SQL_HEALTH_CHECK_ALL_HOSTS, &res)) {
        netdata_log_error("Failed to check host alerts");
        return;
    }

    int rc;
    while ((rc = sqlite3_step_monitored(res)) == SQLITE_ROW) {
        nd_uuid_t host_uuid;
        if (!sqlite3_column_uuid_copy(res, 0, host_uuid)) {
            error_report("Alert cleanup: skipping host with invalid host_id");
            continue;
        }

        char guid[UUID_STR_LEN];
        uuid_unparse_lower(host_uuid, guid);

        const char *hostname = (const char *) sqlite3_column_text(res, 1);
        netdata_log_info("Checking host %s (%s)", guid, hostname ? hostname : "unknown");
        sql_remove_alerts_from_deleted_charts(NULL, &host_uuid);
    }

    SQLITE_FINALIZE(res);

    if (rc != SQLITE_DONE)
        netdata_log_error("Failed to check host alerts");
    else
        netdata_log_info("Alert cleanup done");
}
/* Health related SQL queries
   Load from the health log table
*/
#define SQL_LOAD_HEALTH_LOG                                                                                            \
    "SELECT hld.unique_id, hld.alarm_id, hld.alarm_event_id, hl.config_hash_id, hld.updated_by_id, "                   \
    "hld.updates_id, hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, "          \
    "hld.delay_up_to_timestamp, hl.name, hl.chart, hl.exec, hl.recipient, ah.source, hl.units, "                       \
    "hld.info, hld.exec_code, hld.new_status, hld.old_status, hld.delay, hld.new_value, hld.old_value, "               \
    "hld.last_repeat, ah.class, ah.component, ah.type, hl.chart_context, hld.transition_id, hld.global_id, "           \
    "hl.chart_name, hld.summary FROM health_log hl, alert_hash ah, health_log_detail hld "                             \
    "WHERE hl.config_hash_id = ah.hash_id and hl.host_id = @host_id and hl.last_transition_id = hld.transition_id"     \
    SQL_NOT_OF_ALERTS_D("hl")

void sql_health_alarm_log_load(RRDHOST *host)
{
    sqlite3_stmt *res = NULL;
    ssize_t errored = 0, loaded = 0;

    if (!REQUIRE_DB(db_meta))
        return;

    sql_check_removed_alerts_state(host);

    if (!PREPARE_STATEMENT(db_meta, SQL_LOAD_HEALTH_LOG, &res))
        return;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));

    param = 0;
    rw_spinlock_write_lock(&host->health_log.spinlock);

    while (service_running(SERVICE_HEALTH) && sqlite3_step_monitored(res) == SQLITE_ROW) {
        ALARM_ENTRY *ae = NULL;

        // check that we have valid ids
        uint32_t unique_id = (uint32_t) sqlite3_column_int64(res, 0);
        if(!unique_id) {
            error_report("HEALTH [%s]: Got invalid unique id. Ignoring it.", rrdhost_hostname(host));
            errored++;
            continue;
        }

        uint32_t alarm_id = (uint32_t) sqlite3_column_int64(res, 1);
        if(!alarm_id) {
            error_report("HEALTH [%s]: Got invalid alarm id. Ignoring it.", rrdhost_hostname(host));
            errored++;
            continue;
        }

        //need name and chart
        if (sqlite3_column_type(res, 12) == SQLITE_NULL) {
            error_report("HEALTH [%s]: Got null name field. Ignoring it.", rrdhost_hostname(host));
            errored++;
            continue;
        }

        if (sqlite3_column_type(res, 13) == SQLITE_NULL) {
            error_report("HEALTH [%s]: Got null chart field. Ignoring it.", rrdhost_hostname(host));
            errored++;
            continue;
        }

        // Check if we got last_repeat field
        time_t last_repeat = (time_t)sqlite3_column_int64(res, 25);

        if (sqlite3_column_type(res, 30) != SQLITE_NULL &&
            unlikely(!sqlite3_column_uuid_ptr(res, 30))) {
            error_report("HEALTH [%s]: Got invalid transition id. Ignoring entry.", rrdhost_hostname(host));
            errored++;
            continue;
        }

        ae = health_alarm_entry_create();

        ae->unique_id = unique_id;
        ae->alarm_id = alarm_id;

        if (sqlite3_column_type(res, 3) != SQLITE_NULL) {
            if (unlikely(!sqlite3_column_uuid_copy(res, 3, ae->config_hash_id))) {
                error_report("HEALTH [%s]: Got invalid config hash id. Ignoring entry.", rrdhost_hostname(host));
                errored++;
                health_alarm_entry_destroy(ae);
                continue;
            }
        }

        ae->alarm_event_id = (uint32_t) sqlite3_column_int64(res, 2);
        ae->updated_by_id = (uint32_t) sqlite3_column_int64(res, 4);
        ae->updates_id = (uint32_t) sqlite3_column_int64(res, 5);

        ae->when = (time_t) sqlite3_column_int64(res, 6);
        ae->duration = (time_t) sqlite3_column_int64(res, 7);
        ae->non_clear_duration = (time_t) sqlite3_column_int64(res, 8);

        ae->flags = (uint32_t) sqlite3_column_int64(res, 9);
        // no notification survives a restart, and only health_alarm_wait_for_execution() clears this flag: a
        // loaded entry keeping it would never be freed by the retention cleanup
        ae->flags &= ~HEALTH_ENTRY_FLAG_EXEC_IN_PROGRESS;
        ae->flags |= HEALTH_ENTRY_FLAG_SAVED;

        ae->exec_run_timestamp = (time_t) sqlite3_column_int64(res, 10);
        ae->delay_up_to_timestamp = (time_t) sqlite3_column_int64(res, 11);

        ae->name   = string_strdupz((char *) sqlite3_column_text(res, 12));
        ae->chart  = string_strdupz((char *) sqlite3_column_text(res, 13));

        ae->exec = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 14);
        ae->recipient = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 15);
        ae->source = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 16);
        ae->units = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 17);
        ae->info = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 18);

        ae->exec_code   = (int) sqlite3_column_int(res, 19);
        ae->new_status  = (RRDCALC_STATUS) sqlite3_column_int(res, 20);
        ae->old_status  = (RRDCALC_STATUS)sqlite3_column_int(res, 21);
        ae->delay       = (int) sqlite3_column_int(res, 22);

        ae->new_value   = (NETDATA_DOUBLE) sqlite3_column_double(res, 23);
        ae->old_value   = (NETDATA_DOUBLE) sqlite3_column_double(res, 24);

        ae->last_repeat = last_repeat;

        ae->classification = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 26);
        ae->component = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 27);
        ae->type = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 28);
        ae->chart_context = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 29);

        if (sqlite3_column_type(res, 30) != SQLITE_NULL) {
            bool copied = sqlite3_column_uuid_copy(res, 30, ae->transition_id);
            internal_fatal(!copied, "HEALTH [%s]: transition id validation invariant violated while loading health log.",
                           rrdhost_hostname(host));
        }

        if (sqlite3_column_type(res, 31) != SQLITE_NULL)
            ae->global_id = sqlite3_column_int64(res, 31);

        ae->chart_name = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 32);
        ae->summary = SQLITE3_COLUMN_STRINGDUP_OR_NULL(res, 33);

        char value_string[100 + 1];
        ae->old_value_string = string_strdupz(format_value_and_unit(value_string, 100, ae->old_value, ae_units(ae), -1));
        ae->new_value_string = string_strdupz(format_value_and_unit(value_string, 100, ae->new_value, ae_units(ae), -1));

        DOUBLE_LINKED_LIST_PREPEND_ITEM_UNSAFE(host->health_log.alarms, ae, prev, next);

        if(unlikely(ae->unique_id > host->health_max_unique_id))
            host->health_max_unique_id = ae->unique_id;

        // an Agent that did not know the alerts of alerts.d went on with their numbers
        if(unlikely(ae->alarm_id >= host->health_max_alarm_id && ae->alarm_id < ALERT_RULES_FIRST_NUMBER))
            host->health_max_alarm_id = ae->alarm_id;
        loaded++;
    }

    rw_spinlock_write_unlock(&host->health_log.spinlock);

    if (!host->health_max_unique_id)
        host->health_max_unique_id = get_uint32_id();
    if (!host->health_max_alarm_id)
        host->health_max_alarm_id = get_uint32_id();

    host->health_log.next_log_id = host->health_max_unique_id + 1;
    if (unlikely(!host->health_log.next_alarm_id || host->health_log.next_alarm_id <= host->health_max_alarm_id))
        host->health_log.next_alarm_id = host->health_max_alarm_id + 1;

    nd_log(NDLS_DAEMON, errored ? NDLP_WARNING : NDLP_DEBUG,
           "[%s]: Table health_log, loaded %zd alarm entries, errors in %zd entries.",
           rrdhost_hostname(host), loaded, errored);
           
    // Clean up old entries based on retention settings
    health_alarm_log_cleanup(host);
done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
}

/*
 * Store an alert config hash in the database
 */
#define SQL_STORE_ALERT_CONFIG_HASH                                                                                    \
    "INSERT OR REPLACE INTO alert_hash (hash_id, date_updated, alarm, template, "                                      \
    "on_key, class, component, type, lookup, every, units, calc, "                                                     \
    "green, red, warn, crit, exec, to_key, info, delay, options, repeat, host_labels, "                                \
    "p_db_lookup_dimensions, p_db_lookup_method, p_db_lookup_options, p_db_lookup_after, "                             \
    "p_db_lookup_before, p_update_every, source, chart_labels, summary, time_group_condition, "                        \
    "time_group_value, time_group_options, dims_group, data_source) "                                                                      \
    "VALUES (@hash_id,UNIXEPOCH(),@alarm,@template,"                                                                   \
    "@on_key,@class,@component,@type,@lookup,@every,@units,@calc,"                                                     \
    "@green,@red,@warn,@crit,@exec,@to_key,@info,@delay,@options,@repeat,@host_labels,"                                \
    "@p_db_lookup_dimensions,@p_db_lookup_method,@p_db_lookup_options,@p_db_lookup_after,"                             \
    "@p_db_lookup_before,@p_update_every,@source,@chart_labels,@summary, @time_group_condition, "                      \
    "@time_group_value, @time_group_options, @dims_group, @data_source)"

static int bind_text_or_null(sqlite3_stmt *res, int param, netdata_health_bytes_t text)
{
    if (!text.len)
        return sqlite3_bind_null(res, param);
    return sqlite3_bind_text(res, param, (const char *)text.data, (int)text.len, SQLITE_TRANSIENT);
}

// bound but not executed, so the unit test can run the same binds against a
// database of its own instead of the metadata thread's
static sqlite3_stmt *alert_config_bind(const netdata_health_definition_t *d)
{
    sqlite3_stmt *res = NULL;
    int param = 0;

    if (!PREPARE_STATEMENT(db_meta, SQL_STORE_ALERT_CONFIG_HASH, &res))
        return NULL;

    CLEAN_BUFFER *buf = buffer_create(128, NULL);
    CLEAN_CHAR_P *comparison = strndupz((const char *)d->comparison.data, d->comparison.len);
    CLEAN_CHAR_P *dimension_group = strndupz((const char *)d->dimension_group.data, d->dimension_group.len);
    CLEAN_CHAR_P *data_source = strndupz((const char *)d->data_source.data, d->data_source.len);
    const netdata_health_bytes_t none = { 0 };

    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, d->hash, sizeof(d->hash), SQLITE_TRANSIENT));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->is_template ? none : d->name));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->is_template ? d->name : none));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->on));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->class_));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->component));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->type));
    SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param)); // lookup
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, d->every));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->units));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->calculation.source));
    SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param)); // green
    SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param)); // red
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->warning.source));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->critical.source));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->exec));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->recipient));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->info));

    if (d->delay_up)
        buffer_sprintf(buf, "up %ds ", d->delay_up);

    if (d->delay_down)
        buffer_sprintf(buf, "down %ds ", d->delay_down);

    if (d->delay_multiplier)
        buffer_sprintf(buf, "multiplier %.1f ", d->delay_multiplier);

    if (d->delay_max)
        buffer_sprintf(buf, "max %ds", d->delay_max);

    // delay
    SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, buffer_tostring(buf), -1, SQLITE_TRANSIENT));

    if (d->no_clear_notification)
        SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, "no-clear-notification", -1, SQLITE_STATIC));
    else
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));

    char repeat[255];
    if (!d->has_own_repeat)
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
    else {
        snprintfz(repeat, sizeof(repeat) - 1, "warning %us critical %us", d->repeat_warning, d->repeat_critical);
        SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, repeat, -1, SQLITE_TRANSIENT));
    }

    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->host_labels));

    if (d->after) {
        SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->dimensions));
        SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->time_group));
        SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, (int) RRDR_OPTIONS_REMOVE_OVERLAPPING(d->options)));
        SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, d->after));
        SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, d->before));
    } else {
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
        SQLITE_BIND_FAIL(done, sqlite3_bind_null(res, ++param));
    }

    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, d->every));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->source));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->chart_labels));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->summary));

    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, alerts_group_condition2id(comparison)));
    SQLITE_BIND_FAIL(done, sqlite3_bind_double(res, ++param, d->operand));
    SQLITE_BIND_FAIL(done, bind_text_or_null(res, ++param, d->condition));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, alerts_dims_grouping2id(dimension_group)));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, alerts_data_sources2id(data_source)));

    return res;
done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    return NULL;
}

void sql_alert_store_config(const netdata_health_definition_t *d)
{
    sqlite3_stmt *stmt = alert_config_bind(d);

#ifdef NETDATA_HEALTH_TRACE
    // there is no metadata thread, and the log of a restart is loaded only for alerts that are stored here
    if(health_trace_enabled && stmt) {
        if(sqlite3_step(stmt) != SQLITE_DONE)
            error_report("HEALTH TRACE: cannot store an alert");
        SQLITE_FINALIZE(stmt);
        return;
    }
#endif

    metadata_execute_store_statement(stmt);
}

#define SQL_SELECT_HEALTH_LAST_EXECUTED_EVENT                                                                          \
    "SELECT hld.new_status FROM health_log hl, health_log_detail hld "                                                 \
    "WHERE hl.host_id = @host_id AND hl.alarm_id = @alarm_id AND hld.unique_id != @unique_id AND hld.flags & @flags "  \
    "AND hl.health_log_id = hld.health_log_id ORDER BY hld.unique_id DESC LIMIT 1"

int sql_health_get_last_executed_event(RRDHOST *host, ALARM_ENTRY *ae, RRDCALC_STATUS *last_executed_status)
{
    if (!REQUIRE_HEALTH_DB_OPEN())
        return -1;

    int ret = -1;
    static __thread sqlite3_stmt *compiled_res = NULL;
    sqlite3_stmt *res = NULL;

    if (!SQLITE_ACQUIRE_STATEMENT(is_health_thread, db_meta, SQL_SELECT_HEALTH_LAST_EXECUTED_EVENT, &compiled_res, &res))
        return ret;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) ae->alarm_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) ae->unique_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int(res, ++param, (uint32_t) HEALTH_ENTRY_FLAG_EXEC_RUN));

    param = 0;
    ret = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        *last_executed_status  = (RRDCALC_STATUS) sqlite3_column_int(res, 0);
        ret = 1;
    }

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_RELEASE_STATEMENT(is_health_thread, res);
    return ret;
}

#define SQL_SELECT_HEALTH_LOG                                                                                          \
     "SELECT hld.unique_id, hld.alarm_id, hld.alarm_event_id, hl.config_hash_id, hld.updated_by_id, hld.updates_id, "  \
     "hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, "                         \
     "hld.delay_up_to_timestamp, hl.name, hl.chart, hl.exec, hl.recipient, ah.source, "                                \
     "hl.units, hld.info, hld.exec_code, hld.new_status, hld.old_status, hld.delay, hld.new_value, hld.old_value, "    \
     "hld.last_repeat, ah.class, ah.component, ah.type, hl.chart_context, hld.transition_id, hld.summary "             \
     "FROM health_log hl, alert_hash ah, health_log_detail hld WHERE hl.config_hash_id = ah.hash_id and "              \
     "hl.health_log_id = hld.health_log_id and hl.host_id = @host_id AND hld.unique_id > @after "                      \
     SQL_NOT_OF_ALERTS_D("hl")

void sql_health_alarm_log2json(RRDHOST *host, BUFFER *wb, time_t after, const char *chart)
{
     unsigned int max = host->health_log.max;

     sqlite3_stmt *stmt_query;

     int rc;

     BUFFER *command = buffer_create(MAX_HEALTH_SQL_SIZE, NULL);
     buffer_sprintf(command, SQL_SELECT_HEALTH_LOG);

     if (chart)
        buffer_strcat(command, " AND hl.chart = @chart ");

     buffer_strcat(command, " ORDER BY hld.unique_id DESC LIMIT @limit");

     rc = PREPARE_STATEMENT(db_meta, buffer_tostring(command), &stmt_query);
     buffer_free(command);

     if (unlikely(!rc)) {
        error_report("Failed to prepare statement SQL_SELECT_HEALTH_LOG");
        return;
     }

     int param = 0;
     rc = sqlite3_bind_blob(stmt_query, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC);
     if (unlikely(rc != SQLITE_OK)) {
         error_report("Failed to bind host_id for SQL_SELECT_HEALTH_LOG.");
         goto finish;
     }

     rc = sqlite3_bind_int64(stmt_query, ++param, after);
     if (unlikely(rc != SQLITE_OK)) {
         error_report("Failed to bind after for SQL_SELECT_HEALTH_LOG.");
         goto finish;
     }

     if (chart) {
         rc = sqlite3_bind_text(stmt_query, ++param, chart, -1, SQLITE_STATIC);
         if (unlikely(rc != SQLITE_OK)) {
            error_report("Failed to bind after for SQL_SELECT_HEALTH_LOG.");
            goto finish;
         }
     }

     rc = sqlite3_bind_int64(stmt_query, ++param, max);
     if (unlikely(rc != SQLITE_OK)) {
         error_report("Failed to bind max lines for SQL_SELECT_HEALTH_LOG.");
         goto finish;
     }

     buffer_json_initialize(wb, "\"", "\"", 0, false, BUFFER_JSON_OPTIONS_DEFAULT);
     buffer_json_member_add_array(wb, NULL);

     while (sqlite3_step_monitored(stmt_query) == SQLITE_ROW) {
         char old_value_string[100 + 1];
         char new_value_string[100 + 1];

         char config_hash_id[UUID_STR_LEN];
         if (unlikely(!sqlite3_column_uuid_unparse_lower(stmt_query, 3, config_hash_id))) {
             error_report("HEALTH [%s]: Got invalid config hash id while exporting health log. Ignoring entry.",
                          rrdhost_hostname(host));
             continue;
         }

         char transition_id[UUID_STR_LEN] = {0};
         if (sqlite3_column_type(stmt_query, 30) != SQLITE_NULL &&
             unlikely(!sqlite3_column_uuid_unparse_lower(stmt_query, 30, transition_id))) {
             error_report("HEALTH [%s]: Got invalid transition id while exporting health log. Ignoring entry.",
                          rrdhost_hostname(host));
             continue;
         }

         char *edit_command = sqlite3_column_bytes(stmt_query, 16) > 0 ?
                                  health_edit_command_from_source((char *)sqlite3_column_text(stmt_query, 16)) :
                                  strdupz("UNKNOWN=0=UNKNOWN");

        buffer_json_add_array_item_object(wb); // this node

        buffer_json_member_add_string_or_empty(wb, "hostname",             rrdhost_hostname(host));
        {
            RRDHOST_TZ host_tz = rrdhost_tz_get(host);
            buffer_json_member_add_int64(wb, "utc_offset",           (int64_t)host_tz.utc_offset);
            buffer_json_member_add_string_or_empty(wb, "timezone",   host_tz.abbrev_timezone);
            rrdhost_tz_free(&host_tz);
        }
                  buffer_json_member_add_int64(wb, "unique_id",            (int64_t) sqlite3_column_int64(stmt_query, 0));
                  buffer_json_member_add_int64(wb, "alarm_id",             (int64_t) sqlite3_column_int64(stmt_query, 1));
                  buffer_json_member_add_int64(wb, "alarm_event_id",       (int64_t) sqlite3_column_int64(stmt_query, 2));
        buffer_json_member_add_string_or_empty(wb, "config_hash_id",       config_hash_id);
        buffer_json_member_add_string_or_empty(wb, "transition_id",        transition_id);
        buffer_json_member_add_string_or_empty(wb, "name",                 (const char *) sqlite3_column_text(stmt_query, 12));
        buffer_json_member_add_string_or_empty(wb, "chart",                (const char *) sqlite3_column_text(stmt_query, 13));
        buffer_json_member_add_string_or_empty(wb, "context",              (const char *) sqlite3_column_text(stmt_query, 29));
        buffer_json_member_add_string_or_empty(wb, "class",                sqlite3_column_text(stmt_query, 26) ? (const char *) sqlite3_column_text(stmt_query, 26) : (char *) "Unknown");
        buffer_json_member_add_string_or_empty(wb, "component",            sqlite3_column_text(stmt_query, 27) ? (const char *) sqlite3_column_text(stmt_query, 27) : (char *) "Unknown");
        buffer_json_member_add_string_or_empty(wb, "type",                 sqlite3_column_text(stmt_query, 28) ? (const char *) sqlite3_column_text(stmt_query, 28) : (char *) "Unknown");
                buffer_json_member_add_boolean(wb, "processed",            (sqlite3_column_int64(stmt_query, 9) & HEALTH_ENTRY_FLAG_PROCESSED));
                buffer_json_member_add_boolean(wb, "updated",              (sqlite3_column_int64(stmt_query, 9) & HEALTH_ENTRY_FLAG_UPDATED));
                  buffer_json_member_add_int64(wb, "exec_run",             (int64_t)sqlite3_column_int64(stmt_query, 10));
                buffer_json_member_add_boolean(wb, "exec_failed",          (sqlite3_column_int64(stmt_query, 9) & HEALTH_ENTRY_FLAG_EXEC_FAILED));
        buffer_json_member_add_string_or_empty(wb, "exec",                 sqlite3_column_text(stmt_query, 14) ? (const char *) sqlite3_column_text(stmt_query, 14) : string2str(host->health.default_exec));
        buffer_json_member_add_string_or_empty(wb, "recipient",            sqlite3_column_text(stmt_query, 15) ? (const char *) sqlite3_column_text(stmt_query, 15) : string2str(host->health.default_recipient));
                  buffer_json_member_add_int64(wb, "exec_code",            sqlite3_column_int(stmt_query, 19));
        buffer_json_member_add_string_or_empty(wb, "source",               sqlite3_column_text(stmt_query, 16) ? (const char *) sqlite3_column_text(stmt_query, 16) : (char *) "Unknown");
        buffer_json_member_add_string_or_empty(wb, "command",              edit_command);
        buffer_json_member_add_string_or_empty(wb, "units",                (const char *) sqlite3_column_text(stmt_query, 17));
                  buffer_json_member_add_int64(wb, "when",                 (int64_t)sqlite3_column_int64(stmt_query, 6));
                  buffer_json_member_add_int64(wb, "duration",             (int64_t)sqlite3_column_int64(stmt_query, 7));
                  buffer_json_member_add_int64(wb, "non_clear_duration",   (int64_t)sqlite3_column_int64(stmt_query, 8));
        buffer_json_member_add_string_or_empty(wb, "status",               rrdcalc_status2string(sqlite3_column_int(stmt_query, 20)));
        buffer_json_member_add_string_or_empty(wb, "old_status",           rrdcalc_status2string(sqlite3_column_int(stmt_query, 21)));
                  buffer_json_member_add_int64(wb, "delay",                sqlite3_column_int(stmt_query, 22));
                  buffer_json_member_add_int64(wb, "delay_up_to_timestamp",(int64_t)sqlite3_column_int64(stmt_query, 11));
                  buffer_json_member_add_int64(wb, "updated_by_id",        (unsigned int)sqlite3_column_int64(stmt_query, 4));
                  buffer_json_member_add_int64(wb, "updates_id",           (unsigned int)sqlite3_column_int64(stmt_query, 5));
        buffer_json_member_add_string_or_empty(wb, "value_string",         sqlite3_column_type(stmt_query, 23) == SQLITE_NULL ? "-" :
                                                                                      format_value_and_unit(new_value_string, 100, sqlite3_column_double(stmt_query, 23), (char *) sqlite3_column_text(stmt_query, 17), -1));
        buffer_json_member_add_string_or_empty(wb, "old_value_string",     sqlite3_column_type(stmt_query, 24) == SQLITE_NULL ? "-" :
                                                                                      format_value_and_unit(old_value_string, 100, sqlite3_column_double(stmt_query, 24), (char *) sqlite3_column_text(stmt_query, 17), -1));
                  buffer_json_member_add_int64(wb, "last_repeat",          (int64_t)sqlite3_column_int64(stmt_query, 25));
                buffer_json_member_add_boolean(wb, "silenced",             (sqlite3_column_int64(stmt_query, 9) & HEALTH_ENTRY_FLAG_SILENCED));
        buffer_json_member_add_string_or_empty(wb, "summary",              (const char *) sqlite3_column_text(stmt_query, 31));
        buffer_json_member_add_string_or_empty(wb, "info",                 (const char *) sqlite3_column_text(stmt_query, 18));
                buffer_json_member_add_boolean(wb, "no_clear_notification",(sqlite3_column_int64(stmt_query, 9) & HEALTH_ENTRY_FLAG_NO_CLEAR_NOTIFICATION));

        if (sqlite3_column_type(stmt_query, 23) == SQLITE_NULL)
            buffer_json_member_add_string(wb, "value", NULL);
        else
            buffer_json_member_add_double(wb, "value", sqlite3_column_double(stmt_query, 23));

        if (sqlite3_column_type(stmt_query, 24) == SQLITE_NULL)
            buffer_json_member_add_string(wb, "old_value", NULL);
        else
            buffer_json_member_add_double(wb, "old_value", sqlite3_column_double(stmt_query, 24));

        freez(edit_command);

        buffer_json_object_close(wb);
    }

    buffer_json_array_close(wb);
    buffer_json_finalize(wb);

finish:
    SQLITE_FINALIZE(stmt_query);
}

#define SQL_COPY_HEALTH_LOG(table) "INSERT OR IGNORE INTO health_log (host_id, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context) SELECT ?1, alarm_id, config_hash_id, name, chart, family, exec, recipient, units, chart_context from %s", table
#define SQL_COPY_HEALTH_LOG_DETAIL(table) "INSERT INTO health_log_detail (unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, host_id) SELECT unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, now_usec(1), ?1 from %s", table
#define SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID "update health_log_detail set transition_id = uuid_random() where transition_id is null"
#define SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID "update health_log_detail set health_log_id = (select health_log_id from health_log where host_id = ?1 and alarm_id = health_log_detail.alarm_id) where health_log_id is null and host_id = ?2"
#define SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID "update health_log set last_transition_id = (select transition_id from health_log_detail where health_log_id = health_log.health_log_id and alarm_id = health_log.alarm_id group by (alarm_id) having max(alarm_event_id)) where host_id = ?1"
int health_migrate_old_health_log_table(char *table) {
    if (!table)
        return 0;

    //table should contain guid. We need to
    //keep it in the new table along with it's data
    //health_log_XXXXXXXX_XXXX_XXXX_XXXX_XXXXXXXXXXXX
    if (strnlen(table, 46) != 46) {
        return 0;
    }

    char *uuid_from_table = strdupz(table + 11);
    nd_uuid_t uuid;
    if (uuid_parse_fix(uuid_from_table, uuid)) {
        freez(uuid_from_table);
        return 0;
    }
    freez(uuid_from_table);

    int rc;
    char command[MAX_HEALTH_SQL_SIZE + 1];
    sqlite3_stmt *res = NULL;
    snprintfz(command, sizeof(command) - 1, SQL_COPY_HEALTH_LOG(table));
    rc = sqlite3_prepare_v2(db_meta, command, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to copy health log, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_COPY_HEALTH_LOG, rc = %d", rc);
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //detail
    snprintfz(command, sizeof(command) - 1, SQL_COPY_HEALTH_LOG_DETAIL(table));
    rc = sqlite3_prepare_v2(db_meta, command, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to copy health log detail, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_COPY_HEALTH_LOG_DETAIL, rc = %d", rc);
        SQLITE_FINALIZE(res);
        return 0;
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //update transition ids
    rc = sqlite3_prepare_v2(db_meta, SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to update health log detail with transition ids, rc = %d", rc);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_UPDATE_HEALTH_LOG_DETAIL_TRANSITION_ID, rc = %d", rc);
        SQLITE_FINALIZE(res);
        return 0;
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //update health_log_id
    rc = sqlite3_prepare_v2(db_meta, SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to update health log detail with health log ids, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 2, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_UPDATE_HEALTH_LOG_DETAIL_HEALTH_LOG_ID, rc = %d", rc);
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    //update last transition id
    rc = sqlite3_prepare_v2(db_meta, SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to update health log  with last transition id, rc = %d", rc);
        return 0;
    }

    rc = sqlite3_bind_blob(res, 1, &uuid, sizeof(uuid), SQLITE_STATIC);
    if (unlikely(rc != SQLITE_OK)) {
        SQLITE_FINALIZE(res);
        return 0;
    }

    rc = execute_insert(res);
    if (unlikely(rc != SQLITE_DONE)) {
        error_report("Failed to execute SQL_UPDATE_HEALTH_LOG_LAST_TRANSITION_ID, rc = %d", rc);
    }
    SQLITE_FINALIZE(res);
    res = NULL;

    return 1;
}

#define SQL_GET_EVENT_ID                                                                                               \
    "SELECT MAX(alarm_event_id)+1 FROM health_log_detail WHERE health_log_id = @health_log_id AND alarm_id = @alarm_id"

static uint32_t get_next_alarm_event_id(uint64_t health_log_id, uint32_t alarm_id)
{
    sqlite3_stmt *res = NULL;
    uint32_t next_event_id = alarm_id;

    if (!PREPARE_STATEMENT(db_meta, SQL_GET_EVENT_ID, &res))
        return alarm_id;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) health_log_id));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64) alarm_id));

    param = 0;
    // MAX() is NULL when the alarm has no detail rows: keep the alarm_id fallback
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        if (sqlite3_column_type(res, 0) != SQLITE_NULL)
            next_event_id = (uint32_t)sqlite3_column_int64(res, 0);
    }

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    return next_event_id;
}

#define SQL_GET_ALARM_ID                                                                                               \
    "SELECT alarm_id, health_log_id FROM health_log WHERE host_id = @host_id AND chart = @chart AND name = @name"      \
    SQL_NOT_OF_ALERTS_D("health_log")

// unit tests only: called at the start of every lookup; NULL otherwise
void (*sql_get_alarm_id_test_hook)(RRDHOST *host) = NULL;

uint32_t sql_get_alarm_id(RRDHOST *host, STRING *chart, STRING *name, uint32_t *next_event_id)
{
    sqlite3_stmt *res = NULL;
    uint32_t alarm_id = 0;
    uint64_t health_log_id = 0;

    void (*test_hook)(RRDHOST *) = __atomic_load_n(&sql_get_alarm_id_test_hook, __ATOMIC_ACQUIRE);
    if (unlikely(test_hook))
        test_hook(host);

    if (!PREPARE_STATEMENT(db_meta, SQL_GET_ALARM_ID, &res))
        return alarm_id;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &host->host_id.uuid, sizeof(host->host_id.uuid), SQLITE_STATIC));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, chart));
    SQLITE_BIND_FAIL(done, SQLITE3_BIND_STRING_OR_NULL(res, ++param, name));

    param = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        alarm_id = (uint32_t)sqlite3_column_int64(res, 0);
        health_log_id = (uint64_t)sqlite3_column_int64(res, 1);
    }

    if (alarm_id)
        *next_event_id = get_next_alarm_event_id(health_log_id, alarm_id);
done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    return alarm_id;
}

#define SQL_GET_ALARM_ID_FROM_TRANSITION_ID                                                                            \
     "SELECT hld.alarm_id, hl.host_id, hl.chart_context FROM health_log_detail hld, health_log hl "                    \
     "WHERE hld.transition_id = @transition_id "                                                                       \
     "AND hld.health_log_id = hl.health_log_id" SQL_NOT_OF_ALERTS_D("hl")

bool sql_find_alert_transition(
    const char *transition,
    void (*cb)(const char *machine_guid, const char *context, time_t alert_id, void *data),
    void *data)
{
    sqlite3_stmt *res = NULL;

    char machine_guid[UUID_STR_LEN];

    nd_uuid_t transition_uuid;
    if (uuid_parse(transition, transition_uuid))
        return false;

    if (!PREPARE_STATEMENT(db_meta, SQL_GET_ALARM_ID_FROM_TRANSITION_ID, &res))
        return false;

    bool ok = false;

    int param = 0;
    SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &transition_uuid, sizeof(transition_uuid), SQLITE_STATIC));

    param = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        if (unlikely(!sqlite3_column_uuid_unparse_lower(res, 1, machine_guid))) {
            error_report("HEALTH: Got invalid machine guid while looking up alert transition. Ignoring it.");
            continue;
        }

        cb(machine_guid, (const char *) sqlite3_column_text(res, 2), sqlite3_column_int(res, 0), data);
        ok = true;
    }

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);
    return ok;
}

#define SQL_BUILD_ALERT_TRANSITION "CREATE TEMP TABLE IF NOT EXISTS v_%p (host_id blob)"

#define SQL_POPULATE_TEMP_ALERT_TRANSITION_TABLE "INSERT INTO v_%p (host_id) VALUES (@host_id)"

#define SQL_SEARCH_ALERT_TRANSITION_SELECT                                                                                    \
    "SELECT h.host_id, h.alarm_id, h.config_hash_id, h.name, h.chart, h.chart_name, h.family, h.recipient, h.units, h.exec, " \
    "h.chart_context,  d.when_key, d.duration, d.non_clear_duration, d.flags, d.delay_up_to_timestamp, "                      \
    "d.info, d.exec_code, d.new_status, d.old_status, d.delay, d.new_value, d.old_value, d.last_repeat, "                     \
    "d.transition_id, d.global_id, ah.class, ah.type, ah.component, d.exec_run_timestamp, d.summary"

#define SQL_SEARCH_ALERT_TRANSITION_COMMON_WHERE                                                                       \
    "h.config_hash_id = ah.hash_id AND h.health_log_id = d.health_log_id" SQL_NOT_OF_ALERTS_D("h")

#define SQL_SEARCH_ALERT_TRANSITION                                                                                    \
    SQL_SEARCH_ALERT_TRANSITION_SELECT                                                                                 \
        " FROM health_log h, health_log_detail d, v_%p t, alert_hash ah "                                              \
        " WHERE h.host_id = t.host_id AND " SQL_SEARCH_ALERT_TRANSITION_COMMON_WHERE                                   \
        " AND ( d.new_status > 2 OR d.old_status > 2 ) AND d.global_id BETWEEN @after AND @before "

#define SQL_SEARCH_ALERT_TRANSITION_DIRECT                                                                             \
    SQL_SEARCH_ALERT_TRANSITION_SELECT " FROM health_log h, health_log_detail d, alert_hash ah "                       \
                                       " WHERE " SQL_SEARCH_ALERT_TRANSITION_COMMON_WHERE                              \
                                       " AND transition_id = @transition "

void sql_alert_transitions(
    DICTIONARY *nodes,
    time_t after,
    time_t before,
    const char *context,
    const char *alert_name,
    const char *transition,
    void (*cb)(struct sql_alert_transition_data *, void *),
    void *data,
    bool debug __maybe_unused)
{
    nd_uuid_t transition_uuid;
    char sql[512];
    int rc;
    sqlite3_stmt *res = NULL;
    BUFFER *command = NULL;

    if (unlikely(!nodes))
        return;

    int param = 0;
    if (transition) {
        if (uuid_parse(transition, transition_uuid)) {
            error_report("Invalid transition given %s", transition);
            return;
        }

        if (!PREPARE_STATEMENT(db_meta, SQL_SEARCH_ALERT_TRANSITION_DIRECT, &res))
            goto done_only_drop;

        SQLITE_BIND_FAIL(done, sqlite3_bind_blob(res, ++param, &transition_uuid, sizeof(transition_uuid), SQLITE_STATIC));
        goto run_query;
    }

    snprintfz(sql, sizeof(sql) - 1, SQL_BUILD_ALERT_TRANSITION, nodes);
    rc = db_execute(db_meta, sql, NULL);
    if (rc)
        return;

    snprintfz(sql, sizeof(sql) - 1, SQL_POPULATE_TEMP_ALERT_TRANSITION_TABLE, nodes);

    // Prepare statement to add things
    rc = sqlite3_prepare_v2(db_meta, sql, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to INSERT into v_%p", nodes);
        goto done_only_drop;
    }

    void *t;
    dfe_start_read(nodes, t) {
        nd_uuid_t host_uuid;
        if (uuid_parse(t_dfe.name, host_uuid))
            continue;

        rc = sqlite3_bind_blob(res, 1, &host_uuid, sizeof(host_uuid), SQLITE_STATIC);
        if (unlikely(rc != SQLITE_OK))
            error_report("Failed to bind host_id parameter.");

        rc = sqlite3_step_monitored(res);
        if (rc != SQLITE_DONE)
            error_report("Error while populating temp table");

        SQLITE_RESET(res);
    }
    dfe_done(t);

    SQLITE_FINALIZE(res);

    command = buffer_create(MAX_HEALTH_SQL_SIZE, NULL);

    buffer_sprintf(command, SQL_SEARCH_ALERT_TRANSITION, nodes);

    if (context)
        buffer_sprintf(command, " AND h.chart_context = @context");

    if (alert_name)
        buffer_sprintf(command, " AND h.name = @alert_name");

    buffer_strcat(command, " ORDER BY d.global_id DESC");

    rc = sqlite3_prepare_v2(db_meta, buffer_tostring(command), -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement sql_alert_transitions");
        goto done_only_drop;
    }

    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)(after * USEC_PER_SEC)));
    SQLITE_BIND_FAIL(done, sqlite3_bind_int64(res, ++param, (sqlite3_int64)(before * USEC_PER_SEC)));

    if (context)
        SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, context, -1, SQLITE_STATIC));

    if (alert_name)
        SQLITE_BIND_FAIL(done, sqlite3_bind_text(res, ++param, alert_name, -1, SQLITE_STATIC));

run_query:;

    struct sql_alert_transition_data atd = {0 };
    nd_uuid_t host_id;
    nd_uuid_t config_hash_id;
    nd_uuid_t transition_id;
    size_t invalid_host_ids = 0;
    size_t invalid_config_hash_ids = 0;
    size_t invalid_transition_ids = 0;

    param = 0;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        if (unlikely(!sqlite3_column_uuid_copy(res, 0, host_id))) {
            invalid_host_ids++;
            continue;
        }

        atd.host_id = &host_id;
        atd.alarm_id = sqlite3_column_int64(res, 1);
        if (unlikely(!sqlite3_column_uuid_copy(res, 2, config_hash_id))) {
            invalid_config_hash_ids++;
            continue;
        }

        atd.config_hash_id = &config_hash_id;
        atd.alert_name = (const char *) sqlite3_column_text(res, 3);
        atd.chart = (const char *) sqlite3_column_text(res, 4);
        atd.chart_name = (const char *) sqlite3_column_text(res, 5);
        atd.family = (const char *) sqlite3_column_text(res, 6);
        atd.recipient = (const char *) sqlite3_column_text(res, 7);
        atd.units = (const char *) sqlite3_column_text(res, 8);
        atd.exec = (const char *) sqlite3_column_text(res, 9);
        atd.chart_context = (const char *) sqlite3_column_text(res, 10);
        atd.when_key = sqlite3_column_int64(res, 11);
        atd.duration = sqlite3_column_int64(res, 12);
        atd.non_clear_duration = sqlite3_column_int64(res, 13);
        atd.flags = sqlite3_column_int64(res, 14);
        atd.delay_up_to_timestamp = sqlite3_column_int64(res, 15);
        atd.info = (const char *) sqlite3_column_text(res, 16);
        atd.exec_code = sqlite3_column_int(res, 17);
        atd.new_status = sqlite3_column_int(res, 18);
        atd.old_status = sqlite3_column_int(res, 19);
        atd.delay = (int) sqlite3_column_int(res, 20);
        atd.new_value = (NETDATA_DOUBLE) sqlite3_column_double(res, 21);
        atd.old_value = (NETDATA_DOUBLE) sqlite3_column_double(res, 22);
        atd.last_repeat = sqlite3_column_int64(res, 23);
        if (unlikely(!sqlite3_column_uuid_copy(res, 24, transition_id))) {
            invalid_transition_ids++;
            continue;
        }

        atd.transition_id = &transition_id;
        atd.global_id = sqlite3_column_int64(res, 25);
        atd.classification = (const char *) sqlite3_column_text(res, 26);
        atd.type = (const char *) sqlite3_column_text(res, 27);
        atd.component = (const char *) sqlite3_column_text(res, 28);
        atd.exec_run_timestamp = sqlite3_column_int64(res, 29);
        atd.summary = (const char *) sqlite3_column_text(res, 30);

        cb(&atd, data);
    }

    if (unlikely(invalid_host_ids || invalid_config_hash_ids || invalid_transition_ids)) {
        error_report("HEALTH: Ignored invalid alert transition rows (host_id=%zu, config_hash_id=%zu, transition_id=%zu).",
                     invalid_host_ids, invalid_config_hash_ids, invalid_transition_ids);
    }

done:
    REPORT_BIND_FAIL(res, param);
    SQLITE_FINALIZE(res);

done_only_drop:
    if (likely(!transition)) {
        (void)snprintfz(sql, sizeof(sql) - 1, "DROP TABLE IF EXISTS v_%p", nodes);
        (void)db_execute(db_meta, sql, NULL);
        buffer_free(command);
    }
}

#define SQL_BUILD_CONFIG_TARGET_LIST "CREATE TEMP TABLE IF NOT EXISTS c_%p (hash_id blob)"

#define SQL_POPULATE_TEMP_CONFIG_TARGET_TABLE "INSERT INTO c_%p (hash_id) VALUES (@hash_id)"

#define SQL_SEARCH_CONFIG_LIST                                                                                         \
    "SELECT ah.hash_id, alarm, template, on_key, class, component, type, lookup, every, "                              \
    " units, calc, families, green, red, warn, crit, "                                                                 \
    " exec, to_key, info, delay, options, repeat, host_labels, p_db_lookup_dimensions, p_db_lookup_method, "           \
    " p_db_lookup_options, p_db_lookup_after, p_db_lookup_before, p_update_every, source, chart_labels, summary,  "    \
    " time_group_condition, time_group_value, time_group_options, dims_group, data_source "                            \
    " FROM alert_hash ah, c_%p t where ah.hash_id = t.hash_id" SQL_NOT_OF_ALERTS_D("ah")

int sql_get_alert_configuration(
    DICTIONARY *configs,
    void (*cb)(struct sql_alert_config_data *, void *),
    void *data,
    bool debug __maybe_unused)
{
    int added = -1;
    char sql[512];
    int rc;
    sqlite3_stmt *res = NULL;
    BUFFER *command = NULL;

    if (unlikely(!configs))
        return added;

    snprintfz(sql, sizeof(sql) - 1, SQL_BUILD_CONFIG_TARGET_LIST, configs);
    rc = db_execute(db_meta, sql, NULL);
    if (rc)
        return added;

    snprintfz(sql, sizeof(sql) - 1, SQL_POPULATE_TEMP_CONFIG_TARGET_TABLE, configs);

    // Prepare statement to add things
    rc = sqlite3_prepare_v2(db_meta, sql, -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement to INSERT into c_%p", configs);
        goto fail_only_drop;
    }

    void *t;
    dfe_start_read(configs, t) {
        nd_uuid_t hash_id;
        if (uuid_parse(t_dfe.name, hash_id))
            continue;

        rc = sqlite3_bind_blob(res, 1, &hash_id, sizeof(hash_id), SQLITE_STATIC);
        if (unlikely(rc != SQLITE_OK))
            error_report("Failed to bind host_id parameter.");

        rc = sqlite3_step_monitored(res);
        if (rc != SQLITE_DONE)
            error_report("Error while populating temp table");

        SQLITE_RESET(res);
    }
    dfe_done(t);

    SQLITE_FINALIZE(res);

    command = buffer_create(MAX_HEALTH_SQL_SIZE, NULL);

    buffer_sprintf(command, SQL_SEARCH_CONFIG_LIST, configs);

    rc = sqlite3_prepare_v2(db_meta, buffer_tostring(command), -1, &res, 0);
    if (unlikely(rc != SQLITE_OK)) {
        error_report("Failed to prepare statement sql_get_alert_configuration");
        goto fail_only_drop;
    }

    struct sql_alert_config_data acd = {0 };
    nd_uuid_t config_hash_id;
    size_t invalid_config_hash_ids = 0;

    added = 0;
    int param;
    while (sqlite3_step_monitored(res) == SQLITE_ROW) {
        param = 0;
        if (unlikely(!sqlite3_column_uuid_copy(res, param++, config_hash_id))) {
            invalid_config_hash_ids++;
            continue;
        }

        acd.config_hash_id = &config_hash_id;
        acd.name = (const char *) sqlite3_column_text(res, param++);
        acd.selectors.on_template = (const char *) sqlite3_column_text(res, param++);
        acd.selectors.on_key = (const char *) sqlite3_column_text(res, param++);
        acd.classification = (const char *) sqlite3_column_text(res, param++);
        acd.component = (const char *) sqlite3_column_text(res, param++);
        acd.type = (const char *) sqlite3_column_text(res, param++);
        acd.value.db.lookup = (const char *) sqlite3_column_text(res, param++);
        acd.value.every = (const char *) sqlite3_column_text(res, param++);
        acd.value.units = (const char *) sqlite3_column_text(res, param++);
        acd.value.calc = (const char *) sqlite3_column_text(res, param++);
        acd.selectors.families = (const char *) sqlite3_column_text(res, param++);
        acd.status.green = (const char *) sqlite3_column_text(res, param++);
        acd.status.red = (const char *) sqlite3_column_text(res, param++);
        acd.status.warn = (const char *) sqlite3_column_text(res, param++);
        acd.status.crit = (const char *) sqlite3_column_text(res, param++);
        acd.notification.exec = (const char *) sqlite3_column_text(res, param++);
        acd.notification.to_key = (const char *) sqlite3_column_text(res, param++);
        acd.info = (const char *) sqlite3_column_text(res, param++);
        acd.notification.delay = (const char *) sqlite3_column_text(res, param++);
        acd.notification.options = (const char *) sqlite3_column_text(res, param++);
        acd.notification.repeat = (const char *) sqlite3_column_text(res, param++);
        acd.selectors.host_labels = (const char *) sqlite3_column_text(res, param++);
        acd.value.db.dimensions = (const char *) sqlite3_column_text(res, param++);
        acd.value.db.method = (const char *) sqlite3_column_text(res, param++);
        acd.value.db.options = (uint32_t) sqlite3_column_int(res, param++);
        acd.value.db.after = (int32_t) sqlite3_column_int(res, param++);
        acd.value.db.before = (int32_t) sqlite3_column_int(res, param++);
        acd.value.update_every = (int32_t) sqlite3_column_int(res, param++);
        acd.source = (const char *) sqlite3_column_text(res, param++);
        acd.selectors.chart_labels = (const char *) sqlite3_column_text(res, param++);
        acd.summary = (const char *) sqlite3_column_text(res, param++);
        acd.value.db.time_group_condition =(int32_t) sqlite3_column_int(res, param++);
        // a condition that compares against a gap or the previous sample has
        // no numeric value and is stored NULL; sqlite3_column_double() would
        // turn that into a real 0 and the API would publish it as one
        acd.value.db.time_group_value =
            (sqlite3_column_type(res, param) == SQLITE_NULL) ? NAN : sqlite3_column_double(res, param);
        param++;
        acd.value.db.time_group_options = (const char *) sqlite3_column_text(res, param++);
        acd.value.db.dims_group = (int32_t) sqlite3_column_int(res, param++);
        acd.value.db.data_source = (int32_t) sqlite3_column_int(res, param++);

        cb(&acd, data);
        added++;
    }

    if (unlikely(invalid_config_hash_ids)) {
        error_report("HEALTH: Ignored %zu alert configuration rows with invalid config_hash_id.",
                     invalid_config_hash_ids);
    }

    SQLITE_FINALIZE(res);

fail_only_drop:
    (void)snprintfz(sql, sizeof(sql) - 1, "DROP TABLE IF EXISTS c_%p", configs);
    (void)db_execute(db_meta, sql, NULL);
    buffer_free(command);
    return added;
}

// ----------------------------------------------------------------------------
// unit test: an alert condition has to survive an upgrade

// the alert_hash of the release before the condition was stored as written.
// Kept verbatim rather than derived, so the test still describes the schema
// agents are actually upgrading FROM once sqlite_metadata.c moves on.
#define SQL_CREATE_ALERT_HASH_V18                                                                                      \
    "CREATE TABLE alert_hash(hash_id blob PRIMARY KEY, date_updated int, alarm text, template text, "                  \
    "on_key text, class text, component text, type text, os text, hosts text, lookup text, "                           \
    "every text, units text, calc text, families text, plugin text, module text, charts text, green text, "            \
    "red text, warn text, crit text, exec text, to_key text, info text, delay text, options text, "                    \
    "repeat text, host_labels text, p_db_lookup_dimensions text, p_db_lookup_method text, p_db_lookup_options int, "   \
    "p_db_lookup_after int, p_db_lookup_before int, p_update_every int, source text, chart_labels text, "              \
    "summary text, time_group_condition INT, time_group_value DOUBLE, dims_group INT, data_source INT)"

struct alert_config_readback {
    bool called;
    char options[128];
    int32_t condition;
    double value;
    const char *method;
};

static void alert_config_readback_cb(struct sql_alert_config_data *acd, void *data)
{
    struct alert_config_readback *rb = data;
    rb->called = true;
    rb->condition = acd->value.db.time_group_condition;
    rb->value = (double)acd->value.db.time_group_value;
    if(acd->value.db.time_group_options)
        strncpyz(rb->options, acd->value.db.time_group_options, sizeof(rb->options) - 1);
}

int sql_alert_config_unittest(void)
{
    sqlite3 *saved_db_meta = db_meta;
    int failed = 0;

    db_meta = NULL;
    if (sqlite3_open(":memory:", &db_meta) != SQLITE_OK) {
        fprintf(stderr, "FAILED [alert config persistence]: cannot open an in-memory database\n");
        if(db_meta)
            sqlite3_close(db_meta);
        db_meta = saved_db_meta;
        return 1;
    }

    fprintf(stderr, "\nStarting alert config persistence unit tests\n");
    fprintf(stderr, "===================================================\n\n");

    // an agent that has been running since before this release
    if (db_execute(db_meta, SQL_CREATE_ALERT_HASH_V18, NULL) ||
        db_execute(db_meta, "PRAGMA user_version = 18", NULL)) {
        fprintf(stderr, "FAILED [alert config persistence]: cannot build the pre-upgrade schema\n");
        failed++;
        goto cleanup;
    }

    if (perform_database_migration(db_meta, DB_METADATA_VERSION) != DB_METADATA_VERSION) {
        fprintf(stderr, "FAILED [upgrade migrates the alert_hash table]: migration did not reach version %d\n",
                DB_METADATA_VERSION);
        failed++;
        goto cleanup;
    }

    // store an alert whose condition only the expression can express
    #define TEXT(s) (netdata_health_bytes_t){ .data = (const uint8_t *)(s), .len = sizeof(s) - 1 }
    netdata_health_definition_t definition = {
        .name = TEXT("unittest"),
        .on = TEXT("chart"),
        .source = TEXT("unittest"),
        .recipient = TEXT("unittest"),
        .every = 1,
        .after = -86400,
        .time_group = TEXT("percentage-of-time"),
        .comparison = TEXT("="),
        // `==gap` compares against no number, so the legacy value stays unset -
        // which sqlite stores as NULL. Asserting a real 0 here would hide a
        // readback that turns the absence of a value into a value.
        .operand = NAN,
        .condition = TEXT("==gap"),
    };
    #undef TEXT
    nd_uuid_t hash_id;
    uuid_generate(hash_id);
    memcpy(definition.hash, hash_id, sizeof(definition.hash));

    sqlite3_stmt *res = alert_config_bind(&definition);
    if (!res || sqlite3_step_monitored(res) != SQLITE_DONE) {
        fprintf(stderr, "FAILED [a migrated database accepts an alert condition]: %s\n", sqlite3_errmsg(db_meta));
        failed++;
    }
    SQLITE_FINALIZE(res);

    // and read it back the way the alert configuration API does
    char uuid_str[UUID_STR_LEN];
    uuid_unparse_lower(hash_id, uuid_str);

    DICTIONARY *configs = dictionary_create(DICT_OPTION_SINGLE_THREADED | DICT_OPTION_DONT_OVERWRITE_VALUE);
    dictionary_set(configs, uuid_str, NULL, 0);

    struct alert_config_readback rb = { 0 };
    int added = sql_get_alert_configuration(configs, alert_config_readback_cb, &rb, false);

    if (added != 1 || !rb.called) {
        fprintf(stderr, "FAILED [the stored alert reads back]: %d rows returned\n", added);
        failed++;
    }
    else {
        if (strcmp(rb.options, "==gap") != 0) {
            fprintf(stderr, "FAILED [the condition reads back as written]: got '%s', want '==gap'\n", rb.options);
            failed++;
        }
        if (rb.condition != (int32_t)ALERT_LOOKUP_TIME_GROUP_CONDITION_EQUAL || !isnan(rb.value)) {
            fprintf(stderr, "FAILED [the legacy condition pair reads back]: condition=%d value=%f, want value unset\n",
                    rb.condition, rb.value);
            failed++;
        }
    }

    // a key that is not a UUID is skipped, after a valid one as well
    DICTIONARY *mixed = dictionary_create(DICT_OPTION_SINGLE_THREADED | DICT_OPTION_DONT_OVERWRITE_VALUE);
    dictionary_set(mixed, uuid_str, NULL, 0);
    dictionary_set(mixed, "zzz", NULL, 0);

    struct alert_config_readback rb_mixed = { 0 };
    added = sql_get_alert_configuration(mixed, alert_config_readback_cb, &rb_mixed, false);
    if (added != 1) {
        fprintf(stderr, "FAILED [a config hash ID that is not a UUID is skipped]: %d rows returned, want 1\n", added);
        failed++;
    }
    dictionary_destroy(mixed);

    dictionary_destroy(configs);

cleanup:
    fprintf(stderr, "\n===================================================\n");
    fprintf(stderr, "Alert config persistence tests: %s\n\n", failed ? "FAILED" : "passed");

    sql_close_database(db_meta, "META-UNITTEST");
    db_meta = saved_db_meta;
    return failed;
}
