// SPDX-License-Identifier: GPL-3.0-or-later

// The stored samples of the shared cases of the crate `netdata-agent`, made in the real storage engine. The contract is in
// src/crates/netdata-agent/src/sys/cases.rs, and the cases are in src/crates/netdata-agent/src/cases/storage.rs.

#ifdef NETDATA_RUST_AGENT_TESTS

#include "demand-rust-test.h"
#include "database/contexts/rrdcontext-rust-test.h"
#include "rrdengineapi.h"
#include "database/rrddim-collection.h"

#define CASES_POINTS 1028
#define CASES_PAGE 4
#define CASES_COST_POINTS 256
#define CASES_TIERS_POINTS 85
#define CASES_RING_POINTS 5000

static RRDDIM *new_metric(RRDSET *chart, const char *id, bool counter) {
    return rrddim_add(chart, id, NULL, 1, 1, counter ? RRD_ALGORITHM_INCREMENTAL : RRD_ALGORITHM_ABSOLUTE);
}

// `is_new` chooses the format of the page. Every sample in the slot is `extreme`.
static void store(RRDDIM *metric, unsigned tier, unsigned second, double sum, double extreme, uint32_t count,
                  bool is_new, SN_FLAGS flags) {
    storage_engine_store_metric(metric->tiers[tier].sch, (usec_t)(CASES_BASE + second) * USEC_PER_SEC, sum, extreme, extreme,
                                count, 0, SN_FLAG_NOT_ANOMALOUS | flags | (is_new ? SP_FLAG_COUNTER_SOURCE : SP_FLAG_ORDINARY_SOURCE));
}

static void add_small_pages(RRDSET *chart, const char *id, double value, unsigned last_old, bool restarts) {
    RRDDIM *metric = new_metric(chart, id, true);
    for(unsigned second = 1; second <= CASES_POINTS; second++) {
        bool empty = restarts && second == 73, reset = empty || (restarts && second == 69);
        double sum = empty ? NAN : value;
        store(metric, 0, second, sum, sum, empty ? 0 : 1, second > last_old, reset ? SN_FLAG_RESET : SN_FLAG_NONE);
        if(second % CASES_PAGE == 0) storage_engine_store_flush(metric->tiers[0].sch);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

static void add_coarse_slots(RRDSET *chart, const char *id, bool is_new) {
    RRDDIM *metric = new_metric(chart, id, true);
    storage_engine_store_change_collection_frequency(metric->tiers[1].sch, 10);
    for(unsigned second = 10; second <= 40; second += 10)
        store(metric, 1, second, 20, 2, second == 40 ? 0 : 10, is_new, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(metric);
}

// Tier 0 goes on inside the last slot of tier 1, and has holes.
static void add_seam(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_metric(chart, id, true);
    storage_engine_store_change_collection_frequency(metric->tiers[1].sch, 10);
    for(unsigned second = 10; second <= 60; second += 10) store(metric, 1, second, 10, 1, 10, false, SN_FLAG_NONE);
    static const unsigned pages[][2] = {{52, 55}, {62, 63}, {70, 71}};
    for(size_t i = 0; i < _countof(pages); i++) {
        for(unsigned second = pages[i][0]; second <= pages[i][1]; second++) store(metric, 0, second, 1, 1, 1, false, SN_FLAG_NONE);
        storage_engine_store_flush(metric->tiers[0].sch);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

static void add_one_page(RRDSET *chart, const char *id, bool counter, bool is_new) {
    RRDDIM *metric = new_metric(chart, id, counter);
    for(unsigned second = 1; second <= CASES_COST_POINTS; second++) store(metric, 0, second, 2, 2, 1, is_new, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(metric);
}

// Tier 1 begins after tier 0 and ends before it. With `changed`, its slots up to second 40 are shorter.
static void add_two_tiers(RRDSET *chart, const char *id, bool counter, bool changed) {
    RRDDIM *metric = new_metric(chart, id, counter);
    for(unsigned second = 1; second <= CASES_TIERS_POINTS; second++) store(metric, 0, second, 1, 1, 1, false, SN_FLAG_NONE);
    for(unsigned second = 30; second <= 60; second += changed && second < 40 ? 5 : 10) {
        unsigned cadence = changed && second <= 40 ? 5 : 10;
        storage_engine_store_change_collection_frequency(metric->tiers[1].sch, (int)cadence);
        store(metric, 1, second, 3.0 * cadence, 3, cadence, false, SN_FLAG_NONE);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

// One page with empty slots, and with slots where the counter starts again. An empty slot in the old format cannot say that.
static void add_empty_slots(RRDSET *chart, const char *id, bool counter, bool is_new) {
    RRDDIM *metric = new_metric(chart, id, counter);
    for(unsigned second = 1; second <= CASES_COST_POINTS; second++) {
        bool empty = second % 37 == 0 || second == 41 || second == 120, reset = second == 90 || (is_new && (second == 41 || second == 120));
        double sum = empty ? NAN : 1 + second % 5;
        store(metric, 0, second, sum, sum, empty ? 0 : 1, is_new, reset ? SN_FLAG_RESET : SN_FLAG_NONE);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

// Tier 0 begins inside the last slot of tier 1, and has the end of that slot.
static void add_boundary(RRDSET *chart, const char *id, bool is_new) {
    RRDDIM *metric = new_metric(chart, id, true);
    storage_engine_store_change_collection_frequency(metric->tiers[1].sch, 10);
    for(unsigned second = 10; second <= 60; second += 10) store(metric, 1, second, 20, 2, 10, is_new, SN_FLAG_NONE);
    for(unsigned second = 52; second <= 90; second++) {
        store(metric, 0, second, 3, 3, 1, is_new, SN_FLAG_NONE);
        if(second % 8 == 0) storage_engine_store_flush(metric->tiers[0].sch);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

// Tier 1 begins with a slot of tier 2, and tier 0 begins inside a slot of tier 1.
static void add_three_tiers(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_metric(chart, id, true);
    storage_engine_store_change_collection_frequency(metric->tiers[2].sch, 30);
    for(unsigned second = 30; second <= 90; second += 30) store(metric, 2, second, 30, 1, 30, true, SN_FLAG_NONE);
    storage_engine_store_change_collection_frequency(metric->tiers[1].sch, 10);
    for(unsigned second = 70; second <= 120; second += 10) store(metric, 1, second, -10, -1, 10, false, SN_FLAG_NONE);
    for(unsigned second = 102; second <= 130; second++) store(metric, 0, second, -1, -1, 1, false, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(metric);
}

static void add_means(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_metric(chart, id, false);
    storage_engine_store_change_collection_frequency(metric->tiers[1].sch, 10);
    for(unsigned second = 10; second <= 400; second += 10) {
        bool empty = second % 110 == 0;
        double mean = empty ? NAN : second / 10;
        store(metric, 1, second, 10 * mean, mean, empty || second % 70 == 0 ? 0 : 10, false, SN_FLAG_NONE);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

static void add_holes(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_metric(chart, id, false);
    for(unsigned second = 1; second <= 200; second++) {
        if(second % 50 <= 40) store(metric, 0, second, second, second, 1, false, SN_FLAG_NONE);
        else if(second % 50 == 41) storage_engine_store_flush(metric->tiers[0].sch);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

static RRDSET *new_chart(RRDHOST *host, const char *id, const char *context) {
    return rrdset_create(host, "cases", id, NULL, "cases", context, "Stored samples", "things",
                         "cases", "cases", 1, 1, RRDSET_TYPE_LINE);
}

static RRDSET *samples_chart(RRDHOST *host, const char *id) {
    return new_chart(host, id, "cases.samples");
}

static void add_ring_seconds(RRDSET *chart, const char *id, bool counter, unsigned first, double (*value)(unsigned second),
                             bool (*restarts)(unsigned second)) {
    RRDDIM *metric = new_metric(chart, id, counter);
    for(unsigned second = first; second <= CASES_RING_POINTS; second++) {
        double sum = value(second);
        if(isinf(sum)) continue;
        store(metric, 0, second, sum, sum, 1, counter, restarts && restarts(second) ? SN_FLAG_RESET : SN_FLAG_NONE);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

static double always_two(unsigned second __maybe_unused) {
    return 2;
}

static double always_42(unsigned second __maybe_unused) {
    return 42;
}

static double with_empty_slots(unsigned second) {
    return second % 37 ? 1 + second % 5 : NAN;
}

// Infinity is a second that is not stored.
static double with_a_hole(unsigned second) {
    return second > 4940 && second < 4950 ? INFINITY : second;
}

static bool each_thousand(unsigned second) {
    return second % 1000 == 0;
}

// A counter that is a gauge for some seconds.
static void add_ring_around_a_gauge(RRDSET *chart, const char *id, unsigned last) {
    RRDDIM *metric = new_metric(chart, id, true);
    for(unsigned second = 1; second <= last; second++) {
        bool counter = second <= 5 || second > 10;
        store(metric, 0, second, counter ? 2 : 7, 0, 1, counter, SN_FLAG_NONE);
    }
    rrddim_finalize_collection_and_check_retention(metric);
}

// The interval changes while the metric is not collected.
static RRDDIM *new_slower_metric(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_metric(chart, id, true);
    for(unsigned second = 1; second <= 10; second++) store(metric, 0, second, 5, 5, 1, true, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(metric);
    chart->update_every = 2;
    return new_metric(chart, id, true);
}

static void add_slower_ring(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_slower_metric(chart, id);
    for(unsigned second = 12; second <= 12000; second += 2) store(metric, 0, second, 3, 3, 1, true, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(metric);
}

static void add_slow_ring(RRDSET *chart, const char *id) {
    RRDDIM *metric = new_slower_metric(chart, id);
    for(unsigned second = 12; second <= 20; second += 2) store(metric, 0, second, 7, 7, 1, false, SN_FLAG_NONE);
    for(unsigned second = 22; second <= 1000; second += 2) store(metric, 0, second, 3, 3, 1, true, SN_FLAG_NONE);
    // The ring has no room for all slots that are missing here.
    for(unsigned second = 12000; second <= 12200; second += 2) store(metric, 0, second, 3, 3, 1, true, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(metric);
}

static bool add_ring(RRDHOST *host) {
    if(host->db[0].mode != RRD_DB_MODE_RAM || nd_profile.storage_tiers < 2) return false;

    RRDSET *chart = samples_chart(host, "ring");
    add_ring_seconds(chart, "ring_native", true, 1, always_two, NULL);
    add_ring_seconds(chart, "ring_restarts", true, 1, with_empty_slots, each_thousand);
    add_ring_seconds(chart, "ring_gauge", false, 1, with_a_hole, NULL);

    add_ring_around_a_gauge(chart, "ring_turned", 20);
    add_ring_around_a_gauge(chart, "ring_wrapped", CASES_RING_POINTS);
    add_slow_ring(samples_chart(host, "ring_slow"), "ring_slow");
    add_slower_ring(samples_chart(host, "ring_slower"), "ring_slower");

    RRDDIM *boundary = new_metric(chart, "ring_boundary", true);
    storage_engine_store_change_collection_frequency(boundary->tiers[1].sch, 10);
    for(unsigned second = 10; second <= 60; second += 10) store(boundary, 1, second, 20, 2, 10, true, SN_FLAG_NONE);
    for(unsigned second = 52; second <= 90; second++) store(boundary, 0, second, 3, 3, 1, true, SN_FLAG_NONE);
    rrddim_finalize_collection_and_check_retention(boundary);

    // As the collection of the other dimensions leaves the chart.
    chart->counter = 4900;
    chart->db.current_entry = chart->counter % chart->db.entries;
    chart->last_updated.tv_sec = CASES_BASE + chart->counter;
    add_ring_seconds(chart, "ring_late_gauge", false, chart->counter + 1, always_42, NULL);
    return true;
}

static bool add_samples(RRDHOST *host) {
    if(!multidb_ctx[0] || nd_profile.storage_tiers < 3) return false;

    // The other tiers of a host without dbengine have it already.
    host->rrd_memory_mode = RRD_DB_MODE_DBENGINE;
    host->db[0].mode = RRD_DB_MODE_DBENGINE;
    host->db[0].eng = storage_engine_get(RRD_DB_MODE_DBENGINE);
    host->db[0].si = (STORAGE_INSTANCE *)multidb_ctx[0];

    new_metric(new_chart(host, "waiting", "cases.waiting"), "waiting", false);

    RRDSET *chart = samples_chart(host, "samples");
    add_small_pages(chart, "native", 2, 0, false);
    add_small_pages(chart, "legacy", 2, CASES_POINTS, false);
    add_small_pages(chart, "legacy_negative", -2, CASES_POINTS, false);
    add_small_pages(chart, "mixed", 2, 16, false);
    add_small_pages(chart, "reset_gap", 2, 0, true);
    add_coarse_slots(chart, "partial_native", true);
    add_coarse_slots(chart, "partial_legacy", false);
    add_seam(chart, "seam");
    add_one_page(chart, "cost_native", true, true);
    add_one_page(chart, "cost_legacy", true, false);
    add_one_page(chart, "cost_gauge", false, false);
    add_two_tiers(chart, "tiers_gauge", false, false);
    add_two_tiers(chart, "tiers_counter", true, false);
    add_two_tiers(chart, "changed_gauge", false, true);
    add_two_tiers(chart, "changed_counter", true, true);
    add_empty_slots(chart, "empty_gauge", false, false);
    add_empty_slots(chart, "empty_native", true, true);
    add_empty_slots(chart, "empty_legacy", true, false);
    add_boundary(chart, "boundary_native", true);
    add_boundary(chart, "boundary_legacy", false);
    add_three_tiers(chart, "three_tiers");
    add_means(chart, "mean_gauge");
    add_holes(chart, "holes_gauge");
    return true;
}

// The cache evicts a clean page only when nobody else holds it, and until it is on the disk, the writer does. A page that
// nobody has read can be gone already.
static bool evict_page(RRDHOST *host, uint32_t number) {
    struct rrdengine_instance *ctx = multidb_ctx[0];
    pgc_flush_all_hot_and_dirty_pages(main_cache, (Word_t)ctx);
    for(usec_t end = now_monotonic_usec() + 10 * USEC_PER_SEC;
        __atomic_load_n(&ctx->atomic.extents_currently_being_flushed, __ATOMIC_ACQUIRE);) {
        if(now_monotonic_usec() > end) return false;
        sleep_usec(1000);
    }

    RRDDIM *native = rrddim_find(rrdset_find(host, "cases.samples", true), "native", true);
    METRIC *metric = (METRIC *)native->tiers[0].smh;
    PGC_PAGE *page = pgc_page_get_and_acquire(main_cache, mrg_metric_section(main_mrg, metric),
                                              mrg_metric_id(main_mrg, metric), CASES_BASE + 1 + CASES_PAGE * (time_t)number,
                                              PGC_SEARCH_EXACT);
    return !page || pgc_page_to_clean_evict_or_release(main_cache, page);
}

bool nd_agent_cases_samples_step(RRDHOST *host, nd_agent_cases_step_t step, uint32_t page) {
    switch(step) {
        case ND_AGENT_CASES_STEP_ADD_SAMPLES: return add_samples(host);
        case ND_AGENT_CASES_STEP_ADD_RING: return add_ring(host);
        default: return evict_page(host, page);
    }
}

#endif
