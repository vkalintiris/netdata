// SPDX-License-Identifier: GPL-3.0-or-later

// What hosts and charts keep for the alerts, for the crate `netdata-agent`. The contract of each function is in
// src/crates/netdata-agent/src/sys/health.rs.

#include "health.h"
#include "health-rust.h"
#include "netdata-agent.h"

const void *nd_agent_host_health(const RRDHOST *host) {
    return host->health;
}

void nd_agent_host_set_health(RRDHOST *host, const void *health) {
    host->health = health;
}

bool nd_agent_host_entry_has_alerts(const RRDHOST_ACQUIRED *entry) {
    const DICTIONARY_ITEM *item = (const DICTIONARY_ITEM *)entry;

    // the reference keeps the entry, not the host: see query_scope_foreach_host_pinned()
    rrd_rdlock();
    RRDHOST *host = dictionary_acquired_item_value(item);
    bool has_alerts = !dictionary_acquired_item_is_deleted(item) && netdata_health_is_in_use(host) &&
                      !rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED);
    rrd_rdunlock();
    return has_alerts;
}

nd_agent_chart_changes_t nd_agent_chart_take_changes(RRDSET *chart) {
    RRDSET_FLAGS flags = rrdset_flag_set_and_clear(
        chart, 0, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION | RRDSET_FLAG_PENDING_LABEL_RECHECK);
    return (nd_agent_chart_changes_t){
        .is_new = flags & RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION,
        .is_relabeled = flags & RRDSET_FLAG_PENDING_LABEL_RECHECK,
    };
}

void nd_agent_chart_note_new(RRDSET *chart) {
    health_chart_changed(chart);
}

const void *nd_agent_chart_health(RRDSET *chart) {
    return __atomic_load_n(&chart->health, __ATOMIC_ACQUIRE);
}

void nd_agent_chart_set_health(RRDSET *chart, const void *health) {
    __atomic_store_n(&chart->health, health, __ATOMIC_RELEASE);
}
