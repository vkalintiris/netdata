// SPDX-License-Identifier: GPL-3.0-or-later
//! The value behind a badge: the newest point of a chart, or an alert of it. C: `web_buffer_svg.c`,
//! `rrdset2value_api_v1()`.

use nd_base::{Algorithm, Seconds};
use nd_query::Timeframe;

use super::badge::{BadgeRequest, BadgeSource, BadgeValue};
use crate::data::{AnswerOptions as _, Options, Scope};
use crate::error::ApiError;
use crate::limits::watched;
use crate::selection::{QueryData, Selector};
use crate::{Caller, QuerySource};

/// The data of a chart is too old for a badge when it has missed more than one collection.
const MISSED: Seconds = 1;

impl BadgeSource for QueryData {
    fn value(&self, caller: &Caller<'_>, request: &BadgeRequest) -> Result<BadgeValue, ApiError> {
        let chart = self
            .hosts
            .by_guid(&caller.host.machine_guid)
            .and_then(|host| host.find_chart(&request.chart, caller.now));
        let Some(chart) = chart else {
            return Ok(BadgeValue::ChartNotFound);
        };
        if let Some(alarm) = &request.alarm {
            return Ok(match self.health.alert(&chart, alarm) {
                Some(alert) => BadgeValue::Alarm {
                    value: alert.value,
                    units: alert.units,
                    status: alert.status,
                    every: alert.every,
                },
                None => BadgeValue::AlarmNotFound,
            });
        }

        let info = chart.info();
        let update_every = Seconds::from(chart.update_every());
        let dimensions = chart.dimensions();
        let all_rates = !dimensions.is_empty()
            && dimensions
                .iter()
                .all(|d| d.info().algorithm == Algorithm::Incremental);
        let fresh = chart.last_updated() >= caller.now.saturating_sub(update_every * MISSED);
        let (value, fixed_window) = if fresh {
            self.newest(caller, request, (&info.context, &chart.id), update_every)?
        } else {
            (None, false)
        };
        Ok(BadgeValue::Chart {
            name: info.name.to_string(),
            units: info.units.to_string(),
            update_every,
            all_rates,
            value,
            fixed_window,
        })
    }
}

impl QueryData {
    /// The value of the newest point of one chart, over its dimensions, and whether the window is one of fixed times.
    /// None when there is nothing, or the chart cannot be queried.
    fn newest(
        &self,
        caller: &Caller<'_>,
        request: &BadgeRequest,
        chart: (&str, &str),
        update_every: Seconds,
    ) -> Result<(Option<f64>, bool), ApiError> {
        let after = request.after.unwrap_or(-update_every);
        let mut query = nd_query::Request::new(after, request.before, request.points, caller.now);
        query.grouping = request.grouping;
        query.grouping_options = request.grouping_options.clone().unwrap_or_default();
        query.options = request.options;
        query.smoothing = self.smoothing;

        let select = Scope {
            dimensions: Some(request.dimensions.clone()).filter(|d| !d.is_empty()),
            ..Scope::default()
        };
        let picked = self.select(
            &Selector {
                scope: &Scope::default(),
                select: &select,
                alerts: None,
                label_key: None,
                window: Timeframe::new(query.after, query.before, query.now),
                match_ids: true,
                match_names: true,
                all_dimensions: query.needs_all_dimensions(),
                host: Some(caller.host.machine_guid),
                chart: Some(chart),
                covers: None,
            },
            &caller.control,
        )?;
        let table = watched(&caller.control, None, |cancelled| {
            nd_query::execute(
                &query,
                &picked.metrics,
                &nd_query::Control {
                    deadline: caller.control.deadline,
                    cancelled: Some(cancelled),
                    max_cells: self.max_cells,
                    threads: self.threads,
                },
            )
        });
        let table = match table {
            Ok(table) => table,
            Err(nd_query::QueryError::Timeout) => return Err(ApiError::Timeout),
            Err(nd_query::QueryError::Cancelled) => return Err(ApiError::Cancelled),
            Err(_) => return Ok((None, false)),
        };
        caller.queried(
            QuerySource::Badge,
            picked.queried(),
            table.points_read,
            table.points_generated,
        );
        // rows are oldest first, unless reversed
        let row = if table.options.contains(Options::REVERSED) {
            Some(0)
        } else {
            table.rows.checked_sub(1)
        };
        let value = row.filter(|&row| row < table.rows).and_then(|row| {
            let reduced = table.reduce(row, table.options);
            (!reduced.empty).then_some(reduced.value)
        });
        Ok((value, !table.window.relative))
    }
}
