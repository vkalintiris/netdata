// SPDX-License-Identifier: GPL-3.0-or-later

#include "rrdcontext-internal.h"
#include "rrdcontext-stored-test.h"
#include "web/api/formatters/jsonwrap-internal.h"

// ----------------------------------------------------------------------------
// on-demand labels of archived instances

static void ctx_labels_test_add_rows(nd_uuid_t uuid, const char *prefix, int rows) {
    for(int i = 0; i < rows; i++) {
        char key[64], value[64];
        snprintfz(key, sizeof(key), "%s_key_%d", prefix, i);
        snprintfz(value, sizeof(value), "%s_value_%d", prefix, i);
        stored_test_add_label(uuid, key, value);
    }
}

// add an archived instance the way rrdinstance_load_instance_callback() does
static RRDINSTANCE_ACQUIRED *ctx_labels_test_instance(RRDCONTEXT *rc, const char *id, nd_uuid_t *uuid) {
    RRDINSTANCE tri = {
        .uuid = uuidmap_create(*uuid),
        .id = string_strdupz(id),
        .name = string_strdupz(id),
        .title = string_strdupz("title"),
        .units = string_strdupz("units"),
        .family = string_strdupz("family"),
        .chart_type = RRDSET_TYPE_LINE,
        .priority = 1000,
        .update_every_s = 1,
        .flags = RRD_FLAG_ARCHIVED | RRD_FLAG_UPDATE_REASON_LOAD_SQL,
    };

    return (RRDINSTANCE_ACQUIRED *)dictionary_set_and_acquire_item(rc->rrdinstances, id, &tri, sizeof(tri));
}

// give a test host its contexts and add an archived context to them, the way loading from SQL does
static RRDCONTEXT_ACQUIRED *ctx_test_context(RRDHOST *host, const char *id) {
    rrdhost_create_rrdcontexts(host);

    RRDCONTEXT tc = {
        .id = string_strdupz(id),
        .title = string_strdupz("title"),
        .units = string_strdupz("units"),
        .family = string_strdupz("family"),
        .priority = 1000,
        .chart_type = RRDSET_TYPE_LINE,
        .flags = RRD_FLAG_ARCHIVED | RRD_FLAG_UPDATE_REASON_LOAD_SQL,
        .rrdhost = host,
    };
    return (RRDCONTEXT_ACQUIRED *)dictionary_set_and_acquire_item(host->rrdctx.contexts, id, &tc, sizeof(tc));
}

static int ctx_labels_test_entries(RRDINSTANCE_ACQUIRED *ria) {
    RRDINSTANCE_LABELS_REF ref = rrdinstance_acquired_labels_acquire(ria);
    int entries = ref.labels ? (int)rrdlabels_entries(ref.labels) : -1;
    rrdinstance_labels_release(&ref);
    return entries;
}

static bool ctx_labels_test_has(RRDINSTANCE_ACQUIRED *ria, const char *key) {
    RRDINSTANCE_LABELS_REF ref = rrdinstance_acquired_labels_acquire(ria);
    bool exists = ref.labels && rrdlabels_exist(ref.labels, key);
    rrdinstance_labels_release(&ref);
    return exists;
}

// What happens in the middle of a load of labels. Each is a deterministic stand-in for another thread.

struct ctx_labels_test_acquire {
    RRDINSTANCE_ACQUIRED *ria;
    int entries;
};

static void ctx_labels_test_acquire(void *ptr) {
    struct ctx_labels_test_acquire *acquire = ptr;
    acquire->entries = ctx_labels_test_entries(acquire->ria);
}

struct ctx_labels_test_swap {
    RRDCONTEXT *rc;
    const char *id;
    nd_uuid_t uuid;
};

// the conflict callback gives the instance the new uuid
static void ctx_labels_test_swap(void *ptr) {
    struct ctx_labels_test_swap *swap = ptr;
    RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(swap->rc, swap->id, &swap->uuid);
    if(ria)
        rrdinstance_release(ria);
}

struct ctx_labels_test_change {
    RRDINSTANCE *ri;
    int times;
};

// a new value for the only label of an instance's own set: the old pair, used by no other set, is freed
static void ctx_labels_test_change_value(void *ptr) {
    struct ctx_labels_test_change *change = ptr;
    rrdlabels_add(change->ri->rrdlabels, "sx_key_0", "sx_changed", RRDLABEL_SRC_AUTO);
    change->times++;
}

// says yes as many times as data has it
static bool ctx_labels_test_poll(void *data) {
    int *go_on = data;
    return (*go_on)-- > 0;
}

#define CTX_LABELS_TEST_THREADS 8
#define CTX_LABELS_TEST_ROUNDS 200
#define CTX_LABELS_TEST_ROWS 50

struct ctx_labels_test_worker {
    RRDINSTANCE_ACQUIRED *ria;
    int *ready;
    int *go;
    int bad;
};

static void ctx_labels_test_worker(void *ptr) {
    struct ctx_labels_test_worker *w = ptr;
    __atomic_add_fetch(w->ready, 1, __ATOMIC_ACQ_REL);
    while(!__atomic_load_n(w->go, __ATOMIC_ACQUIRE))
        tinysleep();

    if(ctx_labels_test_entries(w->ria) != CTX_LABELS_TEST_ROWS)
        w->bad++;
}

static int ctx_labels_on_demand_unittest(void) {
    int errors = 0;

#define CTX_LABELS_CHECK(cond, ...) do {                                                                              \
        if(!(cond)) { errors++; netdata_log_error("CONTEXT LABELS TEST: FAILED: " __VA_ARGS__); }                      \
    } while(0)

    static RRDHOST host = { 0 };
    RRDCONTEXT_ACQUIRED *rca = ctx_test_context(&host, "test.labels");
    RRDCONTEXT *rc = rrdcontext_acquired_value(rca);

    // 1. a query that acquires the labels while another one is loading them gets the complete set
    {
        nd_uuid_t uuid;
        uuid_generate(uuid);
        stored_test_reset();
        ctx_labels_test_add_rows(uuid, "n", 3);
        RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, "nested", &uuid);

        struct ctx_labels_test_acquire nested = { .ria = ria };
        stored_test_call(STORED_LABELS, 2, ctx_labels_test_acquire, &nested);
        int outer = ctx_labels_test_entries(ria);
        CTX_LABELS_CHECK(nested.entries == 3,
                         "nested: an acquire during the load saw %d labels, expected 3", nested.entries);
        CTX_LABELS_CHECK(outer == 3, "nested: the loading acquire returned %d labels, expected 3", outer);
        rrdinstance_release(ria);
    }

    // 2. a failed read hands out no labels and is retried by the next acquire
    {
        nd_uuid_t uuid;
        uuid_generate(uuid);
        stored_test_reset();
        ctx_labels_test_add_rows(uuid, "f", 3);
        RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, "failure", &uuid);
        RRDINSTANCE *ri = rrdinstance_acquired_value(ria);

        stored_test_fail_after(STORED_LABELS, 1);
        int failed = ctx_labels_test_entries(ria);
        CTX_LABELS_CHECK(failed == -1, "failure: a failed read returned %d labels, expected none (NULL)", failed);
        CTX_LABELS_CHECK(rrd_flag_check(ri, RRD_FLAG_DEMAND_LABELS), "failure: a failed read cleared DEMAND_LABELS");

        int retried = ctx_labels_test_entries(ria);
        CTX_LABELS_CHECK(retried == 3, "failure: the retry returned %d labels, expected 3", retried);
        CTX_LABELS_CHECK(!rrd_flag_check(ri, RRD_FLAG_DEMAND_LABELS), "failure: the retry left DEMAND_LABELS set");
        rrdinstance_release(ria);
    }

    // a load that its caller stops at a row publishes nothing, and the next one starts again
    {
        nd_uuid_t uuid;
        uuid_generate(uuid);
        stored_test_reset();
        ctx_labels_test_add_rows(uuid, "p", 3);
        RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, "stopped", &uuid);
        RRDINSTANCE *ri = rrdinstance_acquired_value(ria);

        // one question before the read, and one for each row
        int go_on = 2;
        bool is_loaded = load_instance_labels_on_demand(ri, ctx_labels_test_poll, &go_on);
        CTX_LABELS_CHECK(!is_loaded && stored_test_rows(STORED_LABELS) == 2,
                         "stopped: loaded %d, rows %u", is_loaded, stored_test_rows(STORED_LABELS));
        CTX_LABELS_CHECK(rrd_flag_check(ri, RRD_FLAG_DEMAND_LABELS), "stopped: DEMAND_LABELS is cleared");
        int entries = ctx_labels_test_entries(ria);
        CTX_LABELS_CHECK(entries == 3, "stopped: the next load gave %d labels, expected 3", entries);
        rrdinstance_release(ria);
    }

    // 3. an archived instance that changes UUID gets the labels of the new UUID
    {
        nd_uuid_t uuid_a, uuid_b;
        uuid_generate(uuid_a);
        uuid_generate(uuid_b);
        stored_test_reset();
        ctx_labels_test_add_rows(uuid_a, "a", 3);
        ctx_labels_test_add_rows(uuid_b, "b", 2);

        RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, "uuid", &uuid_a);
        int before = ctx_labels_test_entries(ria);
        CTX_LABELS_CHECK(before == 3, "uuid: A has %d labels, expected 3", before);

        RRDINSTANCE_ACQUIRED *ria_b = ctx_labels_test_instance(rc, "uuid", &uuid_b);
        CTX_LABELS_CHECK(ria_b == ria, "uuid: the second insert did not reach the same instance");
        rrdinstance_release(ria_b);

        int after = ctx_labels_test_entries(ria);
        CTX_LABELS_CHECK(after == 2, "uuid: after the swap to B there are %d labels, expected 2", after);
        CTX_LABELS_CHECK(ctx_labels_test_has(ria, "b_key_0"), "uuid: label of B missing after the swap");
        CTX_LABELS_CHECK(!ctx_labels_test_has(ria, "a_key_0"), "uuid: label of A kept after the swap");
        rrdinstance_release(ria);
    }

    // 4. a read of the old uuid's labels that ends after the instance got a new uuid is not published
    {
        nd_uuid_t uuid_a;
        uuid_generate(uuid_a);
        struct ctx_labels_test_swap swap = { .rc = rc, .id = "generation" };
        uuid_generate(swap.uuid);
        stored_test_reset();
        ctx_labels_test_add_rows(uuid_a, "ga", 3);
        ctx_labels_test_add_rows(swap.uuid, "gb", 2);

        RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, "generation", &uuid_a);

        stored_test_call(STORED_LABELS, 2, ctx_labels_test_swap, &swap);
        int entries = ctx_labels_test_entries(ria);

        CTX_LABELS_CHECK(entries == 2, "generation: after a uuid change during the read there are %d labels, expected 2", entries);
        CTX_LABELS_CHECK(ctx_labels_test_has(ria, "gb_key_0"), "generation: label of the new uuid missing");
        CTX_LABELS_CHECK(!ctx_labels_test_has(ria, "ga_key_0"), "generation: label of the old uuid published");
        rrdinstance_release(ria);
    }

    // 5. concurrent acquirers of a cold archived instance all get the complete set
    {
        int bad = 0;
        for(int round = 0; round < CTX_LABELS_TEST_ROUNDS; round++) {
            nd_uuid_t uuid;
            uuid_generate(uuid);
            stored_test_reset();
            ctx_labels_test_add_rows(uuid, "c", CTX_LABELS_TEST_ROWS);

            char id[64];
            snprintfz(id, sizeof(id), "concurrent_%d", round);
            RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, id, &uuid);

            int ready = 0, go = 0, started = 0;
            struct ctx_labels_test_worker workers[CTX_LABELS_TEST_THREADS];
            ND_THREAD *threads[CTX_LABELS_TEST_THREADS];
            for(int t = 0; t < CTX_LABELS_TEST_THREADS; t++) {
                workers[t] = (struct ctx_labels_test_worker){ .ria = ria, .ready = &ready, .go = &go, .bad = 0 };
                threads[t] = nd_thread_create("CTXLBLTEST", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, ctx_labels_test_worker, &workers[t]);
                if(threads[t])
                    started++;
            }
            if(started < CTX_LABELS_TEST_THREADS) {
                CTX_LABELS_CHECK(false, "concurrent: only %d of %d threads started", started, CTX_LABELS_TEST_THREADS);
            }
            while(__atomic_load_n(&ready, __ATOMIC_ACQUIRE) < started)
                tinysleep();
            __atomic_store_n(&go, 1, __ATOMIC_RELEASE);

            for(int t = 0; t < CTX_LABELS_TEST_THREADS; t++) {
                if(!threads[t])
                    continue;
                nd_thread_join(threads[t]);
                bad += workers[t].bad;
            }
            rrdinstance_release(ria);
        }
        CTX_LABELS_CHECK(bad == 0, "concurrent: %d of %d acquires got an incomplete set",
                         bad, CTX_LABELS_TEST_ROUNDS * CTX_LABELS_TEST_THREADS);
    }

    // 6. the label summary of a query prints the values it walked, though a walked set changes before the print:
    //    reading the labels of the second instance changes the value of the first, already walked. Without a
    //    reference the old value is freed before the print: ASAN reports it; other builds may print reused memory.
    {
        nd_uuid_t uuid_x, uuid_y;
        uuid_generate(uuid_x);
        uuid_generate(uuid_y);
        stored_test_reset();
        ctx_labels_test_add_rows(uuid_x, "sx", 1);
        ctx_labels_test_add_rows(uuid_y, "sy", 1);

        RRDINSTANCE_ACQUIRED *ria_x = ctx_labels_test_instance(rc, "summary_x", &uuid_x);
        RRDINSTANCE_ACQUIRED *ria_y = ctx_labels_test_instance(rc, "summary_y", &uuid_y);
        int loaded = ctx_labels_test_entries(ria_x);
        CTX_LABELS_CHECK(loaded == 1, "summary: X has %d labels, expected 1", loaded);

        QUERY_TARGET *qt = callocz(1, sizeof(*qt));
        QUERY_INSTANCE qi[2] = { { .ria = ria_x }, { .ria = ria_y } };
        qt->instances.array = qi;
        qt->instances.used = qt->instances.size = 2;

        struct ctx_labels_test_change change = { .ri = rrdinstance_acquired_value(ria_x) };
        stored_test_call(STORED_LABELS, 1, ctx_labels_test_change_value, &change);

        BUFFER *wb = buffer_create(0, NULL);
        buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
        query_target_summary_labels_v12(wb, qt, "full_chart_labels", false, NULL, NULL);
        buffer_json_finalize(wb);

        CTX_LABELS_CHECK(change.times == 1,
                         "summary: the value of X was changed %d times during the walk, expected 1", change.times);
        CTX_LABELS_CHECK(strstr(buffer_tostring(wb), "\"sx_value_0\""),
                         "summary: the walked value of X is not in the output: %s", buffer_tostring(wb));
        CTX_LABELS_CHECK(strstr(buffer_tostring(wb), "\"sy_value_0\""),
                         "summary: the value of Y is not in the output: %s", buffer_tostring(wb));

        buffer_free(wb);
        for(size_t i = 0; i < 2; i++) {
            if(qi[i].labels_acquired)
                rrdinstance_labels_release(&qi[i].labels);
        }
        freez(qt);
        rrdinstance_release(ria_y);
        rrdinstance_release(ria_x);
    }

    rrdcontext_release(rca);
    rrdhost_destroy_rrdcontexts(&host);

#undef CTX_LABELS_CHECK

    if(errors)
        netdata_log_error("CONTEXT LABELS TEST: %d check(s) failed", errors);
    else
        netdata_log_info("CONTEXT LABELS TEST: passed");

    return errors ? 1 : 0;
}

// Readers of an instance's uuid while its uuid keeps changing: the v1 contexts JSON with uuids and
// rrdcontext_find_chart_uuid(). Each change frees the previous uuid (the incoming object held its only other
// reference), so a reader must copy the uuid the instance holds, never one it read before the change.

#define CTX_UUID_TEST_READERS 4
#define CTX_UUID_TEST_SWAPS 100000
#define CTX_UUID_TEST_MAX_UT (5 * USEC_PER_SEC)
#define CTX_UUID_TEST_START_UT (10 * USEC_PER_SEC)

struct ctx_uuid_test_reader {
    RRDHOST *host;
    RRDSET *st;
    bool json;          // true: v1 contexts JSON, false: rrdcontext_find_chart_uuid()
    int *ready;
    int *go;            // 1: read, 2: stop
    size_t reads;
    size_t bad;
};

static void ctx_uuid_test_reader(void *ptr) {
    struct ctx_uuid_test_reader *r = ptr;
    __atomic_add_fetch(r->ready, 1, __ATOMIC_ACQ_REL);
    while(!__atomic_load_n(r->go, __ATOMIC_ACQUIRE))
        tinysleep();

    BUFFER *wb = buffer_create(0, NULL);
    while(__atomic_load_n(r->go, __ATOMIC_ACQUIRE) == 1) {
        if(r->json) {
            buffer_flush(wb);
            int code = rrdcontext_to_json(r->host, wb, 0, 0,
                                          RRDCONTEXT_OPTION_SHOW_INSTANCES | RRDCONTEXT_OPTION_SHOW_UUIDS,
                                          "test.uuids", NULL, NULL, NULL);
            if(code != HTTP_RESP_OK || !strstr(buffer_tostring(wb), "\"uuid\""))
                r->bad++;
        }
        else {
            // the instance always exists: every lookup must find a uuid
            nd_uuid_t uuid;
            if(rrdcontext_find_chart_uuid(r->st, &uuid) != 0 || uuid_is_null(uuid))
                r->bad++;
        }
        r->reads++;
    }
    buffer_free(wb);
}

static int ctx_instance_uuid_unittest(void) {
    int errors = 0;

    static RRDHOST host = { 0 };
    RRDCONTEXT_ACQUIRED *rca = ctx_test_context(&host, "test.uuids");
    RRDCONTEXT *rc = rrdcontext_acquired_value(rca);

    nd_uuid_t uuid;
    uuid_generate(uuid);
    RRDINSTANCE_ACQUIRED *ria = ctx_labels_test_instance(rc, "swapper", &uuid);

    static RRDSET st = { 0 };
    st.rrdhost = &host;
    st.context = string_strdupz("test.uuids");
    st.id = string_strdupz("swapper");

    // static: a reader that cannot be joined may still use them after this returns
    static int ready, go, started;
    static struct ctx_uuid_test_reader readers[CTX_UUID_TEST_READERS];
    static ND_THREAD *threads[CTX_UUID_TEST_READERS];
    ready = go = started = 0;
    for(int t = 0; t < CTX_UUID_TEST_READERS; t++) {
        readers[t] = (struct ctx_uuid_test_reader){
            .host = &host, .st = &st, .json = (t % 2 == 0), .ready = &ready, .go = &go };
        threads[t] = nd_thread_create("CTXUUIDTEST", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN,
                                      ctx_uuid_test_reader, &readers[t]);
        if(threads[t])
            started++;
    }
    if(started < CTX_UUID_TEST_READERS) {
        errors++;
        netdata_log_error("CONTEXT UUID TEST: FAILED: only %d of %d threads started", started, CTX_UUID_TEST_READERS);
    }
    usec_t wait_ut = now_monotonic_usec();
    while(__atomic_load_n(&ready, __ATOMIC_ACQUIRE) < started && now_monotonic_usec() - wait_ut < CTX_UUID_TEST_START_UT)
        tinysleep();
    if(__atomic_load_n(&ready, __ATOMIC_ACQUIRE) < started) {
        errors++;
        netdata_log_error("CONTEXT UUID TEST: FAILED: only %d of %d readers started in time",
                          __atomic_load_n(&ready, __ATOMIC_ACQUIRE), started);
    }
    __atomic_store_n(&go, 1, __ATOMIC_RELEASE);

    size_t swaps = 0;
    usec_t started_ut = now_monotonic_usec();
    while(swaps < CTX_UUID_TEST_SWAPS && now_monotonic_usec() - started_ut < CTX_UUID_TEST_MAX_UT) {
        uuid_generate(uuid);
        RRDINSTANCE_ACQUIRED *swapped = ctx_labels_test_instance(rc, "swapper", &uuid);
        if(swapped)
            rrdinstance_release(swapped);
        swaps++;
    }
    __atomic_store_n(&go, 2, __ATOMIC_RELEASE);

    size_t json_reads = 0, json_bad = 0, find_reads = 0, find_bad = 0;
    for(int t = 0; t < CTX_UUID_TEST_READERS; t++) {
        if(!threads[t])
            continue;
        if(nd_thread_join(threads[t]) != 0) {
            // the reader may still use the fixture: leave it allocated
            netdata_log_error("CONTEXT UUID TEST: FAILED: a reader thread could not be joined");
            return 1;
        }
        if(readers[t].json) {
            json_reads += readers[t].reads;
            json_bad += readers[t].bad;
        }
        else {
            find_reads += readers[t].reads;
            find_bad += readers[t].bad;
        }
    }

    if(!swaps || !json_reads || !find_reads) {
        errors++;
        netdata_log_error("CONTEXT UUID TEST: FAILED: nothing ran concurrently: %zu uuid changes, %zu v1 responses, "
                          "%zu lookups", swaps, json_reads, find_reads);
    }
    if(json_bad) {
        errors++;
        netdata_log_error("CONTEXT UUID TEST: FAILED: %zu of %zu v1 contexts responses had no instance uuid",
                          json_bad, json_reads);
    }
    if(find_bad) {
        errors++;
        netdata_log_error("CONTEXT UUID TEST: FAILED: %zu of %zu chart uuid lookups found no uuid or a nil one",
                          find_bad, find_reads);
    }

    rrdinstance_release(ria);
    string_freez(st.context);
    string_freez(st.id);
    rrdcontext_release(rca);
    rrdhost_destroy_rrdcontexts(&host);

    if(errors)
        netdata_log_error("CONTEXT UUID TEST: %d check(s) failed", errors);
    else
        netdata_log_info("CONTEXT UUID TEST: passed (%zu uuid changes, %zu v1 responses, %zu lookups)",
                         swaps, json_reads, find_reads);

    return errors ? 1 : 0;
}

int rrdcontext_stored_unittest(void) {
    stored_test_begin();
    int errors = ctx_labels_on_demand_unittest();
    stored_test_end();
    return errors + ctx_instance_uuid_unittest();
}
