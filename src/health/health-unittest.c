// SPDX-License-Identifier: GPL-3.0-or-later

// What the tests of health that need the Agent want from C. The tests are in Rust: src/crates/netdata-health/src/agent_tests.rs and the
// files that are named below. All others are in tests/health-engine.

#include "health_internals.h"
#include "health-unittest.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_metadata.h"

#ifdef NETDATA_RUST_AGENT_TESTS

RRDSET *nd_health_test_chart(netdata_health_bytes_t id) {
    CLEAN_CHAR_P *type = strndupz((const char *)id.data, id.len);
    char *name = strchr(type, '.');
    fatal_assert(name);
    *name++ = '\0';
    return rrdset_create_localhost(type, name, NULL, "family", "unittest.health", "title", "units", "unittest", NULL, 1, 1, RRDSET_TYPE_LINE);
}

void nd_health_test_delete_chart(RRDSET *chart) {
    rrdset_free(chart);
    rrdset_index_collect_garbage(localhost);
}

netdata_health_charts_t nd_health_test_charts(void) {
    rrdset_index_collect_garbage(localhost);
    return (netdata_health_charts_t){
        .used = dictionary_referenced_items(localhost->rrdset_root_index),
        .deleted = dictionary_pending_deletes(localhost->rrdset_root_index),
    };
}

void nd_health_test_failed_transaction(netdata_health_test_step_t run, void *context) {
    metadata_unittest_failed_transaction(run, context);
}

int health_unittest(void) {
    if(!localhost) {
        fprintf(stderr, "FAILED [health]: no localhost\n");
        return 1;
    }
    health_plugin_init();
    return (int)netdata_health_test_threads(localhost->health_engine, localhost, db_meta);
}

typedef void (*report_t)(netdata_health_bytes_t name, bool passed);

// src/crates/netdata-health/src/log/agent_tests.rs
void netdata_health_test_saves(RRDHOST *host, const uint8_t (*node)[16], report_t report);
// src/crates/netdata-health/src/cloud/agent_tests.rs
void netdata_health_test_cloud(
    RRDHOST *host, const uint8_t (*node)[16], RRDHOST *unknown, const uint8_t (*unknown_node)[16], report_t report);

static int failures = 0;

static void report(netdata_health_bytes_t name, bool passed) {
    if(!passed)
        failures++;
    netdata_log_info("ALERT QUEUE TEST %s: %.*s", passed ? "ok" : "FAILED", (int)name.len, (const char *)name.data);
}

static RRDHOST *host_new(bool is_in_cloud) {
    RRDHOST *host = callocz(1, sizeof(*host));
    uuid_generate(host->host_id.uuid);
    if(is_in_cloud) {
        uuid_generate(host->node_id.uuid);
        // as when the node got another id from its parent
        host->aclk_host_config = callocz(1, sizeof(*host->aclk_host_config));
        strncpyz(host->aclk_host_config->node_id, "the old one", sizeof(host->aclk_host_config->node_id) - 1);
    }
    return host;
}

static void host_free(RRDHOST *host) {
    freez(host->aclk_host_config);
    freez(host);
}

int health_cloud_unittest(void) {
    if(sqlite_library_init())
        return 1;

    // in memory, so the tests can change all rows
    if(sql_init_meta_database(DB_CHECK_NONE, 1) == SQLITE_OK) {
        RRDHOST *host = host_new(true), *unknown = host_new(false);
        netdata_health_test_saves(host, (const uint8_t (*)[16])&host->host_id.uuid, report);
        netdata_health_test_cloud(
            host, (const uint8_t (*)[16])&host->host_id.uuid, unknown, (const uint8_t (*)[16])&unknown->host_id.uuid, report);
        static const char name[] = "no statement is left";
        report((netdata_health_bytes_t){ .data = (const uint8_t *)name, .len = sizeof(name) - 1 }, !sqlite3_next_stmt(db_meta, NULL));
        host_free(host);
        host_free(unknown);
    }
    else
        failures++;

    sql_close_database(db_meta, "METADATA");
    db_meta = NULL;
    sqlite_library_shutdown();

    netdata_log_info("ALERT QUEUE TEST: %d failure(s)", failures);
    return failures ? 1 : 0;
}

#else

int health_unittest(void) {
    fprintf(stderr, "This build has no tests of health.\n");
    return 1;
}

int health_cloud_unittest(void) {
    fprintf(stderr, "This build has no tests of health.\n");
    return 1;
}

#endif
