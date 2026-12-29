// SPDX-License-Identifier: GPL-3.0-or-later

// What the tests of health that need the Agent want from C. The tests are in Rust: src/crates/netdata-health/src/agent_tests.rs and the
// files that are named below. All others are in tests/health-engine.

#include "health_internals.h"
#include "health-unittest.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_metadata.h"
#include "netdata-database.h"

#ifdef NETDATA_RUST_AGENT_TESTS

int health_unittest(void) {
    if(!localhost) {
        fprintf(stderr, "FAILED [health]: no localhost\n");
        return 1;
    }
    health_plugin_init();
    return (int)netdata_health_test_threads(localhost);
}

typedef void (*report_t)(nd_agent_bytes_t name, bool passed);

// src/crates/netdata-health/src/log/agent_tests.rs
void netdata_health_test_saves(RRDHOST *host, const uint8_t (*node)[16], report_t report);
// src/crates/netdata-health/src/cloud/agent_tests.rs
void netdata_health_test_cloud(
    RRDHOST *host, const uint8_t (*node)[16], RRDHOST *unknown, const uint8_t (*unknown_node)[16], report_t report);

static int failures = 0;

static void report(nd_agent_bytes_t name, bool passed) {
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
    netdata_database_trouble_t trouble;
    if(sql_init_meta_database(true, &trouble)) {
        RRDHOST *host = host_new(true), *unknown = host_new(false);
        netdata_health_test_saves(host, (const uint8_t (*)[16])&host->host_id.uuid, report);
        netdata_health_test_cloud(
            host, (const uint8_t (*)[16])&host->host_id.uuid, unknown, (const uint8_t (*)[16])&unknown->host_id.uuid, report);
        report(nd_bytes_of_text("no statement is left"), !sqlite3_next_stmt(db_meta, NULL));
        host_free(host);
        host_free(unknown);
    }
    else
        failures++;

    netdata_database_close_meta();
    sql_close_database(db_meta, "METADATA");
    db_meta = NULL;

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
