// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{Arc, atomic::Ordering};

use nd_base::{Algorithm, Microseconds, Seconds, SnFlags};

use super::{
    AfterUnlock, LATEST, MAX_UPDATE_EVERY, Now, Refused, UnknownDimension, is_valid_time,
    microseconds,
};
use crate::{Chart, ChartFlags, Collected, Dimension, OwnedCollectionGuard};

/// Old points of a chart that a child sends, one point in time after the other. Nothing of it goes on to a parent, and an
/// obsolete chart stays obsolete.
pub struct Replication {
    collection: OwnedCollectionGuard,
    /// The end of the point that is being received. None before the first one, and after one with invalid times.
    end: Option<Seconds>,
    /// The point is so far before the chart that a clock was set back, if it has a sample that its dimension lacks. A child
    /// that stays ahead of us sends again what we have, and that must not move the chart.
    may_be_set_back: bool,
    now: Now,
    after: AfterUnlock,
}

/// What the collection of a dimension at the child had after its last point, so that collection can go on here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplicatedState {
    pub last_collected_time: Microseconds,
    pub last_collected: Collected,
    pub last_calculated: f64,
    pub last_stored: f64,
}

impl Chart {
    /// Locks the chart for one answer to a replication request.
    pub fn begin_replication(self: &Arc<Self>, now: Now) -> Result<Replication, Refused> {
        let mut after = AfterUnlock::new(self)?;
        let collection = self.lock_collection_owned();
        self.check_collected()?;
        after.storing.update_every = self.update_every();
        Ok(Replication {
            collection,
            end: None,
            may_be_set_back: false,
            now,
            after,
        })
    }
}

impl Replication {
    /// The values that follow are of the point from `start` to `end`, which also sets the interval of the chart. Times after
    /// the clock of the child, or after ours when it did not send its clock, are refused. Values and states that follow a
    /// refused point are ignored.
    pub fn point(
        &mut self,
        start: Seconds,
        end: Seconds,
        child_now: Option<Seconds>,
    ) -> Result<(), Refused> {
        let every = Seconds::from(self.after.storing.update_every);
        let latest = match child_now {
            Some(now) if now > 0 => now.saturating_add(every + 1),
            _ => self.now.wall_seconds().saturating_add(every + 5),
        };
        let valid = 0 < start && start < end && end < latest && is_valid_time(end);
        self.end = valid.then_some(end);
        if !valid {
            return Err(Refused::InvalidTime);
        }
        self.change_update_every(end - start);
        self.may_be_set_back = self.collection.is_set_back(microseconds(end), self.now);
        if !self.may_be_set_back {
            self.collection.point_at(&self.after.chart, end);
        }
        Ok(())
    }

    /// NaN is a gap.
    pub fn store(
        &mut self,
        dimension: &Dimension,
        value: f64,
        flags: SnFlags,
    ) -> Result<(), UnknownDimension> {
        let Some(end) = self.end else {
            return Ok(());
        };
        let mut state = self.collection.known(dimension)?;
        let time = microseconds(end);
        // a new dimension has nothing that is ahead
        if self.may_be_set_back && state.last_collected_time > time {
            self.may_be_set_back = false;
            let chart = &self.after.chart;
            self.collection
                .set_back(chart, time, self.now, &mut self.after.storing);
            self.collection.point_at(chart, end);
            state = self.collection.known(dimension)?;
        }
        let (value, flags) = if value.is_finite() {
            (value, SnFlags(flags.0 & SnFlags::USER.0))
        } else {
            (f64::NAN, SnFlags::NONE)
        };
        let is_counter = dimension.info().algorithm == Algorithm::Incremental;
        state.store(&mut self.after.storing, is_counter, end, value, flags);
        state.last_collected_time = time;
        state.counter = state.counter.saturating_add(1);
        state.publish();
        self.after.collected = true;
        Ok(())
    }

    /// Its times only move forward.
    pub fn restore_dimension(
        &mut self,
        dimension: &Dimension,
        from: ReplicatedState,
    ) -> Result<(), UnknownDimension> {
        if self.end.is_none() {
            return Ok(());
        }
        let state = self.collection.known(dimension)?;
        state.last_collected_time = state
            .last_collected_time
            .max(from.last_collected_time.min(LATEST));
        state.lane.set_last(from.last_collected);
        state.last_calculated = from.last_calculated;
        state.last_stored = from.last_stored;
        state.previous_missing = false;
        state.publish();
        Ok(())
    }

    /// The clocks of the chart at the child. They only move forward.
    pub fn restore_chart(&mut self, last_collected: Microseconds, last_updated: Microseconds) {
        if self.end.is_none() {
            return;
        }
        let collection = &mut *self.collection;
        if last_collected <= LATEST {
            collection.last_collected = collection.last_collected.max(last_collected);
        }
        if last_updated <= LATEST {
            let updated = collection.last_updated.max(last_updated);
            collection.set_last_updated(&self.after.chart, updated);
        }
        collection.count_update();
    }

    /// More will follow in another answer.
    pub fn finish(mut self) {
        self.after.replicated = true;
        self.collection.count_update();
    }

    /// The child has no older points: it sends new ones from now on. The replication of the chart is finished, by its flags
    /// too. `sample_age` is how old the last point of the child is by its clock.
    pub fn finish_and_go_live(mut self, update_every: Seconds, sample_age: Seconds) {
        self.after.replicated = true;
        self.change_update_every(update_every);
        self.collection.count_update();

        // Negative when the point is older than the boot of this host. Zero stands for none.
        let arrival = match self.now.since_boot.saturating_sub(sample_age.max(0)) {
            0 => -1,
            other => other,
        };
        let chart = &self.after.chart;
        let known = chart.last_arrival();
        if known == 0 || known < arrival {
            chart.last_arrival.store(arrival, Ordering::Relaxed);
        }
        chart.end_receiver_replication(ChartFlags::SYNC_CLOCK);
    }

    fn change_update_every(&mut self, update_every: Seconds) {
        // the chart keeps its interval when this one is not possible
        if let Some(every) = u32::try_from(update_every)
            .ok()
            .filter(|every| (1..=MAX_UPDATE_EVERY).contains(every))
        {
            if self
                .collection
                .follow_update_every(&self.after.chart, every)
            {
                self.after.chart.show_interval();
            }
            self.after.storing.update_every = every;
        }
    }
}
