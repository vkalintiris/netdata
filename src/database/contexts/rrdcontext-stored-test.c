// SPDX-License-Identifier: GPL-3.0-or-later

#include "rrdcontext-stored-test.h"

typedef struct stored_row {
    nd_uuid_t owner; // the host of a context or a chart, the chart of a dimension or a label
    union {
        VERSIONED_CONTEXT_DATA context;
        SQL_CHART_DATA chart;
        SQL_DIMENSION_DATA dimension;
        SQL_CLABEL_DATA label;
    };
    struct stored_row *prev, *next;
} STORED_ROW;

static struct {
    STORED_ROW *rows;
    unsigned reads, given;
    bool refused;
    unsigned fail_after; // 0: no read fails
    bool call;
    unsigned call_row;
    void (*callback)(void *data);
    void *data;
} tables[STORED_TABLES];

static const RRDCONTEXT_STORED *databases;

static STORED_ROW *add_row(STORED_TABLE table, nd_uuid_t owner) {
    STORED_ROW *row = callocz(1, sizeof(*row));
    uuid_copy(row->owner, owner);
    DOUBLE_LINKED_LIST_APPEND_ITEM_UNSAFE(tables[table].rows, row, prev, next);
    return row;
}

void stored_test_add_context(nd_uuid_t host, VERSIONED_CONTEXT_DATA context) {
    add_row(STORED_CONTEXTS, host)->context = context;
}

void stored_test_add_chart(nd_uuid_t host, SQL_CHART_DATA chart) {
    add_row(STORED_CHARTS, host)->chart = chart;
}

void stored_test_add_dimension(nd_uuid_t chart, SQL_DIMENSION_DATA dimension) {
    STORED_ROW *row = add_row(STORED_DIMENSIONS, chart);
    dimension.rowid = row == tables[STORED_DIMENSIONS].rows ? 1 : row->prev->dimension.rowid + 1;
    row->dimension = dimension;
}

void stored_test_add_label(nd_uuid_t chart, const char *key, const char *value) {
    add_row(STORED_LABELS, chart)->label = (SQL_CLABEL_DATA){
        .label_key = strdupz(key), .label_value = strdupz(value), .label_source = RRDLABEL_SRC_AUTO};
}

void stored_test_refuse(STORED_TABLE table) {
    tables[table].refused = true;
}

void stored_test_fail_after(STORED_TABLE table, unsigned row) {
    tables[table].fail_after = row;
}

void stored_test_call(STORED_TABLE table, unsigned row, void (*callback)(void *data), void *data) {
    tables[table].callback = callback;
    tables[table].data = data;
    tables[table].call_row = row;
    tables[table].call = true;
}

unsigned stored_test_reads(STORED_TABLE table) {
    return __atomic_load_n(&tables[table].reads, __ATOMIC_RELAXED);
}

unsigned stored_test_rows(STORED_TABLE table) {
    return __atomic_load_n(&tables[table].given, __ATOMIC_RELAXED);
}

// The callback may read the table again.
static void call_at(STORED_TABLE table, unsigned row) {
    if(row == tables[table].call_row && __atomic_exchange_n(&tables[table].call, false, __ATOMIC_ACQ_REL))
        tables[table].callback(tables[table].data);
}

static bool begin_read(STORED_TABLE table) {
    if(tables[table].refused) return false;
    __atomic_add_fetch(&tables[table].reads, 1, __ATOMIC_RELAXED);
    call_at(table, 0);
    return true;
}

static void begin_row(STORED_TABLE table, unsigned row) {
    call_at(table, row);
    __atomic_add_fetch(&tables[table].given, 1, __ATOMIC_RELAXED);
}

static bool fails_after(STORED_TABLE table, unsigned row) {
    return __atomic_compare_exchange_n(&tables[table].fail_after, &row, 0, false, __ATOMIC_ACQ_REL, __ATOMIC_RELAXED);
}

// This row, or the first one after it that has this owner.
static STORED_ROW *row_of(STORED_ROW *row, nd_uuid_t owner) {
    while(row && !uuid_eq(row->owner, owner)) row = row->next;
    return row;
}

#define for_each_row(row, table, owner) \
    for(STORED_ROW *row = row_of(tables[table].rows, owner); row; row = row_of(row->next, owner))

static bool read_contexts(nd_uuid_t *host, void (*give)(VERSIONED_CONTEXT_DATA *, void *), void *data) {
    if(!begin_read(STORED_CONTEXTS)) return false;
    unsigned number = 0;
    for_each_row(row, STORED_CONTEXTS, *host) {
        begin_row(STORED_CONTEXTS, ++number);
        give(&row->context, data);
        if(fails_after(STORED_CONTEXTS, number)) return false;
    }
    return true;
}

static bool read_charts(nd_uuid_t *host, void (*give)(SQL_CHART_DATA *, void *), void *data) {
    if(!begin_read(STORED_CHARTS)) return false;
    unsigned number = 0;
    for_each_row(row, STORED_CHARTS, *host) {
        begin_row(STORED_CHARTS, ++number);
        give(&row->chart, data);
        if(fails_after(STORED_CHARTS, number)) return false;
    }
    return true;
}

static bool read_dimensions(nd_uuid_t *host, void (*give)(SQL_DIMENSION_DATA *, void *), void *data) {
    if(!begin_read(STORED_DIMENSIONS)) return false;
    unsigned number = 0;
    for_each_row(chart, STORED_CHARTS, *host) {
        for_each_row(row, STORED_DIMENSIONS, chart->chart.chart_id) {
            begin_row(STORED_DIMENSIONS, ++number);
            SQL_DIMENSION_DATA dimension = row->dimension;
            dimension.chart_id = (char *)chart->chart.id;
            dimension.context = (char *)chart->chart.context;
            give(&dimension, data);
            if(fails_after(STORED_DIMENSIONS, number)) return false;
        }
    }
    return true;
}

static int read_dimension_rowid(nd_uuid_t *dimension, int64_t *rowid) {
    if(tables[STORED_DIMENSIONS].refused) return -1;
    for(STORED_ROW *row = tables[STORED_DIMENSIONS].rows; row; row = row->next) {
        if(!uuid_eq(row->dimension.dim_id, *dimension)) continue;
        *rowid = row->dimension.rowid;
        return 1;
    }
    return 0;
}

static bool read_labels(nd_uuid_t *chart, bool (*give)(SQL_CLABEL_DATA *, void *), void *data) {
    if(!begin_read(STORED_LABELS)) return false;
    unsigned number = 0;
    for_each_row(row, STORED_LABELS, *chart) {
        begin_row(STORED_LABELS, ++number);
        if(!give(&row->label, data) || fails_after(STORED_LABELS, number)) return false;
    }
    return true;
}

void stored_test_reset(void) {
    for(STORED_ROW *row = tables[STORED_LABELS].rows; row; row = row->next) {
        freez(row->label.label_key);
        freez(row->label.label_value);
    }
    for(size_t table = 0; table < STORED_TABLES; table++) {
        while(tables[table].rows) {
            STORED_ROW *row = tables[table].rows;
            DOUBLE_LINKED_LIST_REMOVE_ITEM_UNSAFE(tables[table].rows, row, prev, next);
            freez(row);
        }
    }
    memset(tables, 0, sizeof(tables));
}

void stored_test_begin(void) {
    static const RRDCONTEXT_STORED memory = {
        .contexts = read_contexts,
        .charts = read_charts,
        .dimensions = read_dimensions,
        .dimension_rowid = read_dimension_rowid,
        .labels = read_labels,
    };
    databases = rrdcontext_stored;
    rrdcontext_stored = &memory;
}

void stored_test_end(void) {
    rrdcontext_stored = databases;
    stored_test_reset();
}
