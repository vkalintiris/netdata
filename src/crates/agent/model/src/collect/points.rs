// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Algorithm, Seconds, SnFlags};

use super::{AfterUnlock, Now, Refused, UnknownDimension, is_valid_time, microseconds};
use crate::{
    Chart, Collected, Dimension, DimensionCollection, DimensionFlags, OwnedCollectionGuard,
};

/// Who decides which points are anomalous.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anomalies {
    /// The flags of the points tell.
    Child,
    /// The flags are ignored: this daemon predicts.
    Here,
}

/// One finished point for the dimensions of a chart, from a child that interpolates. Drop it to abandon the rest of the
/// points: those stored stay.
pub struct PointUpdate {
    locked: Locked,
    now: Seconds,
    end: Seconds,
    after: AfterUnlock,
    anomalies: Anomalies,
}

/// Ends the point while the chart is still locked.
struct Locked {
    collection: OwnedCollectionGuard,
    chart: Arc<Chart>,
}

impl Drop for Locked {
    fn drop(&mut self) {
        let hooks = &*self.chart.shared.hooks;
        let stored = self.collection.dimensions.iter().filter(|s| s.updated);
        hooks.collect_stored(&self.chart, &mut stored.map(|s| &*s.dimension));
        for state in self.collection.dimensions.iter_mut().filter(|s| s.updated) {
            state.clear_update();
        }
        hooks.collect_point_end(&self.chart);
    }
}

impl Chart {
    /// Locks the chart for the points that end at `end`, in seconds of the child. `wall_clock` is when the child collected
    /// them, and goes on to the next parent. The interval of the chart follows the child.
    pub fn begin_points(
        self: &Arc<Self>,
        now: Now,
        update_every: u32,
        end: Seconds,
        wall_clock: Seconds,
        anomalies: Anomalies,
    ) -> Result<PointUpdate, Refused> {
        if !is_valid_time(end) {
            return Err(Refused::InvalidTime);
        }
        let mut after = AfterUnlock::new(self)?;
        after.stream = after.hooks().update_stream(self, microseconds(wall_clock));
        let mut collection = self.lock_collection_owned();
        self.check_collected()?;
        if collection.follow_update_every(self, update_every) {
            self.show_interval();
        }
        self.revive_collected(now.wall_seconds(), &mut after.told);
        after.storing.update_every = self.update_every();

        let time = microseconds(end);
        if collection.is_set_back(time, now) {
            collection.set_back(self, time, now, &mut after.storing);
        }
        after.hooks().collect_point_begin(self);
        collection.since_last_update = microseconds(end).saturating_sub(collection.last_collected);
        collection.point_at(self, end);
        self.touch_arrival(now.since_boot);
        Ok(PointUpdate {
            now: now.wall_seconds(),
            end,
            anomalies,
            locked: Locked {
                collection,
                chart: self.clone(),
            },
            after,
        })
    }
}

impl PointUpdate {
    /// NaN is a gap. `collected` is what the child sent with the value: the baseline for whoever continues the collection.
    pub fn store(
        &mut self,
        dimension: &Dimension,
        collected: Collected,
        value: f64,
        flags: SnFlags,
    ) -> Result<(), UnknownDimension> {
        let Self {
            locked,
            now,
            end,
            after,
            anomalies,
        } = self;
        let chart = &*after.chart;
        let hooks = &*after.chart.shared.hooks;
        if dimension.flags().contains(DimensionFlags::OBSOLETE) {
            let is_it = |state: &DimensionCollection| std::ptr::eq(&*state.dimension, dimension);
            locked
                .collection
                .revive_dimensions(chart, *now, &mut after.told, is_it);
        }
        let state = locked.collection.known(dimension)?;

        let is_gap = !value.is_finite();
        let mut flags = if is_gap {
            SnFlags::NONE
        } else {
            SnFlags(flags.0 & SnFlags::USER.0)
        };
        match anomalies {
            Anomalies::Child => {
                let anomalous = !is_gap && !flags.contains(SnFlags::NOT_ANOMALOUS);
                hooks.collect_received_anomaly(dimension, anomalous);
            }
            Anomalies::Here => {
                let shown = if is_gap { 0.0 } else { value };
                let anomalous = hooks.collect_is_anomalous(dimension, *end, shown, !is_gap);
                match anomalous {
                    Some(true) if !is_gap => flags = flags.without(SnFlags::NOT_ANOMALOUS),
                    Some(false) if !is_gap => flags = flags.with(SnFlags::NOT_ANOMALOUS),
                    _ => {}
                }
            }
        }
        let value = if is_gap { f64::NAN } else { value };

        state.lane.set(collected);
        state.lane.set_last(collected);
        if let Some(stream) = &mut after.stream {
            stream.stored(chart, state, microseconds(*end), value, flags);
        }
        let is_counter = dimension.info().algorithm == Algorithm::Incremental;
        state.store(&mut after.storing, is_counter, *end, value, flags);

        state.last_collected_time = microseconds(*end);
        state.last_stored = value;
        // where raw samples go on from here: a value to interpolate from, but nothing of a counter is left to store
        state.last_calculated = if is_gap || is_counter { 0.0 } else { value };
        state.previous_missing = is_gap;
        if !state.updated {
            state.counter = state.counter.saturating_add(1);
            state.updated = true;
        }
        state.publish();
        Ok(())
    }

    /// Unlocks the chart and tells the others.
    pub fn finish(mut self) {
        if let Some(stream) = &mut self.after.stream {
            stream.collected(&self.after.chart, &self.locked.collection, false);
        }
        self.locked.collection.tell_of_new_times(&mut self.after);
    }
}
