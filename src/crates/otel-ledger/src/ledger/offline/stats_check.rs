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
//! Only what the existing request can express is compared: `in` on fields
//! (one through [`Case::selection`], more through [`Case::old`] and
//! [`Case::query`]), a histogram field and facets of low or mid class (it
//! leaves out a facet, and a file's histogram, where the field is of high
//! class). Counts are compared, never records, so a wide window fits in
//! memory.
//!
//! Where `stats` lists only part of a breakdown by design, less is compared,
//! and the outcome says so:
//!
//! - a bucket piece with `unlisted` (more than 200 values of `by` in a call)
//!   or `uncounted` records: for that slot, the existing request's values
//!   added (occurrences and `(unset)`) are compared with `stats`' listed
//!   values, `null` and `unlisted` added; per value it is not compared;
//! - `values` of a key that are `truncated` (more than 1,000 in a call) or
//!   not countable in some call: that key is not compared.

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
    /// Members merged into the existing request (for example `selections`
    /// on several keys, the stream selector).
    #[serde(default)]
    pub old: Option<Value>,
    /// Members merged into the `stats` query (`where`, `text`) asking the
    /// same as [`Self::old`].
    #[serde(default)]
    pub query: Option<Value>,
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
    /// Slots compared by their added breakdown only (see the module).
    pub partial_buckets: usize,
    /// `values` keys not compared (see the module).
    pub skipped: Vec<String>,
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
    super::rows_check::merge(&mut old_body, case.old.as_ref());
    super::rows_check::merge(&mut query, case.query.as_ref());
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
    // Per slot: the breakdown added (listed values, `null`, `unlisted`).
    let mut new_added: BTreeMap<i64, u64> = BTreeMap::new();
    let mut partial_slots = std::collections::BTreeSet::new();
    let mut skipped = std::collections::BTreeSet::new();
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
            let start = bucket["start"].as_i64().unwrap_or_default();
            let slot = start.div_euclid(i64::from(step));
            let unlisted = bucket["unlisted"].as_u64().unwrap_or(0);
            if unlisted > 0 || bucket["uncounted"].as_u64().unwrap_or(0) > 0 {
                partial_slots.insert(slot);
            }
            new_total += bucket["count"].as_u64().unwrap_or_default();
            let added = new_added.entry(slot).or_insert(0);
            *added += unlisted;
            let entry = new_slots.entry(slot).or_default();
            for pair in bucket["by"].as_array().into_iter().flatten() {
                // A pair names its series by index in the timeline's list.
                let series = pair[0].as_u64().unwrap_or(u64::MAX) as usize;
                let value = v["timeline"]["series"][series].as_str().map(str::to_string);
                let count = pair[1].as_u64().unwrap_or_default();
                *entry.entry(value).or_insert(0) += count;
                *added += count;
            }
        }
        for found in v["values"].as_array().into_iter().flatten() {
            let key = found["key"].as_str().unwrap_or_default().to_string();
            if found["countable"] != true || found["truncated"] == true {
                skipped.insert(key);
                continue;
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
    // file) is not compared, nor a key `stats` did not count whole.
    new_facets.retain(|key, _| old_facets.contains_key(key) && !skipped.contains(key));
    // The existing request adds facets of its own when none are asked:
    // only the keys asked of both are compared.
    let mut old_facets = old_facets;
    old_facets.retain(|key, _| case.facets.contains(key) && !skipped.contains(key));
    // Slots `stats` listed in part are compared by their added breakdown.
    let mut old_slots = old_slots;
    let mut old_added: BTreeMap<i64, u64> = BTreeMap::new();
    for slot in &partial_slots {
        let mut sum = 0;
        for count in old_slots.remove(slot).unwrap_or_default().values() {
            sum += count;
        }
        old_added.insert(*slot, sum);
        new_slots.remove(slot);
    }
    new_added.retain(|slot, _| partial_slots.contains(slot));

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
    } else if old_added != new_added {
        let mut first = None;
        for slot in old_added.keys() {
            if old_added.get(slot) != new_added.get(slot) {
                first = Some(*slot);
                break;
            }
        }
        difference = Some(format!(
            "the added breakdown of the bucket at {:?}: {:?} from the existing request, {:?} from stats",
            first.map(|slot| slot * i64::from(step)),
            first.and_then(|slot| old_added.get(&slot)),
            first.and_then(|slot| new_added.get(&slot)),
        ));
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
        partial_buckets: partial_slots.len(),
        skipped: skipped.into_iter().collect(),
        difference,
    })
}
