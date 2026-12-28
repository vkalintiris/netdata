// SPDX-License-Identifier: GPL-3.0-or-later

// The tests of health that need the Agent: those with more than one thread, and those in Rust that need its database.
// All others are in tests/health-engine.

#include "health_internals.h"
#include "health-configuration.h"
#include "health-unittest.h"
#include "database/sqlite/sqlite_functions.h"
#include "database/sqlite/sqlite_metadata.h"

#ifdef NETDATA_RUST_AGENT_TESTS

#define PROTOTYPES "health:alert:prototype"

static bool configure(const char *id, DYNCFG_CMDS cmd, const char *name, BUFFER *payload, int expected) {
    CLEAN_BUFFER *result = buffer_create(0, NULL);
    int code = dyncfg_health_cb(NULL, id, cmd, name, payload, NULL, NULL, result, HTTP_ACCESS_NONE, "unittest", NULL);
    if(code != expected)
        fprintf(stderr, "FAILED: the answer to a change of the alert '%s' is %d: %s\n", id, code, buffer_tostring(result));
    return code == expected;
}

static bool add_alert(const char *name, const char *chart) {
    CLEAN_BUFFER *payload = buffer_create(0, NULL);
    buffer_sprintf(
        payload,
        "{\"format_version\":1,\"rules\":[{\"enabled\":true,\"type\":\"instance\",\"config\":{"
        "\"match\":{\"on\":\"%s\",\"host_labels\":\"*\",\"instance_labels\":\"*\"},"
        "\"value\":{\"database_lookup\":{\"after\":-60,\"before\":0,\"time_group\":\"average\",\"dims_group\":\"sum\","
        "\"data_source\":\"samples\",\"options\":[],\"dimensions\":\"*\"},\"units\":\"\",\"update_every\":1},"
        "\"conditions\":{\"warning_condition\":\"$this > 80\",\"critical_condition\":\"\"},\"action\":{\"recipient\":\"\"}}}]}",
        chart);
    return configure(PROTOTYPES, DYNCFG_CMD_ADD, name, payload, DYNCFG_RESP_ACCEPTED);
}

static bool remove_alert(const char *name) {
    char id[256];
    snprintfz(id, sizeof(id), PROTOTYPES ":%s", name);
    return configure(id, DYNCFG_CMD_REMOVE, NULL, NULL, HTTP_RESP_OK);
}

static RRDSET *chart_new(const char *type, const char *id) {
    return rrdset_create_localhost(type, id, NULL, "family", "unittest.health", "title", "units", "unittest", NULL, 1, 1, RRDSET_TYPE_LINE);
}

// A new alert may need its number from the database. Who reads the alerts does not wait for that: it once stopped the Agent.
static struct {
    ND_THREAD *reader;
    size_t lookups;
    bool read_done;
    bool read_done_during_lookup;
} number_probe;

static void number_probe_reader(void *arg __maybe_unused) {
    health_counts(localhost);
    __atomic_store_n(&number_probe.read_done, true, __ATOMIC_RELEASE);
}

static void number_probe_hook(const char *sql) {
    if(!strstr(sql, "FROM health_log WHERE host_id = @host_id AND chart = @chart") || number_probe.lookups++)
        return;

    number_probe.reader = nd_thread_create("HLTEST_READ", NETDATA_THREAD_OPTION_DONT_LOG, number_probe_reader, NULL);
    if(!number_probe.reader)
        return;

    // a reader that is not blocked finishes at once; the limit only bounds a blocked one
    usec_t started = now_monotonic_usec();
    while(!__atomic_load_n(&number_probe.read_done, __ATOMIC_ACQUIRE) &&
          now_monotonic_usec() - started < 10 * USEC_PER_SEC)
        sleep_usec(USEC_PER_MS);

    number_probe.read_done_during_lookup = __atomic_load_n(&number_probe.read_done, __ATOMIC_ACQUIRE);
}

static bool test_reader_does_not_wait_for_database(void) {
    static const char *type = "unittest_health_number", *name = "unittest_health_number";

    // a chart that the log does not know, so the number is looked up
    char id[64], chart[256];
    snprintfz(id, sizeof(id), "c%"PRIu64, (uint64_t)now_realtime_usec());
    snprintfz(chart, sizeof(chart), "%s.%s", type, id);
    if(!add_alert(name, chart))
        return false;

    RRDSET *st = chart_new(type, id);
    memset(&number_probe, 0, sizeof(number_probe));
    __atomic_store_n(&health_sql_test_hook, number_probe_hook, __ATOMIC_RELEASE);
    netdata_health_test_attach(localhost->health_engine, localhost, st);
    __atomic_store_n(&health_sql_test_hook, NULL, __ATOMIC_RELEASE);

    // the alert is there by now, so the reader ends either way
    if(number_probe.reader)
        nd_thread_join(number_probe.reader);

    bool has_alert = health_chart_counts(st).other == 1;
    bool ok = number_probe.lookups == 1 && number_probe.reader && number_probe.read_done_during_lookup && has_alert;
    if(!ok)
        fprintf(stderr, "FAILED [number of an alert]: lookups %zu, reader started %d, it read meanwhile %d, has alert %d\n",
                number_probe.lookups, number_probe.reader != NULL, number_probe.read_done_during_lookup, has_alert);

    netdata_health_test_detach(localhost->health_engine, localhost, st);
    rrdset_is_obsolete___safe_from_collector_thread(st);
    return remove_alert(name) && ok;
}

// what the service thread does with an obsolete chart
static void sweep_chart(void *chart) {
    rrdset_free(chart);
    rrdset_index_collect_garbage(localhost);
}

// The evaluation may still use a chart that is deleted meanwhile, so this sweep of the service thread cannot free it. The next one does.
static bool test_chart_deleted_during_evaluation(void) {
    static const char *type = "unittest_health_deleted", *id = "chart", *chart = "unittest_health_deleted.chart";
    static const char *name = "unittest_health_deleted";
    if(!add_alert(name, chart))
        return false;

    rrdset_index_collect_garbage(localhost);
    size_t used = dictionary_referenced_items(localhost->rrdset_root_index);

    RRDSET *st = chart_new(type, id);
    // an edit of a rule can come while the node goes offline
    netdata_health_switch_host(localhost->health_engine, false);
    netdata_health_test_attach(localhost->health_engine, localhost, st);
    netdata_health_chart_counts_t counts = health_chart_counts(st);
    bool had_none_while_off = !counts.other;

    netdata_health_switch_host(localhost->health_engine, true);
    netdata_health_test_attach(localhost->health_engine, localhost, st);
    counts = health_chart_counts(st);
    bool had_alert = counts.other == 1;

    netdata_health_test_with_engine(localhost->health_engine, localhost, sweep_chart, st);
    bool is_deleted = !rrdset_find(localhost, chart, true);

    // the memory is there until the next collection
    counts = health_chart_counts(st);
    bool has_alert = counts.other || counts.clear || counts.warning || counts.critical;

    rrdset_index_collect_garbage(localhost);
    bool is_freed = !dictionary_pending_deletes(localhost->rrdset_root_index) &&
                    dictionary_referenced_items(localhost->rrdset_root_index) == used;

    bool ok = had_none_while_off && had_alert && is_deleted && !has_alert && is_freed;
    if(!ok)
        fprintf(stderr, "FAILED [deleted chart]: none while off %d, had alert %d, deleted %d, still has alert %d, freed %d\n",
                had_none_while_off, had_alert, is_deleted, has_alert, is_freed);
    return remove_alert(name) && ok;
}

// What others write while METASYNC stores charts stays, even if METASYNC's transaction fails.
static struct {
    ND_THREAD *writer;
    void *connection;
    bool is_written;
    bool ok;
} row_probe;

static bool run_sql(const char *sql, netdata_health_row_visitor_t visit, void *context) {
    return nd_health_sql(NULL, health_bytes_of(sql), 0, NULL, NULL, 0, visit, NULL, context) == NETDATA_HEALTH_SQL_END_DONE;
}

static void row_probe_writer(void *arg __maybe_unused) {
    netdata_health_bytes_t insert = health_bytes_of("INSERT INTO alert_hash (hash_id, alarm) VALUES (x'00', 'unittest_health_row')");
    row_probe.ok = nd_health_sql(row_probe.connection, insert, 0, NULL, NULL, 0, NULL, NULL, NULL) == NETDATA_HEALTH_SQL_END_DONE;
    __atomic_store_n(&row_probe.is_written, true, __ATOMIC_RELEASE);
}

static void row_probe_start(void (*writer)(void *)) {
    row_probe.writer = nd_thread_create("HLTEST_WRITE", NETDATA_THREAD_OPTION_DONT_LOG, writer, NULL);

    // one that does not wait for the transaction is done long before
    for(size_t i = 0; i < 200 && !__atomic_load_n(&row_probe.is_written, __ATOMIC_ACQUIRE); i++)
        sleep_usec(USEC_PER_MS);
}

static void row_probe_write(void) {
    row_probe_start(row_probe_writer);
}

static bool count_row(void *rows, const netdata_health_cell_t *cells __maybe_unused, size_t count __maybe_unused) {
    (*(size_t *)rows)++;
    return true;
}

// connection: NULL for the alerts of health.d; those of alerts.d name it when they write what Netdata Cloud gets
static bool test_row_stays_when_transaction_fails(void *connection) {
    memset(&row_probe, 0, sizeof(row_probe));
    row_probe.connection = connection;
    metadata_unittest_failed_transaction(row_probe_write);
    if(row_probe.writer)
        nd_thread_join(row_probe.writer);

    size_t rows = 0;
    bool ok = run_sql("SELECT 1 FROM alert_hash WHERE alarm = 'unittest_health_row'", count_row, &rows) && row_probe.ok && rows == 1;
    if(!ok)
        fprintf(stderr, "FAILED [row beside a transaction]: written %d, rows %zu\n", row_probe.ok, rows);
    return run_sql("DELETE FROM alert_hash WHERE alarm = 'unittest_health_row'", NULL, NULL) && ok;
}

static void label_probe_writer(void *arg __maybe_unused) {
    row_probe.ok = sql_set_host_label(&localhost->host_id.uuid, "unittest_health_label", "yes");
    __atomic_store_n(&row_probe.is_written, true, __ATOMIC_RELEASE);
}

static void label_probe_write(void) {
    row_probe_start(label_probe_writer);
}

static bool test_label_stays_when_transaction_fails(void) {
    memset(&row_probe, 0, sizeof(row_probe));
    metadata_unittest_failed_transaction(label_probe_write);
    if(row_probe.writer)
        nd_thread_join(row_probe.writer);

    size_t rows = 0;
    bool ok = run_sql("SELECT 1 FROM host_label WHERE label_key = 'unittest_health_label'", count_row, &rows) && row_probe.ok && rows == 1;
    if(!ok)
        fprintf(stderr, "FAILED [label of a node beside a transaction]: written %d, rows %zu\n", row_probe.ok, rows);
    return run_sql("DELETE FROM host_label WHERE label_key = 'unittest_health_label'", NULL, NULL) && ok;
}

static bool test_refused_commit(void) {
    RRDSET *st = chart_new("unittest", "refused_commit");
    rrddim_add(st, "a", NULL, 1, 1, RRD_ALGORITHM_ABSOLUTE);
    bool ok = metadata_unittest_refused_commit(st);

    size_t rows = 0;
    ok = run_sql("SELECT 1 FROM chart JOIN dimension USING (chart_id) WHERE chart.id = 'refused_commit' AND chart.type = 'unittest'", count_row, &rows) && ok && rows == 1;
    if(!ok)
        fprintf(stderr, "FAILED [refused COMMIT]: the chart is not stored again, rows %zu\n", rows);
    return ok;
}

int health_unittest(void) {
    if(!localhost) {
        fprintf(stderr, "FAILED [health]: no localhost\n");
        return 1;
    }
    health_plugin_init();
    // the other unit tests want no alerts
    netdata_health_switch_host(localhost->health_engine, true);

    int failed = !test_reader_does_not_wait_for_database();
    failed += !test_chart_deleted_during_evaluation();
    failed += !test_row_stays_when_transaction_fails(NULL);
    failed += !test_row_stays_when_transaction_fails(db_meta);
    failed += !test_label_stays_when_transaction_fails();
    failed += !test_refused_commit();
    if(!netdata_health_test_freeing()) {
        fprintf(stderr, "FAILED [freeing]: a chart was freed while somebody used it, given out after that, or its memory was kept\n");
        failed++;
    }

    netdata_health_switch_host(localhost->health_engine, false);
    fprintf(stderr, "Tests of health: %d of 7 failed\n", failed);
    return failed;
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
