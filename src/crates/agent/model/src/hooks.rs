// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Microseconds, Seconds, SnFlags};
use uuid::Uuid;

use crate::{Chart, ChartCollection, Dimension, DimensionCollection, Host, HostData};

/// What the model tells and asks the subsystems above it. The daemon gives one implementation that calls contexts,
/// machine learning, health, streaming and metadata in the order the C daemon does. The defaults do nothing, for tests.
///
/// Hooks named `collect_*`, [`Self::chart_removed`] and [`Self::dimension_removed`] run with the collection lock of the
/// chart held: they must not wait, nor lock the collection of any chart. So a removal is told before an object with the
/// same identity can exist. All others run without any lock of the model; collection calls them after it unlocked the
/// chart.
///
/// Because of that a change can be told after the removal of the object, also of a host. Whoever adds an object to a list of
/// its own does it under its own lock, and there looks for the flag `REMOVED` first: it is set before the removal is told.
#[expect(unused_variables, reason = "the names document the arguments")]
pub trait Hooks: Send + Sync {
    /// The identity a chart had before in the same context, so that its history goes on.
    fn known_chart(&self, host: &Host, id: &str, context: &str) -> Option<Uuid> {
        None
    }
    /// The identity a dimension had before, so that its history goes on.
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        None
    }

    /// Created or described differently.
    fn host_changed(&self, host: &Arc<Host>) {}
    /// Its collection ended for good, and its charts are about to go. Subsystems finish their work on it, in the order that
    /// the daemon decides; this may wait. The host stays known, without charts.
    fn host_archiving(&self, host: &Arc<Host>) {}
    /// An archived host is about to be collected again, and has its new description. It counts as archived until this ends,
    /// so nobody defines a chart before the subsystems are ready. This may wait.
    fn host_revived(&self, host: &Arc<Host>) {}
    fn host_variable_changed(&self, host: &Host, name: &str, value: f64) {}
    /// It was archived before and leaves the index next. `replaced` when a host with this identity takes its place, so
    /// nothing may be forgotten: it only needs other storage.
    fn host_removed(&self, host: &Arc<Host>, replaced: bool) {}
    /// A virtual node takes the place of a child with the same identity: end the connection of the child. Return when
    /// [`Host::detach`] is done, or when it takes too long: then the plugin is told to try again. No child can attach
    /// meanwhile.
    fn disconnect_child(&self, host: &Arc<Host>) {}
    /// What the subsystems know of a host. It is asked for reports, and before a host is archived or deleted.
    fn host_data(&self, host: &Host) -> HostData {
        HostData::default()
    }
    /// Created, revived, made obsolete, or described differently.
    fn chart_changed(&self, chart: &Arc<Chart>) {}
    /// It still has its dimensions. [`Self::dimension_removed`] follows for each.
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

    /// Before the chart is locked for an update. The answer gets everything of the update that goes to a parent.
    fn update_stream(
        &self,
        chart: &Arc<Chart>,
        now: Microseconds,
    ) -> Option<Box<dyn UpdateStream>> {
        None
    }

    /// Before the values of one point in time are stored. An update after missed ones stores several points.
    fn collect_point_begin(&self, chart: &Chart) {}
    /// For each value about to be stored in tier 0, and each gap. Whether it is anomalous; `None` when nothing judges
    /// the chart, so that what a sender said about the value stays.
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        time: Seconds,
        value: f64,
        exists: bool,
    ) -> Option<bool> {
        None
    }
    /// Instead of [`Self::collect_is_anomalous`], when the child already decided.
    fn collect_received_anomaly(&self, dimension: &Dimension, anomalous: bool) {}
    /// After the values of one point in time were stored: the dimensions that got one, or a gap. It comes once for a chart,
    /// so it is the place for whoever only wants to know who is collected. Not for points of the past, from replication. The
    /// collection lock of the chart is held: an implementation may lock only what nobody holds while it waits for a collection.
    fn collect_stored(&self, chart: &Chart, dimensions: &mut dyn Iterator<Item = &Dimension>) {}
    fn collect_point_end(&self, chart: &Chart) {}

    /// With the chart unlocked, when the retention of its metrics changed in a way that no other hook tells: an answer to
    /// a replication request may have added samples of the past, or the chart started again after a clock was set back.
    fn chart_replicated(&self, chart: &Arc<Chart>) {}
}

/// Sends one update of one chart to a parent. Samples that a child replicates do not come here. It is `Send` because it
/// is kept in the chart, which threads share.
#[expect(unused_variables, reason = "the names document the arguments")]
pub trait UpdateStream: Send {
    /// The values as collected, before interpolation, for parents that interpolate themselves. After a `reset` the time
    /// since the last update means nothing.
    fn collected(&mut self, chart: &Chart, state: &ChartCollection, reset: bool) {}
    /// A value stored in tier 0. `state` still has the collected value of the update before as `last`.
    fn stored(
        &mut self,
        chart: &Chart,
        state: &DimensionCollection,
        end_time: Microseconds,
        value: f64,
        flags: SnFlags,
    ) {
    }
    /// After the chart was unlocked, also when the update was refused.
    fn finish(self: Box<Self>, chart: &Chart) {}
}

/// Hooks that do nothing.
impl Hooks for () {}
