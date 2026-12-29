// SPDX-License-Identifier: GPL-3.0-or-later
//! `find_correlated_metrics`, `find_anomalous_metrics` and `find_unstable_metrics`: every metric gets a score, and
//! the strongest are listed. C: `mcp-tools-weights.c` and the MCP form of `weights.c`.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use nd_api::Watch;
use nd_api::data::Scope;
use nd_api::selection::Selector;
use nd_api::{ApiError, Caller, Endpoint};
use nd_query::{Control, MetricInput, Options, QueryError, TimeGrouping, Timeframe};
use nd_weights::{Error, Method, Request, Weights, Windows};
use serde_json::{Value, json};

use crate::Run;
use crate::error::McpError;
use crate::params::{self, List, Params};

const DEFAULT_WINDOW: (i64, i64) = (-3600, 0);
const POINTS: usize = 500;
const DEFAULT_LIMIT: u64 = 50;
const MIN_LIMIT: usize = 30;
const DEFAULT_TIMEOUT: u64 = 300;
const MAX_TIMEOUT: u64 = 3600;
/// Bytes of memory that a row of the table takes, roughly.
const ROW_MEMORY: usize = 1024;

/// The baseline that is not given is this many times the window.
const BASELINE_TIMES: i64 = 4;
/// The daemon's own metrics, and the interrupts, which are too noisy to say anything.
const CONTEXTS: &str = "!netdata.*|!system.interrupts|!system.intr|!cpu.interrupts|*";

#[derive(Clone, Copy)]
pub(super) enum Find {
    Correlated,
    Anomalous,
    Unstable,
}

impl Find {
    fn tool(self) -> &'static str {
        match self {
            Self::Correlated => "find_correlated_metrics",
            Self::Anomalous => "find_anomalous_metrics",
            Self::Unstable => "find_unstable_metrics",
        }
    }
}

struct Question {
    query: Request,
    scope: Scope,
    /// The most rows of the answer.
    limit: usize,
}

fn question(run: &Run<'_>, arguments: &Params, find: Find) -> Result<Question, McpError> {
    let (after, before) = params::window(arguments, DEFAULT_WINDOW, false)?;
    let method = match find {
        Find::Correlated if params::string(arguments, "method") == Some("ks2") => Method::Ks2,
        Find::Correlated => Method::Volume,
        Find::Anomalous => Method::AnomalyRate,
        Find::Unstable => Method::Value,
    };
    let mut query = Request::new(method, after, before, run.now);
    if matches!(find, Find::Correlated) {
        let read = |name: &str| {
            let mut one = Params::new();
            if let Some(value) = arguments.get(name) {
                one.insert("after".into(), value.clone());
            }
            params::window(&one, (0, 0), true).map(|(after, _)| after)
        };
        let given = |name: &str| params::given(arguments, name).is_some();
        if given("baseline_after") || given("baseline_before") {
            query.baseline_after = read("baseline_after")?;
            query.baseline_before = read("baseline_before")?;
        }
        if query.baseline_after == 0 && query.baseline_before == 0 {
            let (after, before) = params::absolute((after, before), run.now);
            let window = before.saturating_sub(after);
            query.baseline_before = after;
            query.baseline_after = after.saturating_sub(window.saturating_mul(BASELINE_TIMES));
        }
    }

    let list = |name, tool| {
        List {
            name,
            required: false,
            tool: Some(tool),
        }
        .pattern(arguments)
    };
    let scope = Scope {
        contexts: list("metrics", "list_metrics")?,
        nodes: list("nodes", "list_nodes")?,
        instances: list("instances", "get_metrics_details")?,
        dimensions: list("dimensions", "get_metrics_details")?,
        labels: params::labels(arguments, "get_metrics_details")?,
    };
    let limit = params::given(arguments, "cardinality_limit")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_LIMIT);
    let limit = usize::try_from(limit).unwrap_or(usize::MAX).max(MIN_LIMIT);
    let timeout = params::timeout(arguments, DEFAULT_TIMEOUT, 1, MAX_TIMEOUT)?;

    query.points = POINTS;
    query.options = Options::UNALIGNED | Options::NULL2ZERO | Options::ABSOLUTE | Options::NONZERO;
    query.smoothing = run.deps().data.smoothing;
    query.timeout_ms = i64::try_from(timeout * 1000).unwrap_or(i64::MAX);
    query.measured_scores = true;
    // C scores these two by one query of all the metrics
    query.as_one_query = matches!(method, Method::AnomalyRate | Method::Value);
    if matches!(find, Find::Unstable) {
        query.grouping = TimeGrouping::from_name("cv").unwrap_or(query.grouping);
        query.grouping_options = "cv".into();
    }
    Ok(Question {
        query,
        scope,
        limit,
    })
}

fn failed(error: Error) -> McpError {
    match error {
        Error::Query(QueryError::Timeout) => timed_out(),
        Error::Query(QueryError::Cancelled) => McpError::failed("The request was cancelled"),
        Error::Query(QueryError::Internal) => McpError::failed("Internal error (HTTP 500)"),
        _ => McpError::bad_request("Invalid request parameters"),
    }
}

fn timed_out() -> McpError {
    McpError::failed("Request timed out - repeat the request with a longer timeout")
}

/// Runs `work` with a flag that says when the client does not wait any more.
fn watched<T>(caller: &Caller<'_>, work: impl FnOnce(&AtomicBool) -> T) -> T {
    let (gone, done) = (AtomicBool::new(false), AtomicBool::new(false));
    let Some(client) = caller.control.gone else {
        return work(&gone);
    };
    std::thread::scope(|threads| {
        let watch = std::thread::Builder::new().spawn_scoped(threads, || {
            while !done.load(Relaxed) && !gone.load(Relaxed) {
                gone.store(client(), Relaxed);
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        let result = work(&gone);
        done.store(true, Relaxed);
        if let Ok(watch) = watch {
            watch.thread().unpark();
        }
        result
    })
}

fn score(
    run: &Run<'_>,
    tool: &str,
    question: &Question,
) -> Result<(Vec<MetricInput>, Weights), McpError> {
    let data = &run.deps().data;
    let query = &question.query;
    let mut caller = run.caller(run.client.host.clone());
    caller.control.deadline = Instant::now().checked_add(Duration::from_millis(
        query.timeout_ms.unsigned_abs().max(1000),
    ));
    let windows = Windows::new(query).map_err(failed)?;
    let select = Scope {
        contexts: Some(CONTEXTS.into()),
        ..Scope::default()
    };
    let highlight = windows.highlight;
    let picked = data
        .select(
            &Selector {
                scope: &question.scope,
                select: &select,
                alerts: None,
                label_key: None,
                window: Timeframe {
                    after: highlight.after,
                    before: highlight.before,
                    now: query.now,
                },
                match_ids: false,
                match_names: false,
                all_dimensions: !query.as_one_query && question.scope.dimensions.is_none(),
                host: None,
                chart: None,
                covers: Some(&|first, last, collected| windows.covered_by(first, last, collected)),
            },
            &caller.control,
        )
        .map_err(|error| match error {
            ApiError::Timeout => timed_out(),
            error => McpError::api(tool, error),
        })?;
    let weights = watched(&caller, |cancelled| {
        let control = Control {
            deadline: caller.control.deadline,
            cancelled: Some(cancelled),
            max_cells: data.max_cells,
            threads: data.threads,
        };
        nd_weights::run(query, &picked.metrics, &control, None)
    })
    .map_err(failed)?;
    Ok((picked.metrics, weights))
}

/// The table: a row for each of the strongest metrics, the strongest first.
fn table(
    method: Method,
    limit: usize,
    metrics: &[MetricInput],
    weights: &Weights,
    watch: &Watch<'_>,
) -> Value {
    let (score, method_name) = match method {
        Method::Ks2 => ("KS2 Score", "ks2"),
        Method::Volume => ("Volume Score", "volume"),
        Method::AnomalyRate => ("Anomaly Rate", "anomaly-rate"),
        Method::Value => ("Coefficient of Variation", "value"),
    };
    // as many rows as the agent has metrics, when so many are asked
    watch.besides(weights.results.len().min(limit).saturating_mul(ROW_MEMORY));
    let rows: Vec<Value> = weights
        .strongest(metrics, limit)
        .into_iter()
        .take_while(|_| watch.more(0))
        .filter_map(|weight| {
            let metric = metrics.get(weight.metric)?;
            let instance = &metric.instance;
            let stats = &weight.highlighted;
            let labels = (!instance.labels.is_empty()).then(|| {
                instance
                    .labels
                    .iter()
                    .map(|(name, value)| (name.clone(), Value::from(value.as_str())))
                    .collect::<serde_json::Map<_, _>>()
            });
            // a number that is not finite is `null`
            Some(json!([
                weight.value,
                stats.min,
                stats.max,
                stats.sum / stats.count as f64,
                stats.count,
                stats.anomaly_count,
                instance.node.hostname.to_string(),
                instance.context.id.to_string(),
                instance.id.to_string(),
                metric.name.to_string(),
                labels,
            ]))
        })
        .collect();
    let returned = rows.len();
    let mut metadata = json!({
        "total_time_series_analyzed": weights.examined,
        "total_time_series_returned": returned,
        "method": method_name,
    });
    if weights.results.len() > returned {
        metadata["cardinality_limit"] = limit.into();
        metadata["truncated"] = true.into();
    }
    json!({
        "columns": [
            score,
            "Minimum Sample Value",
            "Maximum Sample Value",
            "Average Sample Value",
            "# of Samples in Window",
            "# of Anomalous Samples in Window",
            "Hostname",
            "Context / Metric Name",
            "Metrics Instance",
            "Dimension",
            "Instance Labels",
        ],
        "results": rows,
        "metadata": metadata,
    })
}

pub(super) fn find(run: &Run<'_>, arguments: &Params, find: Find) -> Result<Vec<String>, McpError> {
    super::allow(run, find.tool(), Endpoint::Weights)?;
    let question = question(run, arguments, find)?;
    let (metrics, weights) = score(run, find.tool(), &question)?;
    let caller = run.caller(run.client.host.clone());
    let watch = Watch::new(&caller);
    let table = table(
        question.query.method,
        question.limit,
        &metrics,
        &weights,
        &watch,
    );
    let text = table.to_string();
    let text = watch
        .finish(text)
        .map_err(|error| McpError::api(find.tool(), error))?;
    Ok(vec![text])
}
