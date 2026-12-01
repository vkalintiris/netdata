//! The `stats` operation against the existing request as its oracle: one
//! question asked of both, `stats` continued with its `next` until the
//! window is complete, and the counts compared.
//!
//! The existing request answers on its own grid (a bucket width it picks
//! from the window, the window snapped outward to it), so a case's window is
//! aligned to that grid and `stats` asks the same step with origin 0. Then:
//!
//! - the total of matches (`items.matched`) equals the sum of the buckets;
//! - per bucket of its histogram, each value's count and `(unset)` equal the
//!   `stats` buckets of that slot added over the calls (`by` and `null`);
//! - each facet's values equal the `values` of that key added over the
//!   calls. Both count under the query without the key's own condition.
//!
//! Only what the existing request can express is compared: one `in` on one
//! field, a histogram field and facets of low or mid class (it leaves out a
//! facet, and a file's histogram, where the field is of high class). Counts
//! are compared, never records, so a wide window fits in memory.

use std::collections::BTreeMap;

use otel_bridge::function::{FunctionCallContext, FunctionHandler, ProgressState};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::ledger::OtelLogsHandler;
use crate::ledger::rpc::LogsOpsHandler;

/// A walk longer than this is a bug of the walk.
const MAX_CALLS: usize = 100_000;

/// One question both can ask.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub after: u32,
    pub before: u32,
    /// `in` on one field: a selection of the existing request.
    #[serde(default)]
    pub selection: Option<(String, Vec<String>)>,
    /// The histogram's field: `timeline.by`.
    pub by: String,
    /// The facets: the keys of `values`.
    #[serde(default)]
    pub facets: Vec<String>,
    /// When set, every continuation asks this many files instead of the
    /// count the answer judged from its pace, to force more calls.
    #[serde(default)]
    pub files: Option<usize>,
}

/// What the two walks gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub calls: usize,
    /// The existing request's `items.matched` and the sum of the buckets.
    pub old_total: u64,
    pub new_total: u64,
    /// Histogram buckets with a match, and facet values, compared.
    pub buckets: usize,
    pub values: usize,
    /// The first difference found, if any.
    pub difference: Option<String>,
}

fn ctx() -> FunctionCallContext {
    FunctionCallContext::new(
        "stats-check".to_string(),
        ProgressState::new(),
        CancellationToken::new(),
    )
}

async fn answer_old(old: &OtelLogsHandler, body: Value) -> anyhow::Result<Value> {
    let request: <OtelLogsHandler as FunctionHandler>::Request = serde_json::from_value(body)?;
    let response = old
        .on_call(ctx(), request)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(serde_json::to_value(response)?)
}

/// Per slot of the grid: per value (`None` for no value) its count.
type Slots = BTreeMap<i64, BTreeMap<Option<String>, u64>>;
/// Per key: per value its count.
type Facets = BTreeMap<String, BTreeMap<String, u64>>;

/// What the existing request counted.
struct OldCounts {
    total: u64,
    slots: Slots,
    facets: Facets,
    /// Its window and bucket width, in seconds.
    grid: (u32, u32, u32),
}

/// The existing request's total, histogram by slot, facets, and its grid.
fn old_counts(v: &Value) -> anyhow::Result<OldCounts> {
    let total = v["items"]["matched"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("an answer without items.matched: {v}"))?;
    let view = &v["histogram"]["chart"]["view"];
    let grid = (
        view["after"].as_u64().unwrap_or_default() as u32,
        view["before"].as_u64().unwrap_or_default() as u32,
        view["update_every"].as_u64().unwrap_or(1) as u32,
    );
    let result = &v["histogram"]["chart"]["result"];
    let labels: Vec<&str> = result["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut slots = Slots::new();
    for point in result["data"].as_array().into_iter().flatten() {
        let point = point.as_array().cloned().unwrap_or_default();
        let ms = point.first().and_then(Value::as_i64).unwrap_or_default();
        let slot = (ms / 1000).div_euclid(i64::from(grid.2));
        for (item, label) in point.iter().skip(1).zip(labels.iter().skip(1)) {
            let count = item[0].as_u64().unwrap_or_default();
            if count == 0 {
                continue;
            }
            let value = (*label != "(unset)").then(|| label.to_string());
            *slots.entry(slot).or_default().entry(value).or_insert(0) += count;
        }
    }
    let mut facets = Facets::new();
    for facet in v["facets"].as_array().into_iter().flatten() {
        let key = facet["id"].as_str().unwrap_or_default().to_string();
        let values = facets.entry(key).or_default();
        for option in facet["options"].as_array().into_iter().flatten() {
            let count = option["count"].as_u64().unwrap_or_default();
            if count > 0 {
                values.insert(option["id"].as_str().unwrap_or_default().to_string(), count);
            }
        }
    }
    Ok(OldCounts {
        total,
        slots,
        facets,
        grid,
    })
}

/// Walk `case` with the existing request and with `stats`, and compare.
pub(crate) async fn check(
    old: &OtelLogsHandler,
    ops: &LogsOpsHandler,
    case: &Case,
) -> anyhow::Result<Outcome> {
    let mut old_body = json!({"after": case.after, "before": case.before, "last": 1,
                              "histogram": case.by, "facets": case.facets});
    let mut query = json!({"after": case.after, "before": case.before});
    if let Some((key, values)) = &case.selection {
        old_body["selections"] = json!({ key: values });
        query["where"] = json!([{"key": key, "op": "in", "values": values}]);
    }
    let OldCounts {
        total: old_total,
        slots: old_slots,
        facets: old_facets,
        grid,
    } = old_counts(&answer_old(old, old_body).await?)?;
    anyhow::ensure!(
        (grid.0, grid.1) == (case.after, case.before),
        "the window [{}, {}) is not on the existing request's grid ({grid:?})",
        case.after,
        case.before
    );
    let step = grid.2;

    let mut values_asked = Vec::new();
    for key in &case.facets {
        values_asked.push(json!({"key": key}));
    }
    let mut body = json!({"op": "stats", "query": query,
                          "timeline": {"step": step, "origin": 0, "by": case.by}});
    if !values_asked.is_empty() {
        body["values"] = json!(values_asked);
    }

    let mut new_total = 0;
    let mut new_slots = Slots::new();
    let mut new_facets = Facets::new();
    let mut calls = 0;
    let mut next: Option<Value> = None;
    let mut last_after: Option<u64> = None;
    loop {
        let mut call = body.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = super::rows_check::answer_op(ops, call).await?;
        calls += 1;
        let status = &v["status"];
        let after = status["covered"]["after"].as_u64().unwrap_or_default();
        // Each call covers a part below the one before.
        anyhow::ensure!(
            last_after.is_none_or(|last| after < last),
            "the stats walk did not move: covered {} again",
            status["covered"]
        );
        last_after = Some(after);
        for bucket in v["timeline"]["buckets"].as_array().into_iter().flatten() {
            for member in ["uncounted", "unlisted"] {
                if bucket[member].as_u64().unwrap_or(0) > 0 {
                    anyhow::bail!("a bucket with {member} records cannot be compared: {bucket}");
                }
            }
            let start = bucket["start"].as_i64().unwrap_or_default();
            let slot = start.div_euclid(i64::from(step));
            new_total += bucket["count"].as_u64().unwrap_or_default();
            let entry = new_slots.entry(slot).or_default();
            for pair in bucket["by"].as_array().into_iter().flatten() {
                let value = pair[0].as_str().map(str::to_string);
                *entry.entry(value).or_insert(0) += pair[1].as_u64().unwrap_or_default();
            }
        }
        for found in v["values"].as_array().into_iter().flatten() {
            let key = found["key"].as_str().unwrap_or_default().to_string();
            if found["countable"] != true || found["truncated"] == true {
                anyhow::bail!("values of {key} that are not all counted cannot be compared");
            }
            let entry = new_facets.entry(key).or_default();
            for pair in found["values"].as_array().into_iter().flatten() {
                let value = pair[0].as_str().unwrap_or_default().to_string();
                *entry.entry(value).or_insert(0) += pair[1].as_u64().unwrap_or_default();
            }
        }
        if status["complete"] == true {
            break;
        }
        let mut continuation = status["next"].clone();
        if let Some(files) = case.files {
            continuation["files"] = json!(files);
        }
        next = Some(continuation);
        anyhow::ensure!(calls < MAX_CALLS, "the stats walk did not end");
    }
    // A facet the existing request left out (a field of high class in some
    // file) is not compared.
    new_facets.retain(|key, _| old_facets.contains_key(key));

    let mut difference = None;
    if old_total != new_total {
        difference = Some(format!(
            "{old_total} matches from the existing request, {new_total} in the buckets"
        ));
    } else if old_slots != new_slots {
        let mut first = None;
        for slot in old_slots.keys().chain(new_slots.keys()) {
            if old_slots.get(slot) != new_slots.get(slot) {
                first = Some(*slot);
                break;
            }
        }
        difference = first.map(|slot| {
            format!(
                "the bucket at {}: {:?} from the existing request, {:?} from stats",
                slot * i64::from(step),
                old_slots.get(&slot),
                new_slots.get(&slot)
            )
        });
    } else if old_facets != new_facets {
        let mut first = None;
        for key in old_facets.keys() {
            if old_facets.get(key) != new_facets.get(key) {
                first = Some(key.clone());
                break;
            }
        }
        difference = Some(format!("the values of {first:?} differ"));
    }

    let mut values = 0;
    for found in old_facets.values() {
        values += found.len();
    }
    Ok(Outcome {
        calls,
        old_total,
        new_total,
        buckets: old_slots.len(),
        values,
        difference,
    })
}
