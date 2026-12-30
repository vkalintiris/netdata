// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/weights`, `/api/v1/metric_correlations`, `/api/v2/weights` and `/api/v3/weights`: selection, `nd-weights`,
//! and the three shapes of the answer. C: `api_v2_weights.c`, `weights.c`.

mod multinode;
mod v1;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use nd_base::Seconds;
use nd_http::ContentType;
use nd_query::{Aggregation, Control as EngineControl, GroupBy, MetricInput, Role, Timeframe};
use nd_text::{JsonOptions, JsonWriter};
use nd_weights::{Error, Method, Windows, run};

use crate::data::{AnswerOptions as _, Options, Scope};
use crate::limits::watched;
use crate::names::{options, time_grouping};
use crate::params::Params;
use crate::selection::{QueryData, Selector};
use crate::transactions::Transactions;
use crate::{ApiError, Call, Caller, Operation, QuerySource, Reply};

/// Which of the endpoints: they differ in their defaults, parameters and answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeightsShape {
    /// `/api/v1/metric_correlations`: by chart.
    Correlations,
    /// `/api/v1/weights`: by context, chart and dimension.
    Contexts,
    /// `/api/v2/weights` and v3: rows of all nodes, grouped or not.
    Multinode,
}

pub struct MetricWeights {
    pub data: Arc<QueryData>,
    pub shape: WeightsShape,
    /// Where progress is told.
    pub transactions: Arc<Transactions>,
}

/// A weights request of any version.
#[derive(Clone, Debug)]
pub struct WeightsRequest {
    pub scope: Scope,
    pub select: Scope,
    pub alerts: Option<String>,
    /// The windows, method, options and limit; `now` is taken from the caller.
    pub query: nd_weights::Request,
    /// `time_group_options` as given, which the answers echo.
    pub time_group_options: Option<String>,
    pub group_by: GroupBy,
    pub aggregation: Aggregation,
}

/// A count of rows: digits only.
fn limit(value: &str) -> Option<usize> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse().ok())?
}

impl WeightsRequest {
    /// The error is the text of a 400.
    pub fn parse(
        shape: WeightsShape,
        params: &Params,
        tiers: usize,
        now: Seconds,
    ) -> Result<Self, &'static str> {
        let multinode = shape == WeightsShape::Multinode;
        let method = match shape {
            WeightsShape::Correlations => Method::Ks2,
            WeightsShape::Contexts => Method::AnomalyRate,
            WeightsShape::Multinode => Method::Value,
        };
        let mut query = nd_weights::Request::new(method, 0, 0, now);
        let mut this = Self {
            scope: Scope::default(),
            select: Scope::default(),
            alerts: None,
            query: query.clone(),
            time_group_options: None,
            group_by: GroupBy::empty(),
            aggregation: Aggregation::Average,
        };
        let (mut asked, mut cardinality_limit, mut plain_limit) = (Options::empty(), None, 0);
        for (name, value) in params.iter() {
            let number = || nd_text::number::str2l(value.as_bytes());
            let text = || Some(value.to_string());
            match name {
                "baseline_after" => query.baseline_after = number(),
                "baseline_before" => query.baseline_before = number(),
                "after" | "highlight_after" => query.after = number(),
                "before" | "highlight_before" => query.before = number(),
                "points" | "max_points" => {
                    let points = nd_text::number::str2ul(value.as_bytes());
                    query.points = usize::try_from(points).unwrap_or(usize::MAX);
                }
                "timeout" => query.timeout_ms = number(),
                "cardinality_limit" | "limit" => {
                    let parsed = limit(value).ok_or(
                        "Weights limits must be nonnegative integers within the supported range.",
                    )?;
                    if name == "limit" {
                        plain_limit = parsed;
                    } else {
                        cardinality_limit = Some(parsed);
                    }
                }
                "group" if !multinode => query.grouping = time_grouping(Some(value)),
                "time_group" if multinode => query.grouping = time_grouping(Some(value)),
                "group_options" if !multinode => this.time_group_options = text(),
                "time_group_options" if multinode => this.time_group_options = text(),
                "options" => asked |= options(value),
                "method" => query.method = Method::parse(value),
                "context" | "contexts" if !multinode => this.scope.contexts = text(),
                "scope_nodes" if multinode => this.scope.nodes = text(),
                "scope_contexts" if multinode => this.scope.contexts = text(),
                "scope_instances" if multinode => this.scope.instances = text(),
                "scope_labels" if multinode => this.scope.labels = text(),
                "scope_dimensions" if multinode => this.scope.dimensions = text(),
                "nodes" if multinode => this.select.nodes = text(),
                "contexts" if multinode => this.select.contexts = text(),
                "instances" if multinode => this.select.instances = text(),
                "dimensions" if multinode => this.select.dimensions = text(),
                "labels" if multinode => this.select.labels = text(),
                "alerts" if multinode => this.alerts = text(),
                "group_by" | "group_by[0]" if multinode => this.group_by = GroupBy::parse(value),
                // grouping by label is not offered
                "aggregation" | "aggregation[0]" if multinode => {
                    this.aggregation = Aggregation::parse(value);
                }
                _ => {}
            }
        }
        query.tier = params.tier(tiers);
        if query.tier.is_some() {
            asked |= Options::SELECTED_TIER;
        } else if asked.contains(Options::SELECTED_TIER) {
            query.tier = Some(0);
        }
        // what the engine needs, whatever was asked
        query.options = Options::UNALIGNED | Options::NULL2ZERO;
        // asking for a tier is asking for an option, as in C
        query.options |= if asked.is_empty() {
            asked | Options::NONZERO
        } else {
            asked
        };
        if query.options.contains(Options::PERCENTAGE) {
            query.options |= Options::ABSOLUTE;
        }
        if query.options.contains(Options::DEBUG) {
            query.options.remove(Options::MINIFY);
        }
        query.limit = cardinality_limit.unwrap_or(plain_limit);
        query.grouping_options = this.time_group_options.clone().unwrap_or_default();
        query
            .grouping
            .check_options(&query.grouping_options)
            .map_err(|_| "Invalid time-group condition.")?;
        this.group_by
            .remove(GroupBy::LABEL | GroupBy::SELECTED | GroupBy::PERCENTAGE_OF_INSTANCE);
        this.query = query;
        Ok(this)
    }
}

/// `{"error": text}`, the form of these endpoints.
fn failure(code: u16, text: &str) -> Reply {
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_string("error", text);
    Reply::json(json.finalize()).code(code)
}

/// What the answers are written from.
struct Scored<'a> {
    request: &'a WeightsRequest,
    weights: &'a nd_weights::Weights,
    metrics: &'a [MetricInput],
}

impl MetricWeights {
    /// Whether C answers with one query of all metrics. It does so for this case, and goes metric by metric
    /// for every other one.
    fn one_query(&self, request: &WeightsRequest) -> bool {
        let by_value = matches!(request.query.method, Method::Value | Method::AnomalyRate);
        let contexts = [&request.select.contexts, &request.scope.contexts]
            .iter()
            .any(|c| c.as_deref().is_some_and(|c| c != "*"));
        self.shape == WeightsShape::Multinode && by_value && contexts
    }

    fn selected(
        &self,
        caller: &Caller<'_>,
        request: &WeightsRequest,
        windows: &Windows,
    ) -> Result<Vec<MetricInput>, ApiError> {
        let v1 = self.shape != WeightsShape::Multinode;
        let named = request.select.dimensions.is_some() || request.scope.dimensions.is_some();
        let highlight = windows.highlight;
        let picked = self.data.select(
            &Selector {
                scope: &request.scope,
                select: &request.select,
                alerts: request.alerts.as_deref(),
                label_key: None,
                window: Timeframe {
                    after: highlight.after,
                    before: highlight.before,
                    now: request.query.now,
                },
                match_ids: request.query.options.contains(Options::MATCH_IDS),
                match_names: request.query.options.contains(Options::MATCH_NAMES),
                // one query has the other dimensions only as parts of the total of a percentage
                all_dimensions: if self.one_query(request) {
                    request.query.options.contains(Options::PERCENTAGE)
                } else {
                    !named
                },
                host: v1.then_some(caller.host.machine_guid),
                chart: None,
                covers: Some(&|first, last, collected| windows.covered_by(first, last, collected)),
            },
            &caller.control,
        )?;
        Ok(picked.metrics)
    }
}

impl Operation for MetricWeights {
    type Request = Result<WeightsRequest, &'static str>;

    fn parse(&self, call: &Call<'_>) -> Result<Self::Request, ApiError> {
        let tiers = self.data.tier_count();
        Ok(WeightsRequest::parse(
            self.shape,
            &call.params,
            tiers,
            call.caller.now,
        ))
    }

    fn timeout_ms(&self, request: &Self::Request) -> u64 {
        let ms = request.as_ref().map_or(0, |r| r.query.timeout_ms);
        // the engine has the same least
        if ms == 0 { 0 } else { ms.max(1000) as u64 }
    }

    fn run(&self, caller: &Caller<'_>, request: &Self::Request) -> Result<Reply, ApiError> {
        let request = match request {
            Ok(request) => request,
            Err(text) => return Ok(failure(400, text)),
        };
        let received = Instant::now();
        let mut query = request.query.clone();
        query.now = caller.now;
        query.smoothing = self.data.smoothing;
        query.as_one_query = self.one_query(request);
        let refused = |error: Error| {
            let code = match error {
                Error::Query(nd_query::QueryError::Timeout) => return failure(504, "timed out"),
                Error::Query(nd_query::QueryError::Cancelled) => {
                    return failure(499, "interrupted");
                }
                Error::Query(nd_query::QueryError::Internal) => 500,
                _ => 400,
            };
            failure(code, &error.to_string())
        };
        let windows = match Windows::new(&query) {
            Ok(windows) => windows,
            Err(error) => return Ok(refused(error)),
        };
        let metrics = match self.selected(caller, request, &windows) {
            Ok(selected) => selected,
            Err(ApiError::Timeout) => return Ok(failure(504, "timed out")),
            Err(ApiError::Cancelled) => return Ok(failure(499, "interrupted")),
            Err(error) => return Err(error),
        };

        let done = AtomicUsize::new(0);
        let all = metrics.iter().filter(|m| m.role != Role::Excluded).count() as u64;
        self.transactions.expect(caller.transaction, all);
        let tick = || {
            let done = done.load(Relaxed) as u64;
            self.transactions.report(caller.transaction, done, all);
        };
        let scored = watched(&caller.control, Some(&tick), |cancelled| {
            run(
                &query,
                &metrics,
                &EngineControl {
                    deadline: caller.control.deadline,
                    cancelled: Some(cancelled),
                    max_cells: self.data.max_cells,
                    threads: self.data.threads,
                },
                Some(&done),
            )
        });
        let weights = match scored {
            Ok(weights) => weights,
            Err(error) => return Ok(refused(error)),
        };
        let cost = &weights.statistics;
        caller.queried(
            QuerySource::Weights,
            cost.db_queries,
            cost.db_points,
            cost.result_points,
        );

        let scored = Scored {
            request,
            weights: &weights,
            metrics: &metrics,
        };
        let body = match self.shape {
            WeightsShape::Correlations => v1::by_chart(&scored),
            WeightsShape::Contexts => v1::by_context(&scored),
            WeightsShape::Multinode => Some(multinode::write(
                &scored,
                &self.data.versions(None),
                &self.data.agents.localhost(),
                caller.now,
                received,
            )),
        };
        let reply = match body {
            Some(body) => Reply::new(ContentType::Json, body),
            None => failure(404, "no results produced."),
        };
        // never cached, as in C: samples of a window can still arrive by replication
        Ok(reply)
    }
}

/// `result_limit`, when there was a limit.
fn result_limit(json: &mut JsonWriter, limit: usize, total: usize, returned: usize, unit: &str) {
    if limit == 0 {
        return;
    }
    json.member_add_object("result_limit");
    json.member_add_uint64("limit", limit as u64);
    json.member_add_uint64("total", total as u64);
    json.member_add_uint64("returned", returned as u64);
    json.member_add_string("unit", unit);
    json.member_add_boolean("truncated", total > returned);
    json.member_add_string("summary_scope", "all");
    json.object_close();
}

/// The counters of the database, as both headers have them.
fn statistics(json: &mut JsonWriter, weights: &nd_weights::Weights, tiers: usize) {
    let s = &weights.statistics;
    json.member_add_uint64("db_queries", s.db_queries);
    json.member_add_uint64("query_result_points", s.result_points);
    json.member_add_uint64("binary_searches", 0);
    json.member_add_uint64("db_points_read", s.db_points);
    json.member_add_array("db_points_per_tier");
    for points in s.db_points_per_tier.iter().take(tiers) {
        json.add_array_item_uint64(*points);
    }
    json.array_close();
}

/// The times of one window of the answer.
fn times(json: &mut JsonWriter, keys: [&str; 2], after: Seconds, before: Seconds, rfc3339: bool) {
    json.member_add_time_t_formatted(keys[0], after, rfc3339);
    json.member_add_time_t_formatted(keys[1], before, rfc3339);
}

/// How many database tiers the metrics have.
fn tiers(metrics: &[MetricInput]) -> usize {
    metrics
        .iter()
        // excluded ones come without their database
        .filter(|m| m.role != Role::Excluded)
        .map(|m| m.tiers.len())
        .max()
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use nd_http::Auth;
    use serde_json::json;

    use super::*;
    use crate::testing::World;

    #[test]
    fn answers_of_weights_are_not_cached() {
        let spec = json!({"now": 1_800_000_000, "agent": {"guid": "11111111-2222-3333-4444-555555555555",
            "hostname": "agent"}, "hosts": []});
        let world = World::new(&spec);
        let auth = Auth::default();
        let now = 1_800_000_000;
        let (caller, _) = world.caller("/api/v3/weights", now, &auth);
        let operation = MetricWeights {
            data: world.data.clone(),
            shape: WeightsShape::Multinode,
            transactions: Transactions::new(),
        };
        for query in [
            "method=value&after=1799999000&before=1799999600",
            "method=value",
        ] {
            let tiers = world.data.tier_count();
            let request =
                WeightsRequest::parse(WeightsShape::Multinode, &Params::new(query), tiers, now);
            let reply = operation.run(&caller, &request).unwrap();
            let mut response = nd_http::Response::default();
            reply.write(&mut response);
            assert!(!response.cacheable, "{query}");
        }
    }

    #[test]
    fn the_option_of_a_tier_without_a_tier_means_the_first() {
        for query in ["options=selected-tier", "options=selected-tier&tier=9"] {
            let params = Params::new(query);
            let request = WeightsRequest::parse(WeightsShape::Multinode, &params, 3, 0).unwrap();
            assert_eq!(request.query.tier, Some(0), "{query}");
        }
    }
}
