// SPDX-License-Identifier: GPL-3.0-or-later
//! Starting and ending the collectors of a dimension.

use std::sync::{Arc, atomic::Ordering};

use nd_base::{DbMode, Microseconds, Seconds, StoragePoint};
use nd_storage::{MetricGroup, Sample};

use crate::{Chart, ChartCollection, ChartFlags, DimensionCollection, HostTier, TierCollection};

/// The longest interval of a chart, and of a tier.
pub(crate) const MAX_UPDATE_EVERY: u32 = i32::MAX.cast_unsigned();

/// None when it is longer than the engines can keep: such a tier gets nothing.
pub(crate) fn tier_update_every(update_every: u32, grouping: u32) -> Option<u32> {
    update_every
        .checked_mul(grouping)
        .filter(|every| (1..=MAX_UPDATE_EVERY).contains(every))
}

/// A tier that cannot keep the chart has a collector too, as if the chart were collected every second.
pub(super) fn collector_update_every(update_every: u32, grouping: u32) -> u32 {
    tier_update_every(update_every, grouping).unwrap_or(grouping)
}

impl TierCollection {
    /// `modulo` is that of the chart.
    pub(super) fn new(tier: &HostTier, update_every: u32, modulo: u16) -> Self {
        let every = tier_update_every(update_every, tier.grouping)
            .and_then(|every| u16::try_from(every).ok())
            .unwrap_or(u16::MAX);
        Self {
            collector: None,
            grouping: tier.grouping,
            next_end_time: 0,
            building: StoragePoint::UNSET,
            completed_until: 0,
            completed: (tier.grouping > 1).then(|| Box::new(StoragePoint::UNSET)),
            flush_modulo: (modulo % every).saturating_add(1),
        }
    }
    /// The point that is complete but waits for its turn. True when there was one.
    pub(crate) fn store_completed(&mut self) -> bool {
        let end = std::mem::take(&mut self.completed_until);
        if end == 0 {
            return false;
        }
        if let (Some(collector), Some(point)) = (&mut self.collector, &self.completed) {
            collector.store(Sample {
                end_time: microseconds(end),
                sum: point.sum,
                min: point.min,
                max: point.max,
                count: point.count,
                anomaly_count: point.anomaly_count,
                flags: point.flags,
            });
        }
        true
    }
}

/// Zero for times before the epoch.
pub(crate) fn microseconds(time: Seconds) -> Microseconds {
    Microseconds::try_from(time)
        .unwrap_or(0)
        .saturating_mul(1_000_000)
}

impl DimensionCollection {
    /// Starts those that do not run. A metric has one collector at a time, and all metrics of a chart are collected under
    /// its lock, so only one that ended can be started again.
    pub(super) fn start_collectors(&mut self, update_every: u32, groups: &[Arc<dyn MetricGroup>]) {
        let metrics = &self.dimension.metrics;
        for ((tier, metric), group) in self.tiers.iter_mut().zip(metrics).zip(groups) {
            tier.collector.get_or_insert_with(|| {
                metric.collect(collector_update_every(update_every, tier.grouping), group)
            });
        }
    }
    /// True when a database on disk still has samples, so the identity must be kept. Points of higher tiers that are not
    /// complete are not stored: backfilling makes them again.
    pub(crate) fn finish_collectors(&mut self, mode: DbMode) -> bool {
        let mut has_retention = false;
        for (index, (tier, metric)) in self
            .tiers
            .iter_mut()
            .zip(&self.dimension.metrics)
            .enumerate()
        {
            tier.store_completed();
            let has_samples = match tier.collector.take() {
                Some(collector) => collector.finish(),
                None => metric.retention().is_some(),
            };
            has_retention |= has_samples && (index > 0 || mode == DbMode::DbEngine);
        }
        has_retention
    }
}

impl ChartCollection {
    /// True when it changed. Intervals that no engine can keep are ignored.
    pub(crate) fn follow_update_every(&mut self, chart: &Chart, update_every: u32) -> bool {
        if !(1..=MAX_UPDATE_EVERY).contains(&update_every)
            || chart.update_every.swap(update_every, Ordering::Relaxed) == update_every
        {
            return false;
        }
        for tier in self.dimensions.iter_mut().flat_map(|d| &mut d.tiers) {
            if let Some(collector) = &mut tier.collector {
                match tier_update_every(update_every, tier.grouping) {
                    Some(every) => collector.set_update_every(every),
                    None => collector.flush(),
                }
            }
        }
        true
    }
}

impl Chart {
    /// Tells the host how often this chart is collected. See [`crate::Host::shortest_interval`].
    pub(crate) fn show_interval(&self) {
        let Some(host) = self.host.upgrade() else {
            return;
        };
        if !self.flags().contains(ChartFlags::OBSOLETE) {
            host.shortest_interval
                .fetch_min(self.update_every(), Ordering::Relaxed);
        }
    }
}
