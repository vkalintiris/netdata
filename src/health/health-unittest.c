// SPDX-License-Identifier: GPL-3.0-or-later

// What the tests of health that need the Agent want from C. The tests are in Rust: src/crates/netdata-health/src/agent_tests.rs and the
// files that are named below. All others are in tests/health-engine.

#include "health_internals.h"
#include "health-unittest.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_metadata.h"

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

static bool count_row(void *rows, const nd_agent_cell_t *cells __maybe_unused, size_t count __maybe_unused) {
    ++*(size_t *)rows;
    return true;
}

// Of nd_agent_sql_run(). With an order, SQLite makes other plans for the numbers 0 and 1 than for others. So it compiles this one
// again when such a number is replaced, and when the values are cleared.
static void test_kept_statement(void) {
    nd_agent_bytes_t sql = nd_bytes_of_text(
        "SELECT COUNT(*) FROM (SELECT rowid FROM alert_queue WHERE host_id = ?1 ORDER BY rowid)");
    nd_agent_cell_t value = { .kind = ND_AGENT_CELL_KIND_NUMBER, .number = 5 };
    sqlite3_stmt *kept = NULL;
    size_t rows = 0;

    bool runs = true;
    for(size_t i = 0; i < 3; i++)
        runs = nd_agent_sql_run(db_meta, sql, &kept, false, &value, 1, count_row, &rows, NULL) == ND_AGENT_SQL_END_DONE && runs;
    report(nd_bytes_of_text("a kept statement runs again"), runs && rows == 3);
    report(nd_bytes_of_text("it is compiled once"), kept && sqlite3_stmt_status(kept, SQLITE_STMTSTATUS_REPREPARE, 0) == 0);

    bool fails = nd_agent_sql_run(db_meta, sql, &kept, false, NULL, 0, count_row, &rows, NULL) == ND_AGENT_SQL_END_FAILED;
    report(nd_bytes_of_text("it does not run with the values of the last time"), fails && rows == 3);
    nd_agent_sql_free(kept);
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
        test_kept_statement();
        report(nd_bytes_of_text("no statement is left"), !sqlite3_next_stmt(db_meta, NULL));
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
