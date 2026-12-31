// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts of latency: how many calls or requests took how long. The programs in the kernel sort each duration into one of some
//! buckets, each twice as wide as the one before, and each bucket is a dimension that only grows.

use nd_plugin::{Cx, DynChart, dyn_dim};

/// Buckets of one histogram.
pub const BUCKETS: usize = 24;

/// How often each duration was seen since the programs were loaded.
pub type Histogram = [u64; BUCKETS];

/// Ids of the dimensions, as dashboards and alerts know them. The programs count in bucket `n` the durations from 2^n to
/// 2^(n+1) microseconds (and in the first all below 2), so each of these names says half of what its bucket holds.
const NAMES: [&str; BUCKETS] = [
    "0us->1us",
    "1us->2us",
    "2us->4us",
    "4us->8us",
    "8us->16us",
    "16us->32us",
    "32us->64us",
    "64us->128us",
    "128us->256us",
    "256us->512us",
    "512us->1ms",
    "1ms->2ms",
    "2ms->4ms",
    "4ms->8ms",
    "8ms->16ms",
    "16ms->32ms",
    "32ms->65ms",
    "65ms->131ms",
    "131ms->262ms",
    "262ms->524ms",
    "524ms->1s",
    "1s->2s",
    "2s->4s",
    "4s->+Inf",
];

/// Creates the chart the first time, and gives it the counters.
pub fn update(chart: &mut DynChart, cx: &Cx<'_>, counts: &Histogram) {
    let dims = NAMES.iter().zip(counts);
    chart.update(
        cx,
        dims.map(|(name, count)| dyn_dim(name).incremental(*count)),
    );
}
