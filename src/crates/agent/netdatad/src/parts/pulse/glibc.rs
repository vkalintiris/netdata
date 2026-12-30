// SPDX-License-Identifier: GPL-3.0-or-later
//! What the memory allocator of glibc holds, a chart of `[pulse] extended`.

use std::time::Duration;

use nd_base::{Algorithm, ChartType};
use nd_collect::{ChartSink, ChartSpec, DimensionSpec, Sink};

use crate::sys;

const SPEC: ChartSpec<'_> = ChartSpec {
    type_id: "netdata",
    id: "glibc_mallinfo2",
    name: "",
    context: "",
    family: "Memory Usage",
    title: "Glibc Mallinfo2 Memory Distribution",
    units: "bytes",
    plugin: "netdata",
    module: "pulse",
    priority: 130_130,
    kind: ChartType::Stacked,
    update_every: 0,
    labels: &[],
};
const DIMENSIONS: [&str; 4] = [
    "unused releasable",
    "unused fragments",
    "used arena",
    "used mmap",
];

pub struct Glibc {
    every: u32,
    /// The uptime of the last sample.
    last: Option<Duration>,
    chart: Option<Box<dyn ChartSink>>,
}

impl Glibc {
    /// `every` is a multiple of how often [`collect`](Self::collect) is called.
    pub fn new(every: u32) -> Self {
        Self {
            every,
            last: None,
            chart: None,
        }
    }

    /// Takes a sample when it is time: glibc looks at every free piece of memory for it, and holds its lock meanwhile.
    pub fn collect(&mut self, sink: &dyn Sink, uptime: Duration) {
        // half a second less, as no two calls are exactly so far apart
        let interval = Duration::from_secs(self.every.into()) - Duration::from_millis(500);
        if self
            .last
            .is_some_and(|last| uptime.saturating_sub(last) < interval)
        {
            return;
        }
        // where there is no such allocator there is no chart
        let Some(held) = sys::allocator() else {
            return;
        };
        self.last = Some(uptime);
        let values = [
            held.releasable,
            held.free.saturating_sub(held.releasable),
            held.arenas.saturating_sub(held.free),
            held.mapped,
        ]
        .map(|bytes| i64::try_from(bytes).ok());
        for _ in 0..2 {
            let chart = self.chart.get_or_insert_with(|| {
                let mut chart = sink.chart(&ChartSpec {
                    update_every: self.every,
                    ..SPEC
                });
                for id in DIMENSIONS {
                    chart.add_dimension(&DimensionSpec {
                        id,
                        name: "",
                        algorithm: Algorithm::Absolute,
                        multiplier: 1,
                        divisor: 1,
                        hidden: false,
                    });
                }
                chart
            });
            if chart.update(&values).is_ok() {
                return;
            }
            // it was removed: made again once
            self.chart = None;
        }
    }
}
