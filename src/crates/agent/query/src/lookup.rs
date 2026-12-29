// SPDX-License-Identifier: GPL-3.0-or-later
//! One value of some dimensions of one chart over a window, for alerts and badges. It reads tier 0 on the calling
//! thread and keeps its buffers from one lookup to the next. C: `rrdset2value_api_v1()`.

use std::sync::Arc;

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::{Metric, Priority};
use nd_timegroup::{Smoothing, TimeGrouping};

use crate::engine::aggregator;
use crate::execute::{Buffers, Column, Settings, prepare, run};
use crate::flags::{DimFlags, Options, ValueFlags};
use crate::plan::{TierData, Tiers};
use crate::request::{QueryError, Role};
use crate::table::{Reduced, exposed, reduce};
use crate::window::{self, Database, Timeframe, WindowRequest};

#[derive(Clone, Copy, Debug)]
pub struct Lookup<'a> {
    /// Below zero, relative to `before`; 0 is the first sample.
    pub after: Seconds,
    /// Below zero, relative to the clock; 0 is the last sample.
    pub before: Seconds,
    /// The wall clock.
    pub now: Seconds,
    pub grouping: TimeGrouping,
    /// The condition or percentage of the grouping.
    pub grouping_options: &'a str,
    pub options: Options,
    pub priority: Priority,
}

/// A dimension of the chart at tier 0.
#[derive(Clone, Copy)]
pub struct Dimension<'a> {
    pub metric: &'a Arc<dyn Metric>,
    pub stored_as_rate: bool,
    /// [`Role::Hidden`] ones are the rest of a percentage. [`Role::Excluded`] ones are ignored.
    pub role: Role,
    /// As [`crate::MetricInput::last_value`].
    pub last_value: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Answer {
    /// NaN (0 with `NULL2ZERO`) when `empty`.
    pub value: f64,
    pub anomaly_rate: f64,
    pub empty: bool,
    /// The window that was read; row end times, as data answers report it.
    pub after: Seconds,
    pub before: Seconds,
}

/// The buffers of one thread's lookups.
#[derive(Default)]
pub struct Evaluator {
    smoothing: Smoothing,
    buffers: Buffers,
    column: Column,
    cells: Vec<(f64, f64, ValueFlags, DimFlags)>,
}

impl Evaluator {
    pub fn new(smoothing: Smoothing) -> Self {
        Self {
            smoothing,
            ..Self::default()
        }
    }

    /// `update_every` is that of the chart.
    pub fn lookup(
        &mut self,
        lookup: &Lookup,
        update_every: u32,
        dimensions: &[Dimension],
    ) -> Result<Answer, QueryError> {
        lookup
            .grouping
            .check_options(lookup.grouping_options)
            .map_err(|_| QueryError::InvalidCondition)?;
        let timeframe = Timeframe::new(lookup.after, lookup.before, lookup.now);
        let in_window = |tiers: &Tiers| {
            tiers[0].is_some_and(|d| timeframe.matches(d.first, d.last, d.update_every))
        };

        let (mut first, mut last, mut queried) = (0, 0, false);
        for dimension in dimensions.iter().filter(|d| d.role != Role::Excluded) {
            let tiers = tier0(dimension, update_every);
            if let Some(data) = tiers[0].filter(|_| in_window(&tiers)) {
                queried = true;
                if first == 0 || data.first < first {
                    first = data.first;
                }
                last = last.max(data.last);
            }
        }
        let window = window::calculate(
            &WindowRequest {
                after: lookup.after,
                before: lookup.before,
                points: 1,
                now: lookup.now,
                resampling: 0,
                options: lookup.options,
                latest: lookup.grouping == TimeGrouping::Latest,
            },
            &Database {
                first,
                last,
                update_every: if queried {
                    Seconds::from(update_every)
                } else {
                    1
                },
                tier_update_every: None,
            },
        )
        .ok_or(QueryError::InvalidWindow)?;

        let settings = Settings::new(
            window,
            lookup.grouping,
            lookup.options,
            Some(0),
            lookup.priority,
            0,
        );
        let mut aggregator = aggregator(
            lookup.grouping,
            lookup.grouping_options,
            &self.smoothing,
            &window,
        );
        self.cells.clear();
        for dimension in dimensions.iter().filter(|d| d.role != Role::Excluded) {
            let tiers = tier0(dimension, update_every);
            if !in_window(&tiers) {
                continue;
            }
            let prepared = prepare(&settings, &tiers, dimension.last_value, &mut self.buffers);
            run(
                &settings,
                prepared,
                &tiers,
                dimension.stored_as_rate,
                &mut aggregator,
                &mut self.column,
                &mut self.buffers,
                &|| Ok(()),
            )?;
            let mut flags = self.column.status;
            flags |= match dimension.role {
                Role::Hidden => DimFlags::HIDDEN,
                Role::Named => DimFlags::SELECTED | DimFlags::NONZERO,
                _ => DimFlags::SELECTED,
            };
            if let (Some(&value), Some(&anomaly), Some(&marks)) = (
                self.column.values.last(),
                self.column.anomaly.last(),
                self.column.flags.last(),
            ) {
                self.cells.push((value, anomaly, marks, flags));
            }
        }

        let mut options = lookup.options;
        if !self
            .cells
            .iter()
            .any(|c| c.3.contains(DimFlags::QUERIED | DimFlags::NONZERO))
        {
            options.remove(Options::NONZERO);
        }
        let counted = |c: &&mut (f64, f64, ValueFlags, DimFlags)| {
            c.3.contains(DimFlags::QUERIED) && !c.2.contains(ValueFlags::EMPTY)
        };
        if options.contains(Options::PERCENTAGE) {
            let mut total: f64 = self.cells.iter_mut().filter(counted).map(|c| c.0).sum();
            if total == 0.0 {
                total = 1.0;
            }
            for cell in self.cells.iter_mut().filter(counted) {
                cell.0 = cell.0 * 100.0 / total;
            }
        }
        let Reduced {
            value,
            anomaly_rate,
            empty,
        } = reduce(
            options,
            self.cells
                .iter()
                .filter(|c| exposed(c.3, options) && !c.2.contains(ValueFlags::EMPTY))
                .map(|c| (c.0, c.1)),
        );
        Ok(Answer {
            value,
            anomaly_rate,
            empty,
            after: window.after,
            before: window.before,
        })
    }
}

fn tier0<'a>(dimension: &Dimension<'a>, update_every: u32) -> Tiers<'a> {
    let mut tiers: Tiers = [None; STORAGE_TIERS];
    tiers[0] = Some(TierData::new(&**dimension.metric, update_every));
    tiers
}
