// SPDX-License-Identifier: GPL-3.0-or-later

#include "mrg-internals.h"
#include "netdata-database.h"

DEFINE_JUDYL_TYPED(METRIC, METRIC *);
METRIC_JudyLSet acquired_metrics = { 0 };
size_t acquired_metrics_counter = 0;
size_t acquired_metrics_deleted = 0;

ALWAYS_INLINE
static void mrg_metric_prepopulate(MRG *mrg, Word_t section, nd_uuid_t *uuid) {
    MRG_ENTRY entry = {
        .uuid = uuid,
        .section = section,
        .first_time_s = 0,
        .last_time_s = 0,
        .latest_update_every_s = 0,
    };
    bool added = false;
    METRIC *metric = metric_add_and_acquire(mrg, &entry, &added);
    if(likely(added)) {
        METRIC_SET(&acquired_metrics, acquired_metrics_counter++, metric);
        return;
    }
    mrg_metric_release(mrg, metric);
}

typedef struct {
    MRG *mrg;
    size_t count;
} MRG_LOAD;

static void mrg_load_block(void *data, const uint8_t (*dimensions)[16], size_t count) {
    MRG_LOAD *load = data;
    for(size_t i = 0; i < count; i++) {
        nd_uuid_t uuid;
        uuid_copy(uuid, dimensions[i]);

        for(size_t tier = 0; tier < nd_profile.storage_tiers; tier++) {
            if(likely(multidb_ctx[tier]))
                mrg_metric_prepopulate(load->mrg, (Word_t)multidb_ctx[tier], &uuid);
        }
    }
    load->count += count;
}

static void mrg_release_cb(Word_t idx __maybe_unused, METRIC *m, void *data) {
    MRG *mrg = data;
    if(mrg_metric_release(mrg, m))
        acquired_metrics_deleted++;
}

void mrg_metric_prepopulate_cleanup(MRG *mrg) {
    acquired_metrics_deleted = 0;
    METRIC_FREE(&acquired_metrics, mrg_release_cb, mrg);

    if(acquired_metrics_counter || acquired_metrics_deleted)
        nd_log(NDLS_DAEMON, NDLP_INFO, "MRG DUMP: Prepopulated %zu metrics, released %zu, deleted %zu",
               acquired_metrics_counter, acquired_metrics_counter - acquired_metrics_deleted, acquired_metrics_deleted);

    acquired_metrics_counter = 0;
}

// Main function to load metrics from the database
bool mrg_load(MRG *mrg) {
    MRG_LOAD load = { .mrg = mrg };
    usec_t started_ut = now_monotonic_usec();
    // the log has why some are missing
    (void)netdata_database_all_dimensions(mrg_load_block, &load);

    char duration[64];
    duration_snprintf(duration, sizeof(duration), (int64_t)(now_monotonic_usec() - started_ut), "us", true);
    nd_log_daemon(NDLP_INFO, "MRG: Loaded %zu metrics from database in %s", load.count, duration);
    return load.count > 0;
}
