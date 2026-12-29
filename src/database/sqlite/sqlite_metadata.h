// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_SQLITE_METADATA_H
#define NETDATA_SQLITE_METADATA_H

#include "sqlite3.h"
#include "sqlite_functions.h"

extern sqlite3 *db_meta;

// To initialize and shutdown
void metadata_sync_init(void);
void metadata_sync_shutdown(void);

void metaqueue_delete_dimension_uuid(nd_uuid_t *uuid);
void metaqueue_store_claim_id(nd_uuid_t *host_uuid, nd_uuid_t *claim_uuid);
void metaqueue_ml_load_models(RRDDIM *rd);
bool metadata_queue_load_host_context();
void reset_host_context_load_flag();

int sql_metadata_cache_stats(int op);

void sql_update_node_id(nd_uuid_t *host_id, nd_uuid_t *node_id);
void sql_load_node_id(RRDHOST *host);

bool sql_set_host_label(nd_uuid_t *host_id, const char *label_key, const char *label_value);

// Rust gets netdata-meta.db ready, then the code here opens a connection of its own to it. in_memory: for tests, without a file.
// When this returns false, trouble says why.
struct netdata_database_trouble_t;
bool sql_init_meta_database(bool in_memory, struct netdata_database_trouble_t *trouble);

// Does the metadata thread take commands? Then it also saves the alert transitions that wait.
bool metadata_is_running(void);
// Wakes it for them.
void commit_alert_transitions(void);

//void metadata_sync_shutdown_background(void);
//void metadata_sync_shutdown_background_wait(void);
void metadata_queue_ctx_host_cleanup(nd_uuid_t *host_uuid, const char *context);
void metadata_schedule_ctx_cleanup_now(const nd_uuid_t *host_uuid, const char *context);
void store_host_info_and_metadata(RRDHOST *host);
size_t populate_metrics_from_database(void *mrg, void (*populate_cb)(void *mrg, Word_t section, nd_uuid_t *uuid));

// UNIT TEST
int metadata_unittest(void);

#ifdef NETDATA_RUST_AGENT_TESTS
// Saves what waits now, and returns when that is done.
void metadata_scan_for_scenario(void);
#endif
#endif //NETDATA_SQLITE_METADATA_H
