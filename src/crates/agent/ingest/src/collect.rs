// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples: `BEGIN`/`SET`/`END`, and the interpolated points of `BEGIN2`/`SET2`/`END2`.
//!
//! Values wait in the cache until their group ends, and then go to the chart under one lock.

use nd_base::Seconds;
use nd_model::collect::{Anomalies, Timing};
use nd_model::{ChartFlags, Collected};
use nd_plugin_proto::command::{Begin, Begin2, Collected as Sent, End, Set, Set2};
use nd_plugin_proto::number::Encoded;

use crate::Outward;
use crate::cache::Point;
use crate::refusals::Reason;
use crate::session::{Open, Peer, Session, Stop, broken};

pub(crate) fn collected(sent: Sent) -> Collected {
    match sent {
        Sent::Int(value) => Collected::Integer(value),
        Sent::Float(value) => Collected::Float(value),
    }
}

/// The value of a `SET`, in the type of its dimension.
fn decode(value: Encoded<'_>, float: bool) -> Collected {
    if float {
        Collected::Float(value.as_f64())
    } else {
        Collected::Integer(value.as_i64())
    }
}

impl<O: Outward> Session<O> {
    /// Selects the chart that samples follow for.
    pub(crate) fn enter_chart(
        &mut self,
        slot: nd_plugin_proto::command::Slot,
        id: Option<&[u8]>,
    ) -> Result<(), Stop> {
        self.leave_chart();
        let selected = self
            .selected
            .get_mut(self.current)
            .ok_or(broken("no host is selected"))?;
        let at = selected
            .cache
            .chart(&selected.host, slot, id)
            .ok_or(broken("the chart does not exist"))?;
        let obsolete = selected
            .cache
            .get_mut(at)
            .filter(|s| s.chart.flags().contains(ChartFlags::OBSOLETE))
            .map(|s| s.chart.clone());
        self.scope = Some(at);
        if let Some(chart) = obsolete {
            // so that the cleanup does not remove it before its sample is here
            chart.touch_accessed(self.now().1);
        }
        Ok(())
    }

    pub(crate) fn begin(&mut self, line: &Begin<'_>) -> Result<(), Stop> {
        self.enter_chart(line.slot, line.id)?;
        self.open = Open::Begin {
            elapsed: line.microseconds,
        };
        Ok(())
    }

    pub(crate) fn set(&mut self, line: &Set<'_>) -> Result<(), Stop> {
        let state = self.chart_state()?;
        let at = state
            .dimension(line.slot, line.dimension)
            .ok_or(broken("SET of an unknown dimension"))?;
        if let Some(value) = line.value
            && let Some(dim) = state.dims.get_mut(at)
        {
            dim.set = Some(decode(value, dim.dim.info().float));
        }
        Ok(())
    }

    pub(crate) fn end(&mut self, line: End) -> Result<(), Stop> {
        let elapsed = match self.open {
            Open::Begin { elapsed } => elapsed,
            _ => 0,
        };
        let trusted = self.trust_durations;
        let (now, today) = self.now();
        let state = self.chart_state()?;
        // zero seconds stand for the clock
        let at = (line.tv_sec > 0).then(|| {
            (line.tv_sec as u64)
                .saturating_mul(1_000_000)
                .saturating_add_signed(line.tv_usec)
        });
        // counted here, and told once the chart is unlocked
        let mut refused = None;
        let mut gone = 0;
        match state.chart.begin_update(now) {
            Ok(mut update) => {
                let mut given = 0;
                for dim in &mut state.dims {
                    if let Some(value) = dim.set.take() {
                        // one that was removed meanwhile gets nothing
                        match update.set(&dim.dim, value) {
                            Ok(()) => given += 1,
                            Err(_) => gone += 1,
                        }
                    }
                }
                if !update.finish(Timing::After {
                    elapsed,
                    trusted,
                    at,
                }) {
                    refused = Some((Reason::ClockBack, given));
                }
            }
            Err(why) => {
                let given = state.dims.iter_mut().filter_map(|dim| dim.set.take());
                refused = Some((why.into(), given.count() as u64));
            }
        }
        self.refuse(Reason::DimensionGone, gone);
        if let Some((reason, samples)) = refused {
            self.refuse(reason, samples);
        }
        self.collections += 1;
        self.leave_chart();
        self.sweep(today);
        Ok(())
    }

    pub(crate) fn begin2(&mut self, line: &Begin2<'_>) -> Result<(), Stop> {
        self.enter_chart(line.slot, Some(line.id))?;
        let end = line.end_time.as_time();
        self.open = Open::Points {
            update_every: u32::try_from(line.update_every.as_u64()).unwrap_or(0),
            end,
            wall_clock: line.wall_clock(end),
        };
        Ok(())
    }

    pub(crate) fn set2(&mut self, line: &Set2<'_>) -> Result<(), Stop> {
        let float_baseline = matches!(&self.peer, Peer::Child(c) if c.float_baseline);
        let open = matches!(self.open, Open::Points { .. });
        let state = self.chart_state()?;
        let at = state
            .dimension(line.slot, line.dimension)
            .ok_or(broken("SET2 of an unknown dimension"))?;
        if let Some(dim) = state.dims.get_mut(at)
            && open
        {
            let sample = line.sample(float_baseline && dim.dim.info().float);
            dim.point = Some(Point {
                collected: collected(sample.collected),
                value: sample.value,
                flags: sample.flags,
            });
        }
        Ok(())
    }

    pub(crate) fn end2(&mut self) -> Result<(), Stop> {
        self.chart_state()?;
        self.apply_points(true);
        self.open = Open::Nothing;
        self.collections += 1;
        self.leave_chart();
        let (_, today) = self.now();
        self.sweep(today);
        Ok(())
    }

    /// Stores the open point of a `BEGIN2`. `complete`: its `END2` arrived.
    pub(crate) fn apply_points(&mut self, complete: bool) {
        let Open::Points {
            update_every,
            end,
            wall_clock,
        } = self.open
        else {
            return;
        };
        let anomalies = match &self.peer {
            Peer::Child(c) if c.ml_models => Anomalies::Child,
            _ => Anomalies::Here,
        };
        let (now, _): (_, Seconds) = self.now();
        let Ok(state) = self.chart_state() else {
            return;
        };
        let mut refused = None;
        let mut gone = 0;
        match state
            .chart
            .begin_points(now, update_every, end, wall_clock, anomalies)
        {
            Ok(mut points) => {
                for dim in &mut state.dims {
                    if let Some(p) = dim.point.take()
                        && points
                            .store(&dim.dim, p.collected, p.value, p.flags)
                            .is_err()
                    {
                        gone += 1;
                    }
                }
                if complete {
                    points.finish();
                }
            }
            Err(why) => {
                let waiting = state.dims.iter_mut().filter_map(|dim| dim.point.take());
                refused = Some((why.into(), waiting.count() as u64));
            }
        }
        self.refuse(Reason::DimensionGone, gone);
        if let Some((reason, samples)) = refused {
            self.refuse(reason, samples);
        }
    }
}
