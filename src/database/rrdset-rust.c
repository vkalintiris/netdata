// SPDX-License-Identifier: GPL-3.0-or-later

// The charts of a host, for the crate `netdata-agent`. The contract of each function is in
// src/crates/netdata-agent/src/sys/charts.rs.

#include "rrd.h"
#include "daemon/rust-bytes.h"

RRDSET_ACQUIRED *nd_agent_chart_next(RRDHOST *host, RRDSET_ACQUIRED *after) {
    return (RRDSET_ACQUIRED *)dictionary_acquired_item_next(host->rrdset_root_index, (const DICTIONARY_ITEM *)after);
}

void nd_agent_chart_texts(RRDSET *chart, nd_agent_chart_texts_t *texts) {
    spinlock_lock(&chart->texts_spinlock);
    *texts = (nd_agent_chart_texts_t){
        .id = string_dup(chart->id),
        .name = string_dup(chart->name),
        .context = string_dup(chart->context),
        .family = string_dup(chart->family),
        .units = string_dup(chart->units),
    };
    spinlock_unlock(&chart->texts_spinlock);
}

size_t nd_agent_chart_labels(RRDSET *chart, STRING **pairs, size_t capacity) {
    return rrdlabels_pairs_dup(chart->rrdlabels, pairs, capacity);
}

size_t nd_agent_chart_common_labels(RRDSET *a, RRDSET *b) {
    return rrdlabels_common_count(a->rrdlabels, b->rrdlabels);
}

nd_agent_chart_state_t nd_agent_chart_state(RRDSET *chart) {
    return (nd_agent_chart_state_t){
        .every = chart->update_every,
        .labels_version = rrdlabels_version(chart->rrdlabels),
        .last = chart->last_collected_time.tv_sec,
        .samples = chart->counter_done,
        .is_obsolete = rrdset_flag_check(chart, RRDSET_FLAG_OBSOLETE),
        .is_shown = rrdset_is_discoverable(chart),
        .is_indexed = rrdset_flag_check(chart, RRDSET_FLAG_INDEXED_ID),
    };
}

void nd_agent_chart_stored(RRDSET *chart, int64_t *first, int64_t *last) {
    *first = rrdset_first_entry_s(chart);
    *last = rrdset_last_entry_s(chart);
}

static double rrddim_reading(RRDDIM *rd, nd_agent_reading_t reading) {
    switch(reading) {
        case ND_AGENT_READING_STORED:
            return (NETDATA_DOUBLE)rd->collector.last_stored_value;

        case ND_AGENT_READING_COLLECTED:
            return rrddim_last_collected_as_double(rd);

        case ND_AGENT_READING_COLLECTED_AT:
            return (NETDATA_DOUBLE)rd->collector.last_collected_time.tv_sec;
    }
    return NAN;
}

bool nd_agent_chart_dimension(RRDSET *chart, nd_agent_bytes_t name, nd_agent_reading_t reading, double *value) {
    CLEAN_STRING *wanted = nd_string_of(name);
    bool found = false;

    RRDDIM *rd;
    dfe_start_read(chart->rrddim_root_index, rd) {
        if(rd->id != wanted && rd->name != wanted)
            continue;

        *value = rrddim_reading(rd, reading);
        found = true;
        break;
    }
    dfe_done(rd);

    return found;
}

bool nd_agent_chart_variable(RRDSET *chart, nd_agent_bytes_t name, double *value) {
    CLEAN_STRING *variable = nd_string_of(name);
    return rrdvar_get_custom_chart_variable_value(chart, variable, value);
}
