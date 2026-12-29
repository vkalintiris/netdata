// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_METADATA_H
#define NETDATA_SQLITE_METADATA_H

#include "sqlite3.h"
#include "sqlite_functions.h"

// the schema version an agent migrates its metadata database to on startup
#define DB_METADATA_VERSION 20

extern sqlite3 *db_meta;

typedef enum event_log_type {
    EVENT_AGENT_START_TIME  = 1,
    EVENT_AGENT_SHUTDOWN_TIME,

    // terminator
    EVENT_AGENT_MAX,
} event_log_type_t;
void get_agent_event_time_median_init(void);

typedef enum db_check_action_type {
    DB_CHECK_NONE          = (1 << 0),
    DB_CHECK_RECLAIM_SPACE = (1 << 1),
    DB_CHECK_ANALYZE       = (1 << 2),
    DB_CHECK_CONT          = (1 << 3),
    DB_CHECK_RECOVER       = (1 << 4),
} db_check_action_type_t;

// To initialize and shutdown
void metadata_sync_init(void);
void metadata_sync_shutdown(void);

void metaqueue_delete_dimension_uuid(nd_uuid_t *uuid);
void metaqueue_store_claim_id(nd_uuid_t *host_uuid, nd_uuid_t *claim_uuid);
void metaqueue_ml_load_models(RRDDIM *rd);
void detect_machine_guid_change(nd_uuid_t *host_uuid);
bool metadata_queue_load_host_context();
void reset_host_context_load_flag();
void vacuum_database(sqlite3 *database, const char *db_alias, int threshold, int vacuum_pc, time_t *next_run);

int sql_metadata_cache_stats(int op);

void sql_update_node_id(nd_uuid_t *host_id, nd_uuid_t *node_id);
void sql_load_node_id(RRDHOST *host);

// Help build archived hosts in memory when agent starts
void sql_build_host_system_info(nd_uuid_t *host_id, struct rrdhost_system_info *system_info);
void invalidate_node_instances(nd_uuid_t *host_id, nd_uuid_t *claim_id);
RRDLABELS *sql_load_host_labels(nd_uuid_t *host_id);
bool sql_set_host_label(nd_uuid_t *host_id, const char *label_key, const char *label_value);

// Other connections can read the database while somebody writes: it is a file with a write-ahead log.
bool sql_metadata_has_readers(void);
// A connection that only reads, for one thread at a time, so that a long question does not make those wait who use db_meta. The caller
// closes it. NULL without readers or when it cannot be opened: then db_meta has to answer.
sqlite3 *sql_metadata_open_reader(void);

uint64_t sqlite_get_meta_space(void);
int sql_init_meta_database(db_check_action_type_t rebuild, int memory);
// *os_errno gets the OS errno for CANTOPEN/IOERR failures and 0 otherwise; on Windows it is always 0 because SQLite
// reports GetLastError() codes there
void sql_init_meta_failure_reason(char *dst, size_t dst_size, int *os_errno);

void cleanup_agent_event_log(void);
void add_agent_event(event_log_type_t event_id, int64_t value);
usec_t get_agent_event_time_median(event_log_type_t event_id);
// Does the metadata thread take commands? Then it also saves the alert transitions that wait.
bool metadata_is_running(void);
// Wakes it for them.
void commit_alert_transitions(void);

// METASYNC stores the charts of a host in a transaction. All threads share the connection, so what another one writes meanwhile is a
// part of it: a crash before its end, or a disk that is full at its end, takes that back. Between these two no such transaction is
// open. The wait is short: METASYNC looks after each chart whether somebody waits. A thread can do this again in between: a statement
// that returns rows can run others for them.
void metadata_write_apart_begin(void);
void metadata_write_apart_end(void);
// The same around one step of a statement that writes.
int metadata_step_apart(sqlite3_stmt *res);

//void metadata_sync_shutdown_background(void);
//void metadata_sync_shutdown_background_wait(void);
void metadata_queue_ctx_host_cleanup(nd_uuid_t *host_uuid, const char *context);
void metadata_schedule_ctx_cleanup_now(nd_uuid_t *host_uuid, const char *context);
void store_host_info_and_metadata(RRDHOST *host);
size_t populate_metrics_from_database(void *mrg, void (*populate_cb)(void *mrg, Word_t section, nd_uuid_t *uuid));

// UNIT TEST
int metadata_unittest(void);
// Those of the transaction with the charts, as a part of -W unittest. Returns how many failed.
int metadata_transaction_unittest(void);

// Calls `run` during a transaction of METASYNC that fails.
void metadata_unittest_failed_transaction(void (*run)(void *), void *context);

#ifdef NETDATA_RUST_AGENT_TESTS
// Saves what waits now, and returns when that is done.
void metadata_scan_for_scenario(void);
#endif
#endif //NETDATA_SQLITE_METADATA_H
