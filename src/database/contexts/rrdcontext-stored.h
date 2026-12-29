// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_RRDCONTEXT_STORED_H
#define NETDATA_RRDCONTEXT_STORED_H

#include "daemon/rust-bytes.h"
#include "netdata-database.h"

// The reads of the databases that load the contexts of a node. netdata-database.h describes them.
typedef struct {
    bool (*contexts)(const uint8_t *host, bool (*visit)(void *data, const netdata_database_context_t *context), void *data);
    bool (*charts)(const uint8_t *host, bool (*visit)(void *data, const netdata_database_chart_t *chart), void *data);
    bool (*dimensions)(const uint8_t *host, bool (*visit)(void *data, const netdata_database_dimension_t *dimension), void *data);
    netdata_database_found_t (*order_of_dimension)(const uint8_t *dimension, int64_t *order);
    bool (*labels)(const uint8_t *chart, bool (*visit)(void *data, const netdata_database_label_t *label), void *data);
} RRDCONTEXT_STORED;

// Only a test changes it, while no other thread loads contexts or labels.
extern const RRDCONTEXT_STORED *rrdcontext_stored;

// A text that these reads give ends with a zero. NULL when nothing is stored.
static inline const char *stored_text(nd_agent_bytes_t text) {
    return (const char *)text.data;
}

#endif
