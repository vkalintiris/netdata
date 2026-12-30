// SPDX-License-Identifier: GPL-3.0-or-later
//! From collected samples to stored points. There are three ways to feed a chart, and each holds its collection lock while
//! it lives:
//!
//! - [`Chart::begin_update`]: samples as a collector reads them, at any moment. [`Update`] turns them into one point for each
//!   interval: it applies the algorithm of the dimension, finds counters that overflowed or were reset, and interpolates.
//! - [`Chart::begin_points`]: one finished point per dimension, from a child that interpolated already ([`PointUpdate`]).
//! - [`Chart::begin_replication`]: old points from a child, then the state that its collection had ([`Replication`]).
//!
//! All of them may be kept while lines of input arrive. Finish or drop one before the next one for the same chart begins:
//! otherwise the thread waits for itself. The same goes for everything else that locks the chart: a parser that gets a
//! `CHART` or `DIMENSION` line between `BEGIN` and `END` must finish the open update, drop it, or keep the line until the
//! update is finished, before it calls [`crate::Host::define_chart`] or [`Chart::define_dimension`]. A parser whose child
//! is gone drops its update before [`crate::Host::detach`].
//!
//! A child may be a daemon that anybody runs, so no time and no number from it can make this code panic.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use nd_base::{Microseconds, Seconds};
use nix::time::{ClockId, clock_gettime};

use crate::{
    Chart, ChartCollection, ChartFlags, Dimension, DimensionCollection, DimensionFlags, Hooks,
    UpdateStream,
    chart::{
        Told,
        collectors::{MAX_UPDATE_EVERY, microseconds},
    },
};

mod calculate;
mod control;
mod points;
mod raw;
mod replication;
mod store;
#[cfg(test)]
mod tests;

use store::Storing;

pub use points::{Anomalies, PointUpdate};
pub use raw::{Timing, Update};
pub use replication::{ReplicatedState, Replication};

const SECOND: Microseconds = 1_000_000;
/// Seconds. A chart more than this ahead of the clock shows that the clock was set back.
const MAX_AHEAD: u64 = 60;
const UPDATES_UNTIL_RETENTION: u8 = 3;
/// No time goes past this one, so that intervals can be added to it.
const LATEST: Microseconds = i64::MAX.cast_unsigned();

/// The clocks of this host. Read them once for each update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub wall: Microseconds,
    pub since_boot: Seconds,
}

impl Now {
    pub fn read() -> Self {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            wall: u64::try_from(wall.as_micros()).unwrap_or(u64::MAX),
            since_boot: clock_gettime(ClockId::CLOCK_BOOTTIME).map_or(0, |time| time.tv_sec()),
        }
    }
    fn wall_seconds(self) -> Seconds {
        seconds(self.wall)
    }
}

/// Why a chart takes no samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It was removed: look it up again, or create it.
    Removed,
    /// Collection ended for good, because the daemon stops or the host is archived.
    Ended,
    /// The point has no usable time.
    InvalidTime,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Removed => "the chart was removed",
            Self::Ended => "the collection of the chart has ended",
            Self::InvalidTime => "the time of the point is not valid",
        })
    }
}
impl std::error::Error for Refused {}

/// The dimension is not in the chart, or not any more: look it up again, or create it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownDimension;

impl std::fmt::Display for UnknownDimension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the chart does not have this dimension")
    }
}
impl std::error::Error for UnknownDimension {}

/// One line for a step of a clock, not one for each chart: a chart that was not collected since the last line has the
/// same step before it.
fn tell_of_set_back(chart: &Chart, seconds: u64, now: Now) {
    let told = &chart.shared.clock_told;
    let before = told.load(Ordering::Relaxed);
    if (before != 0 && chart.last_arrival() <= before)
        || told
            .compare_exchange(
                before,
                now.since_boot.max(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_err()
    {
        return;
    }
    let host = chart
        .host
        .upgrade()
        .map(|host| host.info().hostname.to_string());
    tracing::warn!(
        host = host.unwrap_or_default(),
        chart = %&*chart.id,
        "the clock was set back by {seconds} seconds: charts start again at it, and what they stored keeps its times"
    );
}

/// What runs after the chart was unlocked. Updates keep it in a field after the one with the lock: fields are dropped in
/// order.
struct AfterUnlock {
    chart: Arc<Chart>,
    storing: Storing,
    stream: Option<Box<dyn UpdateStream>>,
    told: Told,
    collected: bool,
    /// An answer to a replication request ends with this.
    replicated: bool,
}

impl AfterUnlock {
    fn new(chart: &Arc<Chart>) -> Result<Self, Refused> {
        // it only reads the count, which threads share
        if chart.host.strong_count() == 0 {
            return Err(Refused::Removed);
        }
        Ok(Self {
            chart: chart.clone(),
            storing: Storing::new(chart),
            stream: None,
            told: Told::default(),
            collected: false,
            replicated: false,
        })
    }
    fn hooks(&self) -> &dyn Hooks {
        &*self.chart.shared.hooks
    }
}

impl Drop for AfterUnlock {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.finish(&self.chart);
        }
        self.chart.shared.stored.add(&self.storing.stored);
        self.told.tell(&self.chart, &*self.chart.shared.hooks);
        if self.collected {
            self.chart.shared.hooks.chart_collected(&self.chart);
        }
        if self.replicated {
            self.chart.shared.hooks.chart_replicated(&self.chart);
        }
    }
}

impl Chart {
    /// A chart that gets samples is not obsolete. Call it with the collection locked.
    fn revive_collected(&self, now: Seconds, told: &mut Told) {
        if self.flags().contains(ChartFlags::OBSOLETE) {
            tracing::info!(chart = %&*self.id, "an obsolete chart is collected again");
            self.make_active(now, told);
            self.show_interval();
        }
    }
    /// Call it with the collection locked.
    fn check_collected(&self) -> Result<(), Refused> {
        let flags = self.flags();
        if flags.contains(ChartFlags::REMOVED) {
            Err(Refused::Removed)
        } else if flags.contains(ChartFlags::COLLECTION_FINISHED) {
            Err(Refused::Ended)
        } else {
            Ok(())
        }
    }
}

impl ChartCollection {
    /// Whether the chart is more than a minute ahead of the clock and the sample at `time` is at least a minute before
    /// its last one: then the clock, ours or that of whoever stamps the samples, was set back. With less, the chart waits.
    /// The storage engine has the same rule, so both go on with the same sample. A collector whose own times go back while
    /// its chart is not ahead of our clock is not a clock that was set back.
    #[inline]
    fn is_set_back(&self, time: Microseconds, now: Now) -> bool {
        // with a right clock no chart is ahead, and this is all that an update pays
        if self.last_updated <= now.wall.saturating_add(MAX_AHEAD * SECOND) {
            return false;
        }
        // in whole seconds, as the engine counts
        let (last, time) = (self.last_updated / SECOND, time / SECOND);
        last > (now.wall / SECOND).saturating_add(MAX_AHEAD)
            && last.saturating_sub(time) >= MAX_AHEAD
    }

    /// The chart starts again at `time`, like a new one. What it stored keeps its times.
    #[cold]
    #[inline(never)]
    fn set_back(&mut self, chart: &Chart, time: Microseconds, now: Now, storing: &mut Storing) {
        tell_of_set_back(chart, self.last_updated.saturating_sub(time) / SECOND, now);
        for state in &mut self.dimensions {
            state.close_windows(storing, seconds(time));
        }
        self.restart(chart, time, &*chart.shared.hooks);
        for state in &mut self.dimensions {
            state.last_collected_time = 0;
        }
        self.last_collected = 0;
        self.last_updated = 0;
        self.since_last_update = 0;
        self.restart_rates = false;
        self.retention_due = UPDATES_UNTIL_RETENTION;
    }

    /// The storage has the new times only once samples with them were stored, so this is told a few updates later.
    #[inline]
    fn count_retention_due(&mut self, after: &mut AfterUnlock) {
        if self.retention_due != 0 {
            self.retention_due -= 1;
            after.replicated |= self.retention_due == 0;
        }
    }

    fn known(
        &mut self,
        dimension: &Dimension,
    ) -> Result<&mut DimensionCollection, UnknownDimension> {
        self.dimension_mut(dimension).ok_or(UnknownDimension)
    }
    /// Dimensions that get a value are not obsolete.
    fn revive_dimensions(
        &mut self,
        chart: &Chart,
        now: Seconds,
        told: &mut Told,
        gets_value: impl Fn(&DimensionCollection) -> bool,
    ) {
        // seldom any, and then nothing is allocated
        let back: Vec<_> = self
            .dimensions
            .iter()
            .filter(|state| gets_value(state))
            .map(|state| &state.dimension)
            .filter(|dimension| dimension.flags().contains(DimensionFlags::OBSOLETE))
            .cloned()
            .collect();
        for dimension in &back {
            tracing::info!(chart = %&*chart.id, dimension = %&*dimension.id, "an obsolete dimension is collected again");
            chart.make_dimension_active(self, dimension, now, told);
        }
    }
    /// The clocks after a point that came with its time.
    fn point_at(&mut self, chart: &Chart, end: Seconds) {
        let end = microseconds(end);
        self.last_collected = end;
        self.set_last_updated(chart, end);
        self.count_update();
        self.advance_entry();
    }
    fn count_update(&mut self) {
        self.counter = self.counter.saturating_add(1);
        self.counter_done = self.counter_done.saturating_add(1);
    }
    fn advance_entry(&mut self) {
        let next = self.current_entry.saturating_add(1);
        self.current_entry = if next >= self.entries { 0 } else { next };
    }
    fn set_last_updated(&mut self, chart: &Chart, time: Microseconds) {
        self.last_updated = time;
        chart.last_updated.store(seconds(time), Ordering::Relaxed);
    }
}

impl DimensionCollection {
    /// Ends the update of this dimension: the next one starts without a value.
    fn clear_update(&mut self) {
        self.updated = false;
        self.calculated = 0.0;
        self.lane.clear_collected();
    }
}

pub(crate) fn seconds(time: Microseconds) -> Seconds {
    // cannot fail: the greatest number of microseconds is 2^64 / 10^6 seconds
    Seconds::try_from(time / SECOND).unwrap_or(Seconds::MAX)
}

/// Whether a time from outside can be stored: after the epoch, and also valid in microseconds.
fn is_valid_time(time: Seconds) -> bool {
    time > 0 && microseconds(time) <= LATEST
}
