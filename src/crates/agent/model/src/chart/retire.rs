// SPDX-License-Identifier: GPL-3.0-or-later
//! Obsolete, revive, clean up, remove. The rules against races are in the documentation of the crate.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use arc_swap::ArcSwap;
use nd_base::Seconds;
use parking_lot::MutexGuard;

use crate::{
    Chart, ChartCollection, ChartFlags, Dimension, DimensionCollection, DimensionFlags, Hooks,
    Host, HostFlags, Labels, collect::seconds,
};

/// What changed under the lock of a chart, to tell others after it.
#[derive(Default)]
pub(crate) struct Told {
    pub chart: bool,
    pub dimensions: Vec<Arc<Dimension>>,
}

impl Told {
    pub fn tell(&self, chart: &Arc<Chart>, hooks: &dyn Hooks) {
        if self.chart {
            hooks.chart_changed(chart);
        }
        for dimension in &self.dimensions {
            hooks.dimension_changed(chart, dimension);
        }
    }
}

/// True when the content changed.
pub(crate) fn change_labels(shared: &ArcSwap<Labels>, change: impl Fn(&mut Labels)) -> bool {
    let mut changed = false;
    shared.rcu(|known| {
        let mut labels = Labels::clone(known);
        change(&mut labels);
        changed = labels.version() != known.version();
        if changed {
            Arc::new(labels)
        } else {
            known.clone()
        }
    });
    changed
}

/// What the cleanup did to one chart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cleaned {
    pub chart: bool,
    pub dimensions: usize,
    /// Something obsolete stays for a later cleanup.
    pub charts_left: bool,
    pub dimensions_left: bool,
}

/// These need the collection lock of the chart. Whoever holds it calls [`Told::tell`] after unlocking.
impl Chart {
    /// Nothing changes when it is obsolete already.
    pub(crate) fn make_obsolete(&self, now: Seconds, told: &mut Told) {
        // A parent does not wait for the replication of an obsolete chart.
        let before = self.update_flags(
            ChartFlags::OBSOLETE | ChartFlags::SENDER_REPLICATION_FINISHED,
            ChartFlags::SENDER_REPLICATION_IN_PROGRESS,
        );
        if before.contains(ChartFlags::OBSOLETE) {
            return;
        }
        self.touch_accessed(now);
        self.version.fetch_add(1, Ordering::Relaxed);
        if let Some(host) = self.host.upgrade() {
            host.set_flags(HostFlags::PENDING_OBSOLETE_CHARTS);
        }
        told.chart = true;
    }
    /// Nothing changes when it is not obsolete.
    pub(crate) fn make_active(&self, now: Seconds, told: &mut Told) {
        if !self
            .clear_flags(ChartFlags::OBSOLETE)
            .contains(ChartFlags::OBSOLETE)
        {
            return;
        }
        self.touch_accessed(now);
        self.version.fetch_add(1, Ordering::Relaxed);
        told.chart = true;
    }
    pub(crate) fn make_dimension_obsolete(&self, dimension: &Arc<Dimension>, told: &mut Told) {
        if dimension
            .set_flags(DimensionFlags::OBSOLETE)
            .contains(DimensionFlags::OBSOLETE)
        {
            return;
        }
        self.set_flags(ChartFlags::OBSOLETE_DIMENSIONS);
        self.version.fetch_add(1, Ordering::Relaxed);
        if let Some(host) = self.host.upgrade() {
            host.set_flags(HostFlags::PENDING_OBSOLETE_DIMENSIONS);
        }
        told.dimensions.push(dimension.clone());
    }
    pub(crate) fn make_dimension_active(
        &self,
        collection: &mut ChartCollection,
        dimension: &Arc<Dimension>,
        now: Seconds,
        told: &mut Told,
    ) {
        if !dimension
            .clear_flags(DimensionFlags::OBSOLETE)
            .contains(DimensionFlags::OBSOLETE)
        {
            return;
        }
        let groups = std::mem::take(&mut collection.groups);
        if let Some(state) = collection.dimension_mut(dimension) {
            state.start_collectors(self.update_every(), &groups);
        }
        collection.groups = groups;
        self.touch_accessed(now);
        self.version.fetch_add(1, Ordering::Relaxed);
        told.dimensions.push(dimension.clone());
    }

    /// Removes those that `goes` chooses, in one pass, and returns how many.
    fn retire_dimensions(
        self: &Arc<Self>,
        collection: &mut ChartCollection,
        hooks: &dyn Hooks,
        goes: impl Fn(&DimensionCollection) -> bool,
    ) -> usize {
        let removed = collection.remove_dimensions(goes);
        if removed.is_empty() {
            return 0;
        }
        let ended: Vec<_> = removed
            .into_iter()
            .map(|mut state| {
                state.dimension.set_flags(DimensionFlags::REMOVED);
                // Before it leaves the index: a new dimension with this identity needs the metrics.
                let has_retention = state.finish_collectors(self.mode);
                (state.dimension, has_retention)
            })
            .collect();
        let is_live = |dimension: &Dimension| !dimension.flags().contains(DimensionFlags::REMOVED);
        self.dimensions.write().retain(|_, known| is_live(known));
        for (dimension, has_retention) in &ended {
            hooks.dimension_removed(self, dimension, *has_retention);
        }
        ended.len()
    }

    /// False when it was removed already.
    fn retire(
        self: &Arc<Self>,
        host: &Host,
        collection: &mut ChartCollection,
        hooks: &dyn Hooks,
    ) -> bool {
        let before = self.update_flags(
            ChartFlags::REMOVED
                | ChartFlags::COLLECTION_FINISHED
                | ChartFlags::RECEIVER_REPLICATION_FINISHED
                | ChartFlags::SENDER_REPLICATION_FINISHED,
            ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS
                | ChartFlags::SENDER_REPLICATION_IN_PROGRESS,
        );
        if before.contains(ChartFlags::REMOVED) {
            return false;
        }
        // Subsystems find the dimensions in the chart while they hear of its end.
        hooks.chart_removed(self);
        for mut state in std::mem::take(&mut collection.dimensions) {
            let dimension = &state.dimension.clone();
            dimension.set_flags(DimensionFlags::REMOVED);
            dimension.position.store(u32::MAX, Ordering::Relaxed);
            let has_retention = state.finish_collectors(self.mode);
            hooks.dimension_removed(self, dimension, has_retention);
        }
        self.dimensions.write().clear();
        collection.groups.clear();
        host.forget_chart(self);
        true
    }

    /// One chart of the periodic cleanup. It does not wait: a chart in use is looked at again the next time.
    pub(crate) fn clean_up(
        self: &Arc<Self>,
        host: &Host,
        now: Seconds,
        after: Seconds,
        hooks: &dyn Hooks,
    ) -> Cleaned {
        let mut done = Cleaned::default();
        let flags = self.flags();
        if !flags.intersects(ChartFlags::OBSOLETE | ChartFlags::OBSOLETE_DIMENSIONS) {
            return done;
        }
        let Some(mut collection) = self.collection.try_lock() else {
            done.charts_left = true;
            done.dimensions_left = true;
            return done;
        };
        // Only now nobody can revive it.
        let flags = self.flags();
        if flags.contains(ChartFlags::REMOVED) {
            return done;
        }
        if self.is_replicating() {
            done.charts_left = flags.contains(ChartFlags::OBSOLETE);
            done.dimensions_left = flags.contains(ChartFlags::OBSOLETE_DIMENSIONS);
            return done;
        }
        // The clock jumped forward and back: the age starts now.
        if self.last_accessed() > now {
            self.touch_accessed(now);
        }
        // Nor can samples of that time keep the chart until the clock gets there.
        let is_old =
            |time: Seconds| time.saturating_add(after) < now || time > now.saturating_add(after);
        if flags.contains(ChartFlags::OBSOLETE) {
            if is_old(self.last_accessed())
                && is_old(seconds(collection.last_updated))
                && is_old(seconds(collection.last_collected))
            {
                done.dimensions = collection.dimensions.len();
                done.chart = self.retire(host, &mut collection, hooks);
                return done;
            }
            done.charts_left = true;
        }
        if flags.contains(ChartFlags::OBSOLETE_DIMENSIONS) {
            self.clear_flags(ChartFlags::OBSOLETE_DIMENSIONS);
            let is_obsolete = |state: &DimensionCollection| {
                state.dimension.flags().contains(DimensionFlags::OBSOLETE)
            };
            done.dimensions = self.retire_dimensions(&mut collection, hooks, |state| {
                is_obsolete(state) && is_old(seconds(state.last_collected_time))
            });
            if collection.dimensions.iter().any(is_obsolete) {
                self.set_flags(ChartFlags::OBSOLETE_DIMENSIONS);
                done.dimensions_left = true;
            }
        }
        done
    }
}

/// These lock the chart: do not call them with it locked.
impl Chart {
    /// Not there for viewers any more, until it is defined or collected again. The cleanup removes it after a while.
    pub fn set_obsolete(self: &Arc<Self>, now: Seconds) {
        self.change_life(|chart, _, told| chart.make_obsolete(now, told));
    }
    /// The same, but gives up when somebody has the chart locked until then.
    pub(crate) fn try_set_obsolete(self: &Arc<Self>, now: Seconds, until: Instant) -> bool {
        if self.flags().contains(ChartFlags::OBSOLETE) {
            return true;
        }
        let Some(collection) = self.collection.try_lock_until(until) else {
            return false;
        };
        self.change_locked(collection, |chart, _, told| chart.make_obsolete(now, told));
        true
    }
    /// The child that sent old points is gone, or sends new ones now. In C `rrdhost_receiver_replication_release()`.
    pub(crate) fn end_receiver_replication(&self, also_clear: ChartFlags) {
        self.update_flags(
            ChartFlags::RECEIVER_REPLICATION_FINISHED,
            ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS | also_clear,
        );
    }
    /// False when it was removed: define it again.
    pub fn revive(self: &Arc<Self>, now: Seconds) -> bool {
        self.change_life(|chart, _, told| chart.make_active(now, told))
    }
    pub fn set_dimension_obsolete(self: &Arc<Self>, dimension: &Arc<Dimension>) {
        self.change_life(|chart, collection, told| {
            if collection.dimension_mut(dimension).is_some() {
                chart.make_dimension_obsolete(dimension, told);
            }
        });
    }
    /// False when it was removed: define it again.
    pub fn revive_dimension(self: &Arc<Self>, dimension: &Arc<Dimension>, now: Seconds) -> bool {
        let mut is_known = false;
        self.change_life(|chart, collection, told| {
            is_known = collection.dimension_mut(dimension).is_some();
            if is_known {
                chart.make_dimension_active(collection, dimension, now, told);
            }
        });
        is_known
    }

    fn change_life(
        self: &Arc<Self>,
        change: impl FnOnce(&Self, &mut ChartCollection, &mut Told),
    ) -> bool {
        self.change_locked(self.lock_collection(), change)
    }
    /// Unlocks the chart before it tells others.
    fn change_locked(
        self: &Arc<Self>,
        mut collection: MutexGuard<'_, ChartCollection>,
        change: impl FnOnce(&Self, &mut ChartCollection, &mut Told),
    ) -> bool {
        if self.flags().contains(ChartFlags::REMOVED) {
            return false;
        }
        let mut told = Told::default();
        change(self, &mut collection, &mut told);
        drop(collection);
        if let Some(hosts) = self.host.upgrade().and_then(|host| host.hosts.upgrade()) {
            told.tell(self, &*hosts.hooks);
        }
        true
    }

    /// At once, whatever its age. False when it was removed already.
    pub fn remove(self: &Arc<Self>) -> bool {
        self.with_owners(|host, hooks| {
            let mut collection = self.lock_collection();
            self.retire(host, &mut collection, hooks)
        })
    }
    /// At once, whatever its age. False when it was removed already.
    pub fn remove_dimension(self: &Arc<Self>, dimension: &Arc<Dimension>) -> bool {
        self.with_owners(|_, hooks| {
            let mut collection = self.lock_collection();
            let is_it = |state: &DimensionCollection| Arc::ptr_eq(&state.dimension, dimension);
            self.retire_dimensions(&mut collection, hooks, is_it) != 0
        })
    }
    /// Without its host a chart is in no index, so there is nothing to remove.
    fn with_owners(&self, remove: impl FnOnce(&Host, &dyn Hooks) -> bool) -> bool {
        let Some(host) = self.host.upgrade() else {
            return false;
        };
        match host.hosts.upgrade() {
            Some(hosts) => remove(&host, &*hosts.hooks),
            None => remove(&host, &()),
        }
    }
}
