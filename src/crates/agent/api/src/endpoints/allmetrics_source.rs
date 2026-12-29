// SPDX-License-Identifier: GPL-3.0-or-later
//! Metrics that run out when nobody wants them any more, so that an exporter, which knows nothing of clients, ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use nd_exporting::{Alert, Chart, ChartInfo, Host, HostInfo, Label, Source};

/// About what a dimension adds to the answer.
const LINE: usize = 250;

/// Shared by everything that is read for one answer.
#[derive(Default)]
pub(super) struct Reading {
    pub stop: AtomicBool,
    dimensions: AtomicUsize,
}

impl Reading {
    /// About how large the answer is by now.
    pub fn bytes(&self) -> usize {
        self.dimensions.load(Relaxed).saturating_mul(LINE)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

/// A source, host or chart that is being read.
pub(super) struct Read<T> {
    pub of: T,
    pub reading: Arc<Reading>,
}

fn all<T>(of: Vec<T>, reading: &Arc<Reading>) -> Vec<Read<T>> {
    let read = |of| Read {
        of,
        reading: reading.clone(),
    };
    of.into_iter().map(read).collect()
}

impl<S: Source> Source for Read<Arc<S>> {
    type Host = Read<S::Host>;

    fn hosts(&self) -> Vec<Self::Host> {
        all(self.of.hosts(), &self.reading)
    }
}

impl<H: Host> Host for Read<H> {
    type Chart = Read<H::Chart>;

    fn info(&self) -> HostInfo<'_> {
        self.of.info()
    }

    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        self.of.labels(visit);
    }

    fn variables(&self) -> Vec<(String, f64)> {
        self.of.variables()
    }

    fn charts(&self) -> Vec<Self::Chart> {
        if self.reading.stopped() {
            return Vec::new();
        }
        all(self.of.charts(), &self.reading)
    }

    fn alerts(&self) -> Vec<Alert> {
        self.of.alerts()
    }
}

impl<C: Chart> Chart for Read<C> {
    type Dimension = C::Dimension;

    fn info(&self) -> ChartInfo<'_> {
        let info = self.of.info();
        if self.reading.stopped() {
            // filters look at the names, which costs time
            return ChartInfo {
                id: "",
                name: "",
                obsolete: true,
                ..info
            };
        }
        info
    }

    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        self.of.labels(visit);
    }

    fn dimensions(&self) -> Vec<Self::Dimension> {
        if self.reading.stopped() {
            return Vec::new();
        }
        let dimensions = self.of.dimensions();
        self.reading.dimensions.fetch_add(dimensions.len(), Relaxed);
        dimensions
    }
}
