// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_RRDCONTEXT_STORED_H
#define NETDATA_RRDCONTEXT_STORED_H

#include "database/sqlite/sqlite_context.h"

// The reads of the metadata databases that load the contexts of a node.
typedef struct {
    bool (*contexts)(nd_uuid_t *host_uuid, void (*dict_cb)(VERSIONED_CONTEXT_DATA *, void *), void *data);
    bool (*charts)(nd_uuid_t *host_uuid, void (*dict_cb)(SQL_CHART_DATA *, void *), void *data);
    bool (*dimensions)(nd_uuid_t *host_uuid, void (*dict_cb)(SQL_DIMENSION_DATA *, void *), void *data);
    int (*dimension_rowid)(nd_uuid_t *dim_uuid, int64_t *rowid);
    bool (*labels)(nd_uuid_t *chart_uuid, bool (*row_cb)(SQL_CLABEL_DATA *, void *), void *data);
} RRDCONTEXT_STORED;

// Only a test changes it, while no other thread loads contexts or labels.
extern const RRDCONTEXT_STORED *rrdcontext_stored;

#endif
