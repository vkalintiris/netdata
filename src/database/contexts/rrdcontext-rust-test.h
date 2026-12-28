// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_RRDCONTEXT_RUST_TEST_H
#define NETDATA_RRDCONTEXT_RUST_TEST_H

#include <stdbool.h>
#include <stdint.h>

// Second 0 of the samples.
#define CASES_BASE INT64_C(1700002800)

// netdata -W rustagenttest: what the crate netdata-agent and its fake Agent must both do, on the real data. Prints a line of
// JSON for each case. Returns the number of those that failed. The cases with stored samples need open storage tiers, which the
// test of PromQL has.
int nd_agent_cases_unittest(bool with_samples);

#endif
