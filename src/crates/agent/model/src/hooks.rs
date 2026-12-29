// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Microseconds, Seconds, SnFlags};
use uuid::Uuid;

use crate::{Chart, Dimension, Host};

/// What the model tells and asks the subsystems above it. The daemon gives one implementation that calls contexts,
/// machine learning, health, streaming and metadata in the order the C daemon does. The defaults do nothing, for tests.
///
/// Hooks named `collect_*` run with the collection lock of the chart held: they must not wait, nor touch the
/// collection of any chart.
#[expect(unused_variables, reason = "the names document the arguments")]
pub trait Hooks: Send + Sync {
    /// The identity a chart had before, so that its history goes on.
    fn known_chart(&self, host: &Host, id: &str) -> Option<Uuid> {
        None
    }
    /// The identity a dimension had before, so that its history goes on.
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        None
    }

    fn host_changed(&self, host: &Arc<Host>) {}
    fn host_removed(&self, host: &Arc<Host>) {}
    /// Created, revived, made obsolete, or described differently.
    fn chart_changed(&self, chart: &Arc<Chart>) {}
    fn chart_removed(&self, chart: &Arc<Chart>) {}
    /// Created, revived, made obsolete, or described differently.
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {}
    /// `has_retention` tells whether its identity must stay in the metadata.
    fn dimension_removed(
        &self,
        chart: &Arc<Chart>,
        dimension: &Arc<Dimension>,
        has_retention: bool,
    ) {
    }

    /// Before the points of an update are stored.
    fn collect_begin(&self, chart: &Chart, now: Microseconds) {}
    /// For each value about to be stored in tier 0; the answer is its anomaly bit.
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        time: Seconds,
        value: f64,
        exists: bool,
    ) -> bool {
        false
    }
    /// For each point stored in tier 0, to stream it.
    fn collect_stored(&self, dimension: &Dimension, end_time: Seconds, value: f64, flags: SnFlags) {
    }
    /// After all points of an update are stored.
    fn collect_end(&self, chart: &Chart, now: Microseconds) {}
}

/// Hooks that do nothing.
impl Hooks for () {}
