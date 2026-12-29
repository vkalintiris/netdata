// SPDX-License-Identifier: GPL-3.0-or-later

#include "api.h"
#include "body.h"
#include "operations.h"
#include "database/contexts/rrdcontext-stored-test.h"
#include "database/sqlite/sqlite_metadata.h"

typedef struct {
    const char *guid;
    int errors;
} OWNER_CHECK;

// A second load of the same host, in the middle of the first, does nothing.
static void load_again(void *data) {
    OWNER_CHECK *check = data;
    rrd_rdlock();
    RRDHOST *host = rrdhost_find_by_guid(check->guid);
    check->errors += !host || __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_LOADING;
    if(host) {
        bool writable = rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock);
        check->errors += writable;
        if(writable) rw_spinlock_write_unlock(&host->metadata_lifetime_lock);
        unsigned before = stored_test_reads(STORED_CONTEXTS);
        rrdhost_load_rrdcontext_data(host, false);
        check->errors += stored_test_reads(STORED_CONTEXTS) != before ||
            __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_LOADING;
    }
    rrd_rdunlock();
}

static void store_context(nd_uuid_t host, const char *id) {
    stored_test_add_context(host, (netdata_database_context_t){
        .id = nd_bytes_of_text(id), .version = 1, .title = nd_bytes_of_text("load"), .chart_type = nd_bytes_of_text("line"),
        .units = nd_bytes_of_text("KiB"), .family = nd_bytes_of_text("fixture"), .priority = 1});
}

// `number` makes the UUIDs of the chart and of its dimension.
static void store_chart(nd_uuid_t host, uint8_t number, const char *id, const char *name, const char *context) {
    netdata_database_chart_t chart = {
        .uuid = {0x10, [6] = 0x40, [8] = 0x80, [15] = number}, .id = nd_bytes_of_text(id), .name = nd_bytes_of_text(name),
        .context = nd_bytes_of_text(context), .title = nd_bytes_of_text("load"), .units = nd_bytes_of_text("KiB"),
        .family = nd_bytes_of_text("fixture"), .priority = 1, .update_every = 1};
    stored_test_add_chart(host, chart);
    stored_test_add_dimension(chart.uuid, (netdata_database_dimension_t){
        .uuid = {0x20, [6] = 0x40, [8] = 0x80, [15] = number}, .id = nd_bytes_of_text(name), .name = nd_bytes_of_text(name)});
}

static void store_host(nd_uuid_t host) {
    stored_test_reset();
    store_context(host, "fixture.a");
    store_context(host, "fixture.b");
    store_chart(host, 1, "load.a", "a", "fixture.a");
    store_chart(host, 2, "load.b", "b", "fixture.b");
}

static int unavailable_response(RRDHOST *host, bool metadata, bool zero_limit) {
    size_t memory = 0;
    struct web_client *client = web_client_create(&memory);
    client->mode = HTTP_REQUEST_MODE_GET;
    client->promql_scoped = true;
    memcpy(client->promql_host_guid, host->machine_guid, sizeof(client->promql_host_guid));
    buffer_strcat(client->url_as_received, metadata ? (zero_limit ? "/api/v1/metadata?limit=0" : "/api/v1/metadata") : "/api/v1/labels?match[]=fixture_a");
    int errors = (metadata ? api_v1_promql_metadata(host, client, NULL) : api_v1_promql_labels(host, client, NULL)) != 500;
    PROMQL_BODY *body = client->response.promql_body;
    char text[1024];
    size_t length = promql_body_length(body);
    if(body && length < sizeof(text)) {
        memcpy(text, promql_body_bytes(body), length);
        text[length] = 0;
        errors += !strstr(text, "initial host metadata load is unavailable");
    }
    else errors++;
    web_client_free(client);
    errors += memory != 0 || promql_operations_active();
    return errors;
}

static int unavailable_discovery(RRDHOST *host) {
    return unavailable_response(host, false, false) + unavailable_response(host, true, false) +
        unavailable_response(host, true, true);
}

static int host_case(unsigned number, const char *name, STORED_TABLE table, bool prepare, bool owner) {
    char guid[UUID_STR_LEN];
    snprintf(guid, sizeof(guid), "7030f515-956f-49d2-9c86-%012u", number);
    nd_uuid_t uuid;
    int errors = uuid_parse(guid, uuid) != 0;
    store_host(uuid);
    OWNER_CHECK check = {.guid = guid};
    if(owner) stored_test_call(table, 0, load_again, &check);
    else if(prepare) stored_test_refuse(table);
    else stored_test_fail_after(table, 1);
    RRDHOST *host = errors ? NULL : rrdhost_find_or_create("load-fixture", "load-fixture", guid,
        "linux", "UTC", "UTC", 0, "fixture", "fixture", 1, default_rrd_history_entries, RRD_DB_MODE_DBENGINE,
        false, NULL, NULL, NULL, false, 0, 0, NULL, false);
    if(host) {
        // The removal below needs a host that nobody holds.
        rrdhost_pin_release(host);
        unsigned reads = stored_test_reads(table);
        DICTIONARY *contexts = host->rrdctx.contexts;
        RRD_CONTEXT_LOAD_STATE expected = owner ? RRD_CONTEXT_LOAD_COMPLETE : RRD_CONTEXT_LOAD_UNAVAILABLE;
        errors += __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != expected;
        rrdhost_load_rrdcontext_data(host, false);
        errors += stored_test_reads(table) != reads || host->rrdctx.contexts != contexts ||
            __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != expected;
        if(!owner) errors += unavailable_discovery(host);
        errors += stored_test_rows(table) != (owner ? 2 : prepare ? 0 : 1);
    }
    else errors++;
    errors += check.errors;
    if(host) {
        bool writable = rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock);
        if(writable) rrdhost_free___consume_metadata_lifetime_writelock(host);
        else errors++;
        rrd_rdlock(); errors += rrdhost_find_by_guid(guid) != NULL; rrd_rdunlock();
    }
    printf("{\"host_readiness_case\":\"%s-%s\",\"errors\":%d,\"statements\":%u,\"rows\":%u}\n",
        name, owner ? "owner" : prepare ? "prepare" : "step", errors, stored_test_reads(table), stored_test_rows(table));
    fflush(stdout);
    return errors;
}

typedef struct {
    pthread_mutex_t lock;
    uint64_t id;
    bool done;
    int expected, errors;
} METADATA_WAITER;

typedef struct {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    RRDHOST *host;
    bool entered, resume;
    int errors;
} METADATA_LOADER;

static void waiter_operation(void *data, uint64_t id) {
    METADATA_WAITER *waiter = data;
    pthread_mutex_lock(&waiter->lock);
    if(id) waiter->id = id;
    pthread_mutex_unlock(&waiter->lock);
}

static void metadata_waiter(void *data) {
    METADATA_WAITER *waiter = data;
    size_t memory = 0;
    struct web_client *client = web_client_create(&memory);
    client->mode = HTTP_REQUEST_MODE_GET;
    now_monotonic_high_precision_timeval(&client->timings.tv_in);
    client->timings.timeout_ut = 30 * USEC_PER_SEC;
    client->promql_operation_hook = waiter_operation;
    client->promql_operation_hook_data = waiter;
    buffer_strcat(client->url_as_received, "/api/v1/labels?match[]=fixture_a");
    int errors = api_v1_promql_labels(localhost, client, NULL) != waiter->expected;
    PROMQL_BODY *body = client->response.promql_body;
    char text[1024];
    size_t length = promql_body_length(body);
    if(body && length < sizeof(text)) {
        memcpy(text, promql_body_bytes(body), length);
        text[length] = 0;
        errors += waiter->expected == 499 ? !strstr(text, "\"errorType\":\"canceled\"") :
            waiter->expected == 200 ? strcmp(text, "{\"status\":\"success\",\"data\":[]}") != 0 :
            !strstr(text, "initial host metadata load is unavailable");
    }
    else errors++;
    web_client_free(client);
    errors += memory != 0;
    pthread_mutex_lock(&waiter->lock);
    waiter->errors = errors;
    waiter->done = true;
    pthread_mutex_unlock(&waiter->lock);
}

static void loader_gate(void *data) {
    METADATA_LOADER *loader = data;
    pthread_mutex_lock(&loader->lock);
    loader->entered = true;
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline); deadline.tv_sec += 30;
    while(!loader->resume) {
        if(pthread_cond_timedwait(&loader->changed, &loader->lock, &deadline)) { loader->errors++; break; }
    }
    pthread_mutex_unlock(&loader->lock);
}

static void metadata_loader(void *data) {
    METADATA_LOADER *loader = data;
    rrdhost_load_rrdcontext_data(loader->host, false);
}

static void loader_resume(METADATA_LOADER *loader) {
    pthread_mutex_lock(&loader->lock);
    loader->resume = true;
    pthread_cond_broadcast(&loader->changed);
    pthread_mutex_unlock(&loader->lock);
}

static int only_fixture_pending(RRDHOST *fixture) {
    int errors = 0;
    RRDHOST *host;
    rrd_rdlock();
    dfe_start_reentrant(rrdhost_root_index, host) {
        errors += host != fixture && rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD);
    }
    dfe_done(host);
    rrd_rdunlock();
    return errors;
}

static int waiter_case(const char *name, RRDHOST *host, RRDHOST_ACQUIRED *item,
                        size_t baseline, int expected, bool reset, METADATA_LOADER *loader) {
    METADATA_WAITER waiter = {.lock = PTHREAD_MUTEX_INITIALIZER, .expected = expected};
    ND_THREAD *thread = nd_thread_create("PROMQL_META_WAIT", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, metadata_waiter, &waiter);
    int errors = !thread;
    uint64_t id = 0;
    bool acquired = false;
    usec_t until = now_monotonic_usec() + 5 * USEC_PER_SEC;
    while(thread && now_monotonic_usec() < until) {
        pthread_mutex_lock(&waiter.lock);
        id = waiter.id;
        bool done = waiter.done;
        pthread_mutex_unlock(&waiter.lock);
        acquired = dictionary_acquired_item_references((const DICTIONARY_ITEM *)item) > baseline;
        if((id && acquired) || done) break;
        sleep_usec(1000);
    }
    errors += !id || !acquired;
    if(expected == 499 || errors) promql_operations_cancel_id(id);
    if(reset) {
        errors += only_fixture_pending(host);
        reset_host_context_load_flag();
        errors += rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD);
        errors += __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) !=
            (loader ? RRD_CONTEXT_LOAD_LOADING : RRD_CONTEXT_LOAD_UNAVAILABLE);
    }
    if(loader) loader_resume(loader);
    if(thread) errors += nd_thread_join(thread) != 0;
    errors += waiter.errors || !waiter.done || promql_operations_active() ||
        dictionary_acquired_item_references((const DICTIONARY_ITEM *)item) != baseline;
    pthread_mutex_destroy(&waiter.lock);
    printf("{\"host_readiness_case\":\"%s\",\"errors\":%d,\"acquired\":%s}\n", name, errors, acquired ? "true" : "false");
    fflush(stdout);
    return errors;
}

static int pending_metadata_case(bool reset_only) {
    const char *guid = reset_only ? "7030f515-956f-49d2-9c86-000000000009" : "7030f515-956f-49d2-9c86-000000000008";
    nd_uuid_t uuid;
    int errors = uuid_parse(guid, uuid) != 0;
    store_host(uuid);
    RRDHOST *host = errors ? NULL : rrdhost_find_or_create("wait-fixture", "wait-fixture", guid,
        "linux", "UTC", "UTC", 0, "fixture", "fixture", 1, default_rrd_history_entries, RRD_DB_MODE_DBENGINE,
        false, NULL, NULL, NULL, false, 0, 0, NULL, true);
    if(!host) return errors + 1;
    errors += __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_UNLOADED || host->rrdctx.contexts != NULL;
    rrd_rdlock();
    RRDHOST_ACQUIRED *item = rrdhost_find_and_acquire(guid);
    rrd_rdunlock();
    if(item) {
        size_t baseline = dictionary_acquired_item_references((const DICTIONARY_ITEM *)item);
        if(reset_only) errors += waiter_case("unloaded-reset", host, item, baseline, 500, true, NULL);
        else {
            errors += waiter_case("unloaded-cancel", host, item, baseline, 499, false, NULL);
            errors += __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_UNLOADED;
            METADATA_LOADER loader = {.lock = PTHREAD_MUTEX_INITIALIZER, .changed = PTHREAD_COND_INITIALIZER, .host = host};
            stored_test_call(STORED_CONTEXTS, 0, loader_gate, &loader);
            ND_THREAD *thread = nd_thread_create("PROMQL_META_LOAD", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, metadata_loader, &loader);
            usec_t until = now_monotonic_usec() + 5 * USEC_PER_SEC;
            bool entered = false;
            while(thread && now_monotonic_usec() < until) {
                pthread_mutex_lock(&loader.lock); entered = loader.entered; pthread_mutex_unlock(&loader.lock);
                if(entered) break;
                sleep_usec(1000);
            }
            errors += !thread || !entered;
            if(thread && entered) {
                errors += __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_LOADING;
                errors += waiter_case("loading-cancel", host, item, baseline, 499, false, NULL);
                errors += __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_LOADING;
                errors += waiter_case("loading-complete", host, item, baseline, 200, true, &loader);
            }
            loader_resume(&loader);
            if(thread) errors += nd_thread_join(thread) != 0;
            errors += loader.errors || stored_test_reads(STORED_CONTEXTS) != 1 ||
                __atomic_load_n(&host->rrdctx.initial_load, __ATOMIC_ACQUIRE) != RRD_CONTEXT_LOAD_COMPLETE;
            pthread_cond_destroy(&loader.changed); pthread_mutex_destroy(&loader.lock);
        }
        rrdhost_acquired_release(item);
    }
    else errors++;
    rrdhost_pin_release(host);
    bool writable = rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock);
    if(writable) rrdhost_free___consume_metadata_lifetime_writelock(host);
    else errors++;
    rrd_rdlock(); errors += rrdhost_find_by_guid(guid) != NULL; rrd_rdunlock();
    return errors;
}

int promql_host_readiness_fixture(void) {
    static const char *const names[] = {
        [STORED_CONTEXTS] = "context", [STORED_CHARTS] = "chart", [STORED_DIMENSIONS] = "dimension"};
    stored_test_begin();
    int errors = 0;
    for(unsigned i = 0; i < _countof(names); i++) {
        errors += host_case(i * 2 + 1, names[i], i, true, false);
        errors += host_case(i * 2 + 2, names[i], i, false, false);
    }
    errors += host_case(7, "context", STORED_CONTEXTS, false, true);
    errors += pending_metadata_case(false);
    errors += pending_metadata_case(true);
    stored_test_end();
    return errors;
}
