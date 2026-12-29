// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_RRDCONTEXT_STORED_TEST_H
#define NETDATA_RRDCONTEXT_STORED_TEST_H

#include "rrdcontext-stored.h"

// Stored rows in memory, for the tests of what loads them. Several threads may read at once. Rows, failures and
// callbacks are only set up while nothing reads.

typedef enum { STORED_CONTEXTS, STORED_CHARTS, STORED_DIMENSIONS, STORED_LABELS, STORED_TABLES } STORED_TABLE;

// Contexts and labels load from these rows, of which there are none, until stored_test_end().
void stored_test_begin(void);
void stored_test_end(void);

// Forgets the rows and the counts, and the failures and callbacks to come.
void stored_test_reset(void);

// A read gives the rows in the order in which they were added, and the dimensions chart by chart. The texts are not
// copied, except those of a label.
void stored_test_add_context(nd_uuid_t host, netdata_database_context_t context);
void stored_test_add_chart(nd_uuid_t host, netdata_database_chart_t chart);
// The chart gives the dimension its `chart` and `context`, and the time of this call its `order`.
void stored_test_add_dimension(nd_uuid_t chart, netdata_database_dimension_t dimension);
void stored_test_add_label(nd_uuid_t chart, const char *key, const char *value);

// Every read of the table fails before it starts.
void stored_test_refuse(STORED_TABLE table);
// One read of the table fails after it gave this row. The first row is 1.
void stored_test_fail_after(STORED_TABLE table, unsigned row);
// One read of the table calls this before it gives this row, or, with row 0, when it starts.
void stored_test_call(STORED_TABLE table, unsigned row, void (*callback)(void *data), void *data);

// The reads of the table that started, and the rows that they gave.
unsigned stored_test_reads(STORED_TABLE table);
unsigned stored_test_rows(STORED_TABLE table);

#endif
