// SPDX-License-Identifier: GPL-3.0-or-later
//! The history a child sends, and the requests for it.

use nd_base::Seconds;
use nd_model::collect::ReplicatedState;
use nd_model::{Chart, ChartFlags, DimensionFlags};
use nd_plugin_proto::command::{
    DefinitionEnd, ReplayBegin, ReplayChartState, ReplayDimensionState, ReplayEnd, ReplaySet,
};
use nd_plugin_proto::write::replay_chart;

use crate::Outward;
use crate::cache::Point;
use crate::collect::collected;
use crate::refusals::Reason;
use crate::session::{Open, Peer, Replication, Session, Stop, broken};

/// Answers in a row that bring nothing new before we stop asking.
const MAX_STUCK: u8 = 3;

/// So many samples can one dimension lack more than another of its chart when the daemon is killed: the page that was being
/// filled, and one that waited to be written. A dimension that is further behind was not collected any more.
const LOST_AT_MOST: Seconds = 2048;

/// What we know when we decide what to ask a child for.
pub(crate) struct Ask {
    pub child_first: Seconds,
    pub child_last: Seconds,
    pub child_wall: Seconds,
    /// The request before; zeros for the first one.
    pub previous: (Seconds, Seconds),
}

/// The answer of `replicate_chart_request()`: `(after, before, start_streaming)`.
pub(crate) fn window(
    ask: &Ask,
    local: Option<(Seconds, Seconds)>,
    has_dimensions: bool,
    conf: Replication,
    now: Seconds,
) -> (Seconds, Seconds, bool) {
    const NOTHING: (Seconds, Seconds, bool) = (0, 0, true);
    let Ask {
        child_first,
        child_wall,
        ..
    } = *ask;
    let child_last = ask.child_last.min(child_wall);
    let local_last = local.map_or(0, |(_, last)| last.min(now));
    if !conf.enabled
        || !has_dimensions
        || child_first <= 0
        || child_last <= 0
        || child_first > child_wall
        || child_first > child_last
        || local_last >= child_last
    {
        return NOTHING;
    }
    let (prev_after, prev_before) = ask.previous;
    let from = if prev_after != 0 && prev_before != 0 {
        prev_before
    } else if local_last != 0 {
        local_last
    } else {
        now.saturating_sub(conf.period).max(0)
    };
    let after = child_first.max(from);
    let before = if now.saturating_sub(after) > conf.step {
        after.saturating_add(conf.step)
    } else {
        now
    }
    .min(child_last);
    if after > before {
        return NOTHING;
    }
    let start_streaming =
        now - after <= conf.step || before >= child_last || before >= child_wall || before >= now;
    (after, before, start_streaming)
}

/// The first and the last sample that all dimensions have.
///
/// While we collect a chart, its last update says that. Before the first one after a start of the daemon, only the engine
/// knows, and when the daemon was killed the dimensions end at different times. The history from the oldest of these ends is
/// asked for again.
fn history(chart: &Chart, now: Seconds) -> Option<(Seconds, Seconds)> {
    let all = chart.retention(Some(0), now)?;
    if chart.last_updated() != 0 {
        return Some((all.first, all.last));
    }
    let every = Seconds::from(chart.update_every());
    let limit = all.last.saturating_sub(every * LOST_AT_MOST);
    let ends = chart
        .dimensions()
        .into_iter()
        .filter(|dimension| !dimension.flags().contains(DimensionFlags::OBSOLETE))
        .map(|dimension| {
            let has = dimension
                .metrics
                .first()
                .and_then(|metric| metric.retention());
            // without any sample it may have lost all that the others have
            has.map_or(all.first - every, |has| has.last)
        });
    let last = ends.filter(|end| *end >= limit).min();
    Some((all.first, last.unwrap_or(all.last).min(all.last)))
}

impl<O: Outward> Session<O> {
    fn replication(&self) -> Replication {
        match &self.peer {
            Peer::Child(c) => c.replication,
            Peer::Plugin { .. } => Replication::default(),
        }
    }

    fn request(&mut self, chart: &Chart, ask: &Ask, reply: &mut Vec<u8>) {
        let (_, now) = self.now();
        let local = history(chart, now);
        let has_dimensions = !chart.dimensions().is_empty();
        let (after, before, start) = window(ask, local, has_dimensions, self.replication(), now);
        self.asked.requests += 1;
        replay_chart(reply, chart.id.as_bytes(), start, after, before);
    }

    pub(crate) fn definition_end(
        &mut self,
        line: DefinitionEnd,
        reply: &mut Vec<u8>,
    ) -> Result<(), Stop> {
        let (_, now) = self.now();
        let chart = self.chart_state()?.chart.clone();
        self.asked.definitions += 1;
        let before = chart.update_flags(
            ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS,
            ChartFlags::RECEIVER_REPLICATION_FINISHED,
        );
        // the child sends this again when it adds dimensions
        if before.contains(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS) {
            return Ok(());
        }
        if !chart
            .set_flags(ChartFlags::BACKFILLED_HIGH_TIERS)
            .contains(ChartFlags::BACKFILLED_HIGH_TIERS)
        {
            self.out.backfill(&chart, now);
        }
        let ask = Ask {
            child_first: line.first_entry,
            child_last: line.last_entry,
            child_wall: line.wall_clock_time.unwrap_or(now),
            previous: (0, 0),
        };
        self.request(&chart, &ask, reply);
        Ok(())
    }

    pub(crate) fn replay_begin(&mut self, line: &ReplayBegin<'_>) -> Result<(), Stop> {
        // the point before goes in first: its interval counts for this one
        self.apply_replay_point();
        self.open = Open::Nothing;
        match line.id.filter(|id| !id.is_empty()) {
            Some(id) => self.enter_chart(line.slot, Some(id))?,
            None => {
                self.chart_state()?;
            }
        }
        let (_, now) = self.now();
        let update_every = self.chart_state()?.chart.update_every();
        if let Some(window) = line.accept(update_every.into(), now) {
            self.open = Open::Replay {
                window,
                child_now: line.child_now,
                chart_state: None,
            };
        }
        Ok(())
    }

    pub(crate) fn replay_set(&mut self, line: &ReplaySet<'_>) -> Result<(), Stop> {
        let open = matches!(self.open, Open::Replay { .. });
        let state = self.chart_state()?;
        if !open {
            // its window had no usable times
            self.refuse(Reason::InvalidTime, 1);
            return Ok(());
        }
        let at = state
            .dimension(line.slot, line.dimension.unwrap_or_default())
            .ok_or(broken("RSET of an unknown dimension"))?;
        if let Some(dim) = state.dims.get_mut(at) {
            let (value, flags) = line.sample();
            dim.point = Some(Point {
                collected: nd_model::Collected::Integer(0),
                value,
                flags,
            });
        }
        Ok(())
    }

    pub(crate) fn replay_dimension_state(
        &mut self,
        line: &ReplayDimensionState<'_>,
    ) -> Result<(), Stop> {
        if !matches!(self.open, Open::Replay { .. }) {
            return Ok(());
        }
        let float_baseline = matches!(&self.peer, Peer::Child(c) if c.float_baseline);
        let state = self.chart_state()?;
        let Some(at) = state.dimension(line.slot, line.dimension.unwrap_or_default()) else {
            return Err(broken("RDSTATE of an unknown dimension"));
        };
        if let Some(dim) = state.dims.get_mut(at) {
            let value = line.last_collected_value;
            let last = if float_baseline && dim.dim.info().float {
                nd_plugin_proto::command::Collected::Float(value.as_f64())
            } else {
                nd_plugin_proto::command::Collected::Int(value.as_i64())
            };
            dim.restore = Some(ReplicatedState {
                last_collected_time: line.last_collected_ut,
                last_collected: collected(last),
                last_calculated: line.last_calculated_value,
                last_stored: line.last_stored_value,
            });
        }
        Ok(())
    }

    pub(crate) fn replay_chart_state(&mut self, line: ReplayChartState) -> Result<(), Stop> {
        if let Open::Replay { chart_state, .. } = &mut self.open {
            *chart_state = Some((line.last_collected_ut, line.last_updated_ut));
        }
        Ok(())
    }

    /// Stores what the open window brought.
    pub(crate) fn apply_replay_point(&mut self) {
        let Open::Replay {
            window,
            child_now,
            chart_state,
        } = self.open
        else {
            return;
        };
        let (now, today) = self.now();
        let Ok(state) = self.chart_state() else {
            return;
        };
        let mut refused = None;
        let mut gone = 0;
        let begun = state
            .chart
            .begin_replication(now)
            .and_then(|mut replication| {
                replication.point(window.start_time, window.end_time, child_now)?;
                Ok(replication)
            });
        match begun {
            Ok(mut replication) => {
                for dim in &mut state.dims {
                    // After a clock that was ahead and is right now, what is stored is of the future and does not count.
                    // The clock of the child decides: one that is still ahead sends again what we have.
                    let is_new = window.end_time > dim.stored_until
                        || dim.stored_until > child_now.unwrap_or(today);
                    if let Some(p) = dim.point.take()
                        && is_new
                        && replication.store(&dim.dim, p.value, p.flags).is_err()
                    {
                        gone += 1;
                    }
                    if let Some(from) = dim.restore.take() {
                        // counted by its value, if it had one
                        let _ = replication.restore_dimension(&dim.dim, from);
                    }
                }
                if let Some((collected, updated)) = chart_state {
                    replication.restore_chart(collected, updated);
                }
            }
            Err(why) => {
                let waiting = state.dims.iter().filter(|dim| dim.point.is_some());
                refused = Some((why.into(), waiting.count() as u64));
            }
        }
        for dim in &mut state.dims {
            dim.point = None;
            dim.restore = None;
        }
        self.refuse(Reason::DimensionGone, gone);
        if let Some((reason, samples)) = refused {
            self.refuse(reason, samples);
        }
    }

    pub(crate) fn replay_end(&mut self, line: ReplayEnd, reply: &mut Vec<u8>) -> Result<(), Stop> {
        self.asked.answers += 1;
        // as C: an answer with data starts the count of those without anew
        let accepted = matches!(self.open, Open::Replay { .. });
        self.apply_replay_point();
        self.open = Open::Nothing;
        let (now, today) = self.now();
        let state = self.chart_state()?;
        let chart = state.chart.clone();
        let mut ask = Ask {
            child_first: line.first_entry,
            child_last: line.last_entry,
            child_wall: line.child_world_time.unwrap_or(today),
            previous: (line.first_requested, line.last_requested),
        };
        let replication = chart.begin_replication(now);
        if accepted {
            state.stuck = 0;
        }
        if line.start_streaming {
            state.stuck = 0;
            if let Ok(replication) = replication {
                let age = ask.child_wall.saturating_sub(line.last_entry);
                replication.finish_and_go_live(line.update_every, age);
            }
            release(&chart);
        } else {
            if let Ok(replication) = replication {
                replication.finish();
            }
            // a child that splits its answers can make us ask for what we have, over and over
            let local_last = history(&chart, today).map_or(0, |(_, last)| last);
            let suspicious = ask.previous != (0, 0) && local_last >= line.last_entry;
            state.stuck = if suspicious { state.stuck + 1 } else { 0 };
            if state.stuck >= MAX_STUCK {
                state.stuck = 0;
                tracing::warn!(chart = %&*chart.id, "replication brings nothing new: we stop asking");
                release(&chart);
                ask.previous = (0, 0);
            }
            self.request(&chart, &ask, reply);
        }
        self.collections += 1;
        self.leave_chart();
        self.sweep(today);
        Ok(())
    }
}

/// The chart collects live samples from now on.
fn release(chart: &Chart) {
    chart.update_flags(
        ChartFlags::RECEIVER_REPLICATION_FINISHED,
        ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS | ChartFlags::SYNC_CLOCK,
    );
}
