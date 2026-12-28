// SPDX-License-Identifier: GPL-3.0-or-later

// What C needs around the alert engine in Rust. The contracts are in src/crates/netdata-health/src/interface.rs.

#include "health.h"
#include "health_internals.h"

void health_write_text(void *wb, nd_agent_bytes_t text) {
    buffer_memcat(wb, text.data, text.len);
}

netdata_health_place_t health_place_in(BUFFER *wb) {
    BUFFER_JSON_NODE *object = &wb->json.stack[wb->json.depth];
    netdata_health_place_t place = {
        .depth = (size_t)wb->json.depth + 1,
        .has_members = object->count,
        .has_lines = !(wb->json.options & BUFFER_JSON_OPTIONS_MINIFY),
    };
    // what C writes after it needs a comma
    object->count++;
    return place;
}

// ----------------------------------------------------------------------------
// what changed in a chart

// The flag of the chart first: who takes the notes begins with that of the host, so that none is lost.
static void note_change(RRDSET *st, RRDSET_FLAGS flag) {
    rrdset_flag_set(st, flag);
    netdata_health_chart_changed(st->rrdhost);
}

void health_chart_changed(RRDSET *st) {
    note_change(st, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION);
}

void health_chart_relabeled(RRDSET *st) {
    note_change(st, RRDSET_FLAG_PENDING_LABEL_RECHECK);
}

void health_chart_named(RRDSET *st) {
    // Still marked as new: health will see the name. If not, health took the mark and maybe read the texts without the name, and
    // then an alert of another rule can have the place of the one that names the chart. So its alerts are made anew.
    if(!rrdset_flag_check(st, RRDSET_FLAG_PENDING_HEALTH_INITIALIZATION))
        health_chart_relabeled(st);
}

void health_explain(RRDSET *st, const char *name, BUFFER *wb) {
    buffer_flush(wb);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
    buffer_json_member_add_string(wb, "variable", name);
    buffer_json_member_add_string(wb, "instance", rrdset_id(st));
    CLEAN_STRING *chart_context = rrdset_text_dup(st, &st->context);
    buffer_json_member_add_string(wb, "context", string2str(chart_context));

    netdata_health_explain(st->rrdhost, st, nd_bytes_of_text(name), health_place_in(wb), health_write_text, wb);

    buffer_json_finalize(wb);
}
