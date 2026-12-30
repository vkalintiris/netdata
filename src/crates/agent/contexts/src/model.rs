// SPDX-License-Identifier: GPL-3.0-or-later
//! The hooks of the model, for a catalogue of its charts. Its objects keep their counterparts in the slot of contexts.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model::{Chart, ChartFlags, Dimension, DimensionFlags, HostData, HostTier, Labels, SlotId};
use nd_storage::Retention;
use uuid::Uuid;

use crate::{
    ChartDescription, DimensionDescription, Host, Instance, InstanceInfo, LiveChart, LiveDimension,
    Metric, Stored,
};

impl LiveChart for Chart {
    fn describe(&self) -> Option<ChartDescription> {
        let (flags, info) = (self.flags(), self.info());
        (!flags.contains(ChartFlags::REMOVED)).then(|| ChartDescription {
            id: self.id.clone(),
            context: info.context.clone(),
            info: InstanceInfo {
                uuid: self.uuid,
                name: info.name.clone(),
                title: info.title.clone(),
                units: info.units.clone(),
                family: info.family.clone(),
                chart_type: info.chart_type,
                priority: u32::try_from(info.priority).unwrap_or(0),
                update_every: self.update_every(),
                hidden: flags.contains(ChartFlags::HIDDEN),
            },
            obsolete: flags.contains(ChartFlags::OBSOLETE),
        })
    }
    fn labels(&self) -> Arc<Labels> {
        Chart::labels(self).clone()
    }
    fn instance(&self) -> Option<Arc<Instance<Self>>> {
        self.slots.get(SlotId::Contexts)
    }
    fn set_instance(&self, instance: Arc<Instance<Self>>) {
        self.slots.set(SlotId::Contexts, instance);
    }
    fn last_update(&self) -> Option<Seconds> {
        Some(self.last_updated()).filter(|time| *time != 0)
    }
}

impl LiveDimension<Chart> for Dimension {
    fn describe(&self) -> Option<DimensionDescription> {
        let (flags, info) = (self.flags(), self.info());
        (!flags.contains(DimensionFlags::REMOVED)).then(|| DimensionDescription {
            uuid: self.uuid,
            id: self.id.clone(),
            name: info.name.clone(),
            algorithm: info.algorithm,
            hidden: info.hidden,
            obsolete: flags.contains(DimensionFlags::OBSOLETE),
        })
    }
    fn metric(&self) -> Option<Arc<Metric<Chart>>> {
        self.slots.get(SlotId::Contexts)
    }
    fn set_metric(&self, metric: Arc<Metric<Chart>>) {
        self.slots.set(SlotId::Contexts, metric);
    }
}

/// Once, before the host gets its first chart.
pub fn attach_host(host: &nd_model::Host, contexts: Arc<Host<Chart>>) {
    host.slots.set(SlotId::Contexts, contexts);
}
pub fn host(host: &nd_model::Host) -> Option<Arc<Host<Chart>>> {
    host.slots.get(SlotId::Contexts)
}
fn host_of(chart: &Chart) -> Option<Arc<Host<Chart>>> {
    host(&*chart.host.upgrade()?)
}

/// The part of [`nd_model::Hooks::host_data`] that contexts know.
pub fn host_data(of: &nd_model::Host) -> HostData {
    let Some(host) = host(of) else {
        return HostData::default();
    };
    let counts = host.counts();
    HostData {
        retention: host.span().map(|span| Retention {
            first: span.first,
            last: span.last_at(host.now()),
        }),
        metrics: counts.within.metrics.into(),
        instances: counts.within.instances.into(),
        contexts: counts.contexts.into(),
        collected_metrics: counts.within.collected_metrics.into(),
        collected_instances: counts.within.collected_instances.into(),
        collected_contexts: counts.collected_contexts.into(),
        ..HostData::default()
    }
}

pub fn known_chart(of: &nd_model::Host, context: &str, id: &str) -> Option<Uuid> {
    host(of)?.open().known_chart(context, id)
}
pub fn known_dimension(chart: &Chart, id: &str) -> Option<Uuid> {
    host_of(chart)?
        .open()
        .known_dimension(&chart.info().context, &chart.id, chart.uuid, id)
}

pub fn chart_changed(chart: &Arc<Chart>) {
    if let Some(host) = host_of(chart) {
        host.open().chart_changed(chart);
    }
}
/// It waits only for short work on this chart, so it can run under the collection lock.
pub fn chart_removed(chart: &Arc<Chart>) {
    if let Some(host) = host_of(chart) {
        host.chart_removed(chart);
    }
}
pub fn dimension_changed(chart: &Arc<Chart>, dimension: &Dimension) {
    if chart.instance().is_none() {
        // The thread that made the chart did not tell yet, but others can find the chart already.
        chart_changed(chart);
    }
    if let Some(instance) = chart.instance() {
        instance.dimension_changed(chart, dimension);
    }
}
/// As [`chart_removed`].
pub fn dimension_removed(chart: &Chart, dimension: &Dimension) {
    if let Some(instance) = chart.instance() {
        instance.dimension_removed(dimension);
    }
}

/// For [`nd_model::Hooks::chart_replicated`]: the retention of its metrics is read again within a second.
pub fn chart_replicated(chart: &Chart) {
    if let Some(instance) = chart.instance() {
        instance.retention_changed();
    }
}

/// For [`nd_model::Hooks::collect_stored`]: the dimensions of a chart that got a value or a gap. A dimension that never had a
/// value is listed too while its chart is collected.
pub fn collect_stored<'a>(chart: &Chart, dimensions: impl Iterator<Item = &'a Dimension>) {
    let tell = |instance: &Instance<Chart>| {
        instance.sampled(|| dimensions.for_each(collect_sample));
    };
    chart.slots.with(SlotId::Contexts, tell);
}

/// For one dimension, when it is not worth to ask for its chart first.
#[inline]
pub fn collect_sample(dimension: &Dimension) {
    dimension
        .slots
        .with(SlotId::Contexts, |metric: &Metric<Chart>| metric.sampled());
}

/// What the tiers of a host have of a metric, for [`Backend::stored`](crate::Backend::stored).
pub fn stored(tiers: &[HostTier], metric: &Uuid) -> Option<Stored> {
    let mut all: Option<Stored> = None;
    for (at, tier) in tiers.iter().enumerate() {
        let Some(its) = tier.engine.retention(metric) else {
            continue;
        };
        if its.first == 0 {
            continue;
        }
        let all = all.get_or_insert(Stored {
            retention: its,
            in_tier0: at == 0,
        });
        all.retention.first = all.retention.first.min(its.first);
        all.retention.last = all.retention.last.max(its.last);
    }
    all
}
