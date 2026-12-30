// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/data`, `/api/v2/data` and `/api/v3/data`: selection, the engine, and the writers of [`crate::data`].

use std::sync::Arc;
use std::time::Instant;

use nd_base::Seconds;
use nd_http::route::ApiVersion;
use nd_query::{Control as EngineControl, Request, Role, Table, Timeframe, execute_observed};
use nd_text::json::RELATIVE_TIME_MAX;

use crate::data::{Answer, AnswerOptions as _, DataRequest, Options, Timings, write};
use crate::limits::{query_error, watched};
use crate::selection::{Picked, QueryData, Selector};
use crate::{ApiError, Call, Caller, Operation, QuerySource, Reply, Watch};

pub struct Data(pub Arc<QueryData>);

/// The request as the engine takes it.
fn engine_request(data: &QueryData, caller: &Caller<'_>, request: &DataRequest) -> Request {
    let window = request.window;
    let mut engine = Request::new(window.after, window.before, window.points, caller.now);
    engine.grouping = request.time_group;
    engine.grouping_options = request.time_group_options.clone();
    engine.smoothing = data.smoothing;
    engine.resampling = request.resampling;
    engine.tier = request.tier;
    engine.options = request.options;
    engine.group_by = request.group_by.clone();
    engine.cardinality_limit = request.cardinality_limit;
    engine
}

/// The answers also say whether the window was aligned to the samples, which the engine decides but does not report.
/// C: `rrdr_relative_window_to_absolute_query()`.
fn echoed(request: &Request, options: Options) -> Options {
    let relative = |t: Seconds| t.unsigned_abs() <= RELATIVE_TIME_MAX.unsigned_abs();
    let natural = !options.contains(Options::VIRTUAL_POINTS)
        && (options.contains(Options::NATURAL_POINTS)
            || request.points == 0
            || relative(request.after)
            || relative(request.before));
    if natural {
        options | Options::NATURAL_POINTS
    } else {
        options.difference(Options::NATURAL_POINTS) | Options::VIRTUAL_POINTS
    }
}

/// About what the engine's table takes: value, anomaly rate, flags and count of each cell.
fn table_bytes(table: &Table) -> usize {
    const CELL: usize = 24;
    let cells = table.window.points.saturating_mul(table.columns.len());
    cells.saturating_mul(CELL)
}

/// The chart that a v1 request is for, when it names one without a context.
struct V1Chart {
    context: String,
    id: String,
    name: String,
}

impl Data {
    fn chart(&self, caller: &Caller<'_>, request: &DataRequest) -> Option<V1Chart> {
        if request.version != ApiVersion::V1 || request.select.contexts.is_some() {
            return None;
        }
        let asked = request.select.instances.as_deref()?;
        let host = self.0.hosts.by_guid(&caller.host.machine_guid)?;
        let chart = host.find_chart(asked, caller.now)?;
        let info = chart.info();
        Some(V1Chart {
            context: info.context.to_string(),
            id: chart.id.to_string(),
            name: info.name.to_string(),
        })
    }

    /// Runs the query of a request. What it returns is all that [`write`] needs, so MCP can write its own answers.
    fn query(
        &self,
        caller: &Caller<'_>,
        request: &DataRequest,
        engine: &Request,
        chart: Option<&V1Chart>,
    ) -> Result<(Picked, Table, Instant), ApiError> {
        let v1 = request.version == ApiVersion::V1;
        let control = caller.control.with_timeout_ms(request.timeout_ms);
        let selector = |window| Selector {
            scope: &request.scope,
            select: &request.select,
            alerts: request.alerts.as_deref(),
            label_key: request.chart_label_key.as_deref(),
            window,
            match_ids: request.options.contains(Options::MATCH_IDS),
            match_names: request.options.contains(Options::MATCH_NAMES),
            all_dimensions: engine.needs_all_dimensions(),
            host: v1.then_some(caller.host.machine_guid),
            chart: chart.map(|c| (c.context.as_str(), c.id.as_str())),
            covers: None,
        };
        let asked = Timeframe::new(engine.after, engine.before, engine.now);
        let picked = self.0.select(&selector(asked), &control)?;
        // a v1 request that selects nothing has no answer: the run would only cost
        if v1 && engine.check().is_ok() && picked.metrics.iter().all(|m| m.role == Role::Excluded) {
            return Err(nothing_matched());
        }
        let prepared = Instant::now();
        let failed = if v1 {
            "Cannot generate output with these parameters on this chart."
        } else {
            "Failed to prepare the query."
        };
        let progress = &self.0.transactions;
        let mut table = watched(&control, None, |cancelled| {
            execute_observed(
                engine,
                &picked.metrics,
                &EngineControl {
                    deadline: control.deadline,
                    cancelled: Some(cancelled),
                    max_cells: self.0.max_cells,
                    threads: self.0.threads,
                },
                |done, all| match done {
                    0 => progress.expect(caller.transaction, all as u64),
                    _ => progress.step(caller.transaction, 1),
                },
            )
        })
        .map_err(|error| query_error(error, failed))?;
        // A window that misses all data still says what the database keeps. One that covers data which the contexts do not
        // know yet says nothing: it must not look as if the data could be queried.
        if !v1 && picked.metrics.is_empty() {
            let ever = Timeframe {
                after: 0,
                before: Seconds::MAX,
                ..asked
            };
            let mut kept = table.db.clone();
            for metric in &self.0.select(&selector(ever), &control)?.metrics {
                if metric.role != Role::Excluded {
                    kept.cover(metric);
                }
            }
            if kept.keeps_nothing_of(engine.after, engine.before) {
                table.db = kept;
            }
        }
        caller.queried(
            QuerySource::Data,
            picked.queried(),
            table.points_read,
            table.points_generated,
        );
        Ok((picked, table, prepared))
    }
}

fn nothing_matched() -> ApiError {
    ApiError::not_found("No metrics where matched to query.")
}

impl Operation for Data {
    type Request = DataRequest;

    fn parse(&self, call: &Call<'_>) -> Result<DataRequest, ApiError> {
        DataRequest::parse(call.caller.version, &call.params, self.0.tier_count())
    }

    fn timeout_ms(&self, request: &DataRequest) -> u64 {
        request.timeout_ms
    }

    fn run(&self, caller: &Caller<'_>, request: &DataRequest) -> Result<Reply, ApiError> {
        let received = Instant::now();
        let v1 = request.version == ApiVersion::V1;
        let engine = engine_request(&self.0, caller, request);
        let chart = self.chart(caller, request);
        let (picked, mut table, prepared) = self.query(caller, request, &engine, chart.as_ref())?;
        table.summary.uncount_alerts(&picked.left_out);
        // an empty answer still has a row for every tier
        table.db.tier_count = table.db.tier_count.max(self.0.tier_count());
        table.options = echoed(&engine, table.options);
        if v1 && table.metrics.iter().all(|m| m.role == Role::Excluded) {
            return Err(nothing_matched());
        }
        let agent = self.0.agents.localhost();
        let watch = Watch::new(caller);
        watch.besides(table_bytes(&table));
        write(Answer {
            request,
            table: &table,
            metrics: &picked.infos,
            host: &caller.host,
            agent: &agent,
            chart: chart.as_ref().map(|c| c.name.as_str()),
            chart_type: picked.chart_type,
            versions: self.0.versions(v1.then_some(caller.host.machine_guid)),
            now: caller.now,
            timings: Timings {
                received,
                prepared,
                executed: Instant::now(),
            },
            watch,
        })
    }
}
