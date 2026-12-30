// SPDX-License-Identifier: GPL-3.0-or-later
use std::{cell::Cell, sync::Arc};

use nd_base::{Microseconds, SnFlags};

use super::{
    AfterUnlock, LATEST, Now, Refused, SECOND, UnknownDimension,
    calculate::{Row, calculate},
    seconds,
};
use crate::{
    Chart, ChartCollection, ChartFlags, Collected, Dimension, DimensionCollection, Hooks,
    OwnedCollectionGuard,
};

/// A chart that got no sample for this many intervals starts again.
const MIN_INTERVALS_KEPT: u32 = 60;
/// A chart further behind the clock than this many intervals follows the clock, not its collector.
const MAX_INTERVALS_BEHIND: u64 = 5;

/// How far the clock of the chart moves with an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    /// The samples were read when the update began. This is for collectors inside the daemon.
    Now,
    /// The samples were read at this time, by the clock of their collector. An update that is not newer than the last one is
    /// ignored.
    At(Microseconds),
    /// The collector measured the time since its last update; zero when it did not. An update is ignored when the clock
    /// stepped back since the last one, unless the time is trusted.
    After {
        elapsed: Microseconds,
        /// Do not compare it with the clock.
        trusted: bool,
        /// When the samples were read. It places only the first update of the chart.
        at: Option<Microseconds>,
    },
}

/// Samples of the dimensions of a chart, all read at the same moment. Without [`finish`](Self::finish) they are forgotten.
pub struct Update {
    pending: Pending,
    now: Now,
    after: AfterUnlock,
}

struct Pending {
    collection: OwnedCollectionGuard,
    any: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.any {
            return;
        }
        for state in self.collection.dimensions.iter_mut().filter(|s| s.updated) {
            state.clear_update();
            state.counter = state.counter.saturating_sub(1);
        }
    }
}

impl Chart {
    /// Locks the chart for one update.
    pub fn begin_update(self: &Arc<Self>, now: Now) -> Result<Update, Refused> {
        let mut after = AfterUnlock::new(self)?;
        after.stream = after.hooks().update_stream(self, now.wall);
        let collection = self.lock_collection_owned();
        self.check_collected()?;
        after.storing.update_every = self.update_every();
        Ok(Update {
            pending: Pending {
                collection,
                any: false,
            },
            now,
            after,
        })
    }
}

impl Update {
    /// A dimension without a value gets a gap. So does one with a value that is not a finite number.
    pub fn set(
        &mut self,
        dimension: &Dimension,
        value: impl Into<Collected>,
    ) -> Result<(), UnknownDimension> {
        let state = self.pending.collection.known(dimension)?;
        let value = value.into();
        if matches!(value, Collected::Float(value) if !value.is_finite()) {
            return Ok(());
        }
        state.lane.set(value);
        if !state.updated {
            state.updated = true;
            state.counter = state.counter.saturating_add(1);
            self.pending.any = true;
        }
        Ok(())
    }

    /// Stores the points that are due. False when the update was not newer than the chart: then nothing changed.
    pub fn finish(mut self, timing: Timing) -> bool {
        let collection = &mut *self.pending.collection;
        let after = &mut self.after;
        let chart = &*after.chart;
        let step = Microseconds::from(chart.update_every().max(1)) * SECOND;

        let now = match timing {
            Timing::Now => self.now.wall,
            Timing::At(at) => at,
            Timing::After { at, .. } => at.unwrap_or(self.now.wall),
        }
        .min(LATEST);
        if collection.is_set_back(now, self.now) {
            // the first point can end at the start of the interval that `now` is in
            let start = now - now % step;
            collection.set_back(chart, start, self.now, &mut after.storing);
        }
        match timing {
            Timing::Now | Timing::At(_) => {
                if collection.last_collected != 0 && now <= collection.last_collected {
                    // When our clock is behind too, it stepped back. Counters grew in the meantime, and all of that would
                    // go to the next point.
                    collection.restart_rates |= self.now.wall <= collection.last_collected;
                    return false;
                }
                collection.since_last_update = collection.elapsed(chart, step, now, 0, false);
            }
            Timing::After {
                elapsed, trusted, ..
            } if collection.counter_done != 0 => {
                let is_compared = !trusted || elapsed == 0;
                if is_compared && collection.clock_stepped_back(step, self.now.wall, elapsed) {
                    // The chart waits for the clock. What counters grow meanwhile must not go to one point.
                    collection.restart_rates = true;
                    return false;
                }
                collection.since_last_update =
                    collection.elapsed(chart, step, self.now.wall, elapsed, trusted);
            }
            Timing::After { .. } => {}
        }

        if std::mem::take(&mut collection.restart_rates) {
            for state in &mut collection.dimensions {
                if !matches!(
                    state.dimension.info().algorithm,
                    nd_base::Algorithm::Absolute | nd_base::Algorithm::PercentOfAbsoluteRow
                ) {
                    state.counter = u32::from(state.updated);
                }
            }
        }

        let today = self.now.wall_seconds();
        chart.revive_collected(today, &mut after.told);
        collection.revive_dimensions(chart, today, &mut after.told, |state| state.updated);
        let (span, first, reset) =
            collection.advance_clocks(chart, step, now, &*after.chart.shared.hooks);
        collection.counter_done = collection.counter_done.saturating_add(1);
        chart.touch_arrival(self.now.since_boot);

        for state in collection.dimensions.iter_mut().filter(|s| s.updated) {
            state.last_collected_time = self.now.wall;
        }
        if let Some(stream) = &mut after.stream {
            stream.collected(chart, collection, reset);
        }

        // the same memory for all updates of this thread
        thread_local!(static ROWS: Cell<Vec<Row>> = const { Cell::new(Vec::new()) });
        let mut rows = ROWS.take();
        rows.clear();
        rows.extend(
            collection
                .dimensions
                .iter()
                .map(|state| Row::new(&state.dimension.info())),
        );
        calculate(&mut collection.dimensions, &mut rows);
        store_due_points(collection, &rows, span, after);

        for (state, row) in collection.dimensions.iter_mut().zip(&rows) {
            state.previous_missing = !state.updated;
            if state.updated {
                state.lane.keep_collected();
                if !row.is_counter() {
                    state.last_calculated = state.calculated;
                } else if !first {
                    state.last_calculated += state.calculated;
                }
                state.clear_update();
            }
            state.publish();
        }
        ROWS.set(rows);

        self.pending.any = false;
        collection.tell_of_new_times(after);
        true
    }
}

impl From<i64> for Collected {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}
impl From<f64> for Collected {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

/// The time between two updates, and the interval that ends in it.
struct Span {
    /// The update before.
    from: Microseconds,
    to: Microseconds,
    last_stored: Microseconds,
    next_slot: Microseconds,
    step: Microseconds,
    /// Points that are due are stored as gaps otherwise.
    store: bool,
}

impl ChartCollection {
    /// Whether the clock is further behind the chart than it can be without a step. A chart is up to half a second ahead by
    /// its alignment, and a little more when the measured times are too long. So it is no step when a late collector sends
    /// updates in quick succession: they only do not move the chart.
    fn clock_stepped_back(
        &self,
        step: Microseconds,
        now: Microseconds,
        elapsed: Microseconds,
    ) -> bool {
        // after a step, until the clock is there again
        if self.restart_rates && now <= self.last_collected {
            return true;
        }
        let usual = if elapsed == 0 { SECOND } else { step };
        now < self.last_collected && self.last_collected.saturating_add(elapsed) - now > usual
    }

    /// `given` is zero when the collector did not measure the time.
    fn elapsed(
        &self,
        chart: &Chart,
        step: Microseconds,
        now: Microseconds,
        given: Microseconds,
        trusted: bool,
    ) -> Microseconds {
        let sync = chart
            .clear_flags(ChartFlags::SYNC_CLOCK)
            .contains(ChartFlags::SYNC_CLOCK);
        if self.last_collected == 0 {
            return step;
        }
        let given = if sync { 0 } else { given };
        if trusted && given != 0 {
            return given;
        }
        match now.checked_sub(self.last_collected) {
            // the chart is ahead of the clock, and waits
            None => 0,
            Some(behind) if given == 0 || behind > step * MAX_INTERVALS_BEHIND => behind,
            Some(_) => given,
        }
    }

    /// Moves the clocks of the chart to this update. The answers are what to store, whether nothing came before this update,
    /// and whether what came before was dropped because it is too old.
    fn advance_clocks(
        &mut self,
        chart: &Chart,
        step: Microseconds,
        now: Microseconds,
        hooks: &dyn Hooks,
    ) -> (Span, bool, bool) {
        let store_first = chart.flags().contains(ChartFlags::STORE_FIRST);
        let align = |time: Microseconds| time - time % step;
        let half = if store_first { 0 } else { SECOND / 2 };
        let first_slot = |collected: Microseconds| {
            align(collected.saturating_sub(if store_first { step } else { 0 }))
        };
        let kept = u64::from(self.entries.max(MIN_INTERVALS_KEPT)).saturating_mul(step);
        let stored_kept = if chart.mode == nd_base::DbMode::DbEngine {
            kept
        } else {
            u64::from(self.entries).saturating_mul(step)
        };

        let mut reset = self.since_last_update > kept;
        let mut from = self.last_collected;
        if from != 0 && !reset {
            self.last_collected = from.saturating_add(self.since_last_update).min(LATEST);
            if self.last_updated == 0 {
                self.last_updated = first_slot(self.last_collected);
            }
            reset = self.last_collected.abs_diff(self.last_updated) > stored_kept;
        }
        let first = reset || self.counter_done == 0 || from == 0;
        if reset {
            tracing::debug!(
                chart = %&*chart.id,
                seconds = self.since_last_update / SECOND,
                "the chart was not updated for too long: its collection starts again"
            );
            self.restart(chart, now, hooks);
            self.dimensions.iter_mut().for_each(|state| state.flush());
        }
        if first {
            if reset || from == 0 {
                self.last_collected = align(now) + half;
                self.since_last_update = step;
                from = self.last_collected.saturating_sub(step);
            }
            self.last_updated = first_slot(self.last_collected);
        }
        let last_stored = self.last_updated;
        if first && store_first {
            from = last_stored;
        }
        let span = Span {
            from,
            to: self.last_collected,
            last_stored,
            next_slot: last_stored - last_stored % SECOND + step,
            step,
            store: !first || store_first,
        };
        (span, first, reset)
    }

    /// Drops what the collection carries from one update to the next. The samples of this update become the first ones. What
    /// is stored is left to the caller: an engine without pages forgets all of it with a flush.
    pub(super) fn restart(&mut self, chart: &Chart, now: Microseconds, hooks: &dyn Hooks) {
        self.counter = 0;
        self.counter_done = 0;
        self.current_entry = 0;
        hooks.collect_point_begin(chart);
        for state in &mut self.dimensions {
            state.counter = u32::from(state.updated);
            if !state.updated {
                state.last_collected_time = 0;
            }
            state.previous_missing = false;
            state.last_calculated = 0.0;
            state.last_stored = f64::NAN;
            // nothing is stored for the time in between, so this is how others learn of it
            hooks.collect_is_anomalous(&state.dimension, seconds(now), 0.0, false);
        }
        self.tell_stored(chart, hooks);
        hooks.collect_point_end(chart);
    }

    /// Every dimension got a value or a gap.
    fn tell_stored(&self, chart: &Chart, hooks: &dyn Hooks) {
        let all = self.dimensions.iter();
        hooks.collect_stored(chart, &mut all.map(|state| &*state.dimension));
    }
}

/// Spreads the values of an update over the intervals that ended since the update before.
fn store_due_points(
    collection: &mut ChartCollection,
    rows: &[Row],
    mut span: Span,
    after: &mut AfterUnlock,
) {
    let chart = &*after.chart;
    let hooks = &*after.chart.shared.hooks;

    // How many intervals this update has to fill. One that ends exactly now counts twice, as in C: it decides whether they
    // are gaps.
    let mut lost = span.to.saturating_sub(span.last_stored) / span.step
        + u64::from(span.to.is_multiple_of(span.step));

    while span.next_slot <= span.to {
        let slot = seconds(span.next_slot);
        let is_last = span.next_slot + span.step > span.to;
        let is_enough = lost < u64::from(chart.shared.gap_when_lost);
        hooks.collect_point_begin(chart);
        for (state, row) in collection.dimensions.iter_mut().zip(rows) {
            let value = if row.is_counter() {
                Some(state.take_rate(&span))
            } else {
                state.interpolate(&span, is_last)
            };
            let value = value.filter(|value| {
                span.store
                    && is_enough
                    && state.updated
                    && state.has_baseline()
                    && value.is_finite()
            });
            let mut flags = SnFlags::NONE;
            let anomalous = hooks.collect_is_anomalous(
                &state.dimension,
                slot,
                value.unwrap_or(0.0),
                value.is_some(),
            );
            if value.is_some() {
                if anomalous != Some(true) {
                    flags = flags.with(SnFlags::NOT_ANOMALOUS);
                }
                if row.reset {
                    flags = flags.with(SnFlags::RESET);
                }
            }
            let value = value.unwrap_or(f64::NAN);
            if let Some(stream) = &mut after.stream {
                stream.stored(chart, state, span.next_slot, value, flags);
            }
            state.store(&mut after.storing, row.is_counter(), slot, value, flags);
            if span.store {
                state.last_stored = value;
            }
        }
        collection.tell_stored(chart, hooks);
        hooks.collect_point_end(chart);

        collection.counter = collection.counter.saturating_add(1);
        collection.advance_entry();
        span.from = span.from.max(span.next_slot);
        span.last_stored = span.next_slot;
        span.next_slot += span.step;
        lost = lost.saturating_sub(1);
    }
    collection.set_last_updated(chart, span.last_stored);
}

impl Span {
    /// The part of the time between the updates that lies before the end of the interval.
    fn part(&self) -> f64 {
        if self.to <= self.from {
            return 1.0;
        }
        self.next_slot.saturating_sub(self.from) as f64 / (self.to - self.from) as f64
    }
}

impl DimensionCollection {
    /// The rate of a counter in the interval. It takes from the increase the part of this interval.
    fn take_rate(&mut self, span: &Span) -> f64 {
        let share = self.calculated * span.part();
        self.calculated -= share;
        let increase = share + std::mem::take(&mut self.last_calculated);
        increase / ((span.next_slot - span.last_stored) as f64 / SECOND as f64)
    }
    /// None when there is nothing to interpolate from: the last interval gets the value, those before it are gaps.
    fn interpolate(&self, span: &Span, is_last: bool) -> Option<f64> {
        if is_last {
            return Some(self.calculated);
        }
        (!self.previous_missing)
            .then(|| self.last_calculated + (self.calculated - self.last_calculated) * span.part())
    }
}
