//! The `rows` operation against the existing request as its oracle: one
//! question asked of both, each walked page by page to the end of its
//! window, and the records compared.
//!
//! The two order the rows of one instant across files differently (the
//! existing cursor by the file's sequence number, an identity by the file's
//! full identity), so the comparison is: the same number of records, the
//! same times in the same order, and the same records in the same order
//! within each file (so the same records at each instant as a set). A record is
//! its time, its file's sequence number and its values by field, a field of
//! several values joined with `", "` as the existing table shows it.

use std::collections::BTreeMap;

use otel_bridge::function::{FunctionCallContext, FunctionHandler, ProgressState};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::ledger::OtelLogsHandler;
use crate::ledger::rpc::LogsOpsHandler;

const NS_PER_US: i64 = 1_000;
const NS_PER_S: i64 = 1_000_000_000;
/// The rows of the existing request's pages.
const OLD_PAGE: usize = 100;
/// Values longer than this are cut by `rows`; such values are compared as
/// "long" only.
const CUT_BYTES: usize = 16 * 1024;
/// A walk longer than this is a bug of the walk.
const MAX_PAGES: usize = 1_000_000;

/// One question both can ask.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub after: u32,
    pub before: u32,
    /// `in` on one field: a selection of the existing request.
    #[serde(default)]
    pub selection: Option<(String, Vec<String>)>,
    #[serde(default)]
    pub forward: bool,
    /// An instant in microseconds, the existing request's unit.
    #[serde(default)]
    pub anchor_us: Option<u64>,
    /// The rows of a `rows` page, at most 500.
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// Members merged into every request of the existing request (for
    /// example `selections` on several keys, the stream selector, `query`).
    #[serde(default)]
    pub old: Option<Value>,
    /// Members merged into the `rows` query (`where`, `text`) asking the
    /// same as [`Self::old`].
    #[serde(default)]
    pub query: Option<Value>,
    /// Walk only until this many records are held on each side, and compare
    /// the records of the instants both walks read whole: those nearer the
    /// start than the nearer of the two walks' last instants. Without it
    /// both walk to the end of the window.
    #[serde(default)]
    pub max_rows: Option<usize>,
}

fn default_limit() -> usize {
    500
}

/// What the walks gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub old_rows: usize,
    pub new_rows: usize,
    pub old_pages: usize,
    pub new_pages: usize,
    /// With [`Case::max_rows`]: the records compared (both sides), after the
    /// cut at the last instant both read whole.
    pub compared: usize,
    /// Values longer than `rows` returns whole, compared as "long" only.
    pub long_values: usize,
    /// The first difference found, if any.
    pub difference: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Rec {
    ts: i64,
    seq: u64,
    values: BTreeMap<String, String>,
}

fn ctx() -> FunctionCallContext {
    FunctionCallContext::new(
        "rows-check".to_string(),
        ProgressState::new(),
        CancellationToken::new(),
    )
}

/// The operations' answer to `body` as JSON.
pub(crate) async fn answer_op(ops: &LogsOpsHandler, body: Value) -> anyhow::Result<Value> {
    match ops.on_call(ctx(), body).await {
        Ok(response) => Ok(serde_json::to_value(response)?),
        Err(netdata_plugin_error::NetdataPluginError::BadRequestJson { body }) => {
            Err(anyhow::anyhow!("refused: {body}"))
        }
        Err(e) => Err(anyhow::anyhow!("{e}")),
    }
}

async fn answer_old(old: &OtelLogsHandler, body: Value) -> anyhow::Result<Value> {
    let request: <OtelLogsHandler as FunctionHandler>::Request = serde_json::from_value(body)?;
    let response = old
        .on_call(ctx(), request)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(serde_json::to_value(response)?)
}

/// A value as compared: "long" when `rows` would cut it.
fn compared(value: &str) -> String {
    if value.len() > CUT_BYTES {
        "<long>".to_string()
    } else {
        value.to_string()
    }
}

/// The records of one page of the existing request, in page order.
fn old_page(v: &Value, forward: bool) -> anyhow::Result<Vec<(Rec, String)>> {
    let columns = v["columns"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("an answer without columns: {v}"))?;
    let mut field_columns: Vec<(&str, usize)> = Vec::new();
    let mut cursor_column = None;
    for (name, column) in columns {
        let index = column["index"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("a column without an index"))?
            as usize;
        match name.as_str() {
            "cursor" => cursor_column = Some(index),
            "timestamp" | "severity" => {}
            _ => field_columns.push((name, index)),
        }
    }
    let cursor_column = cursor_column.ok_or_else(|| anyhow::anyhow!("no cursor column"))?;

    let mut out = Vec::new();
    for row in v["data"].as_array().into_iter().flatten() {
        let cursor = row[cursor_column]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("a row without a cursor"))?
            .to_string();
        let mut parts = cursor.split(':');
        let ts: i64 = parts.next().unwrap_or_default().parse()?;
        let seq: u64 = parts.next().unwrap_or_default().parse()?;
        let mut values = BTreeMap::new();
        for (name, index) in &field_columns {
            if let Some(value) = row[*index].as_str() {
                values.insert(name.to_string(), compared(value));
            }
        }
        out.push((Rec { ts, seq, values }, cursor));
    }
    // The existing request lists a page newest first in both directions.
    if forward {
        out.reverse();
    }
    Ok(out)
}

/// The records of one `rows` answer, in page order, with their ids.
fn new_page(v: &Value) -> anyhow::Result<(Vec<(Rec, String)>, usize)> {
    let resources = v["resources"].as_array().cloned().unwrap_or_default();
    let scopes = v["scopes"].as_array().cloned().unwrap_or_default();
    let mut long = 0;
    let mut out = Vec::new();
    for row in v["rows"].as_array().into_iter().flatten() {
        let id = row["id"].as_str().unwrap_or_default().to_string();
        let record = sfsq::logs::RecordId::decode(&id)
            .ok_or_else(|| anyhow::anyhow!("a row with an id that is not one: {id}"))?;

        let mut pairs: Vec<(String, String)> = Vec::new();
        let text = |v: &Value| v.as_str().map(str::to_string);
        let resource = &resources[row["resource"].as_u64().unwrap_or_default() as usize];
        for pair in resource.as_array().into_iter().flatten() {
            if let (Some(k), Some(v)) = (text(&pair[0]), text(&pair[1])) {
                pairs.push((format!("resource.attributes.{k}"), v));
            }
        }
        let scope = &scopes[row["scope"].as_u64().unwrap_or_default() as usize];
        if let Some(name) = text(&scope["name"]) {
            pairs.push(("scope.name".to_string(), name));
        }
        if let Some(version) = text(&scope["version"]) {
            pairs.push(("scope.version".to_string(), version));
        }
        for pair in scope["attributes"].as_array().into_iter().flatten() {
            if let (Some(k), Some(v)) = (text(&pair[0]), text(&pair[1])) {
                pairs.push((format!("scope.attributes.{k}"), v));
            }
        }
        for key in ["severity_text", "severity_number", "event_name", "body"] {
            if let Some(value) = text(&row[key]) {
                pairs.push((key.to_string(), value));
            }
        }
        for pair in row["fields"].as_array().into_iter().flatten() {
            if let (Some(k), Some(v)) = (text(&pair[0]), text(&pair[1])) {
                pairs.push((k, v));
            }
        }

        let mut cut: Vec<String> = Vec::new();
        for entry in row["cut"].as_array().into_iter().flatten() {
            if let Some(key) = text(&entry[0]) {
                cut.push(key);
            }
        }
        long += cut.len();

        // A field's distinct values in stored order, joined as the existing
        // table joins them.
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (key, value) in pairs {
            let values = grouped.entry(key).or_default();
            if !values.contains(&value) {
                values.push(value);
            }
        }
        let mut values = BTreeMap::new();
        for (key, distinct) in grouped {
            let value = if cut.contains(&key) {
                "<long>".to_string()
            } else {
                compared(&distinct.join(", "))
            };
            values.insert(key, value);
        }
        out.push((
            Rec {
                ts: record.timestamp_ns,
                seq: record.file.seq,
                values,
            },
            id,
        ));
    }
    Ok((out, long))
}

/// Walk `case` with the existing request and with `rows`, and compare.
pub(crate) async fn check(
    old: &OtelLogsHandler,
    ops: &LogsOpsHandler,
    case: &Case,
) -> anyhow::Result<Outcome> {
    let direction = if case.forward { "forward" } else { "backward" };
    let window = i64::from(case.after) * NS_PER_S..i64::from(case.before) * NS_PER_S;

    let mut old_base = json!({"after": case.after, "before": case.before, "last": OLD_PAGE,
                              "direction": direction});
    let mut query = json!({"after": case.after, "before": case.before});
    if let Some((key, values)) = &case.selection {
        old_base["selections"] = json!({ key: values });
        query["where"] = json!([{"key": key, "op": "in", "values": values}]);
    }
    merge(&mut old_base, case.old.as_ref());
    merge(&mut query, case.query.as_ref());
    let enough = |held: usize| case.max_rows.is_some_and(|max| held >= max);

    let mut old_rows = Vec::new();
    let mut old_pages = 0;
    let mut old_stopped = false;
    let mut anchor = case.anchor_us.map(|us| json!(us));
    loop {
        if enough(old_rows.len()) {
            old_stopped = true;
            break;
        }
        let mut body = old_base.clone();
        if let Some(anchor) = &anchor {
            body["anchor"] = anchor.clone();
        }
        let page = old_page(&answer_old(old, body).await?, case.forward)?;
        old_pages += 1;
        let Some((_, last)) = page.last() else {
            break;
        };
        anchor = Some(json!(last.clone()));
        for (rec, _) in page {
            // The existing request reads a window snapped outward to its
            // chart's buckets.
            if window.contains(&rec.ts) {
                old_rows.push(rec);
            }
        }
        anyhow::ensure!(old_pages < MAX_PAGES, "the existing request did not end");
    }

    // The existing request's time anchor is the place after the rows of its
    // instant: backward it takes them, forward it does not.
    // The same request every call, its anchor as asked: the answer's `next`
    // alone continues the walk.
    let anchor = case.anchor_us.map(|us| {
        let ns = us as i64 * NS_PER_US;
        json!({"time": ns.to_string(), "inclusive": true})
    });
    let mut next: Option<Value> = None;
    let mut new_rows = Vec::new();
    let mut new_pages = 0;
    let mut long_values = 0;
    // Where the last call started: a call asked from the same place again
    // gives the same answer, so the walk would not move.
    let mut last_place: Option<(Option<Value>, Option<Value>)> = None;
    let mut new_stopped = false;
    loop {
        if enough(new_rows.len()) {
            new_stopped = true;
            break;
        }
        let mut body = json!({"op": "rows", "query": query, "limit": case.limit,
                              "direction": direction, "max_bytes": 8 * 1024 * 1024});
        if let Some(anchor) = &anchor {
            body["anchor"] = anchor.clone();
        }
        if let Some(next) = &next {
            body["next"] = next.clone();
        }
        let place = (anchor.clone(), next.clone());
        anyhow::ensure!(
            last_place.as_ref() != Some(&place),
            "the rows walk did not move: {place:?} asked again"
        );
        last_place = Some(place);
        let v = answer_op(ops, body).await?;
        new_pages += 1;
        let (page, long) = new_page(&v)?;
        long_values += long;
        for (rec, _) in page {
            new_rows.push(rec);
        }
        let status = &v["status"];
        if status["complete"] == true {
            break;
        }
        next = Some(status["next"].clone());
        anyhow::ensure!(new_pages < MAX_PAGES, "the rows walk did not end");
    }

    let (old_held, new_held) = (old_rows.len(), new_rows.len());
    // A walk stopped early read every instant before its last one whole; the
    // records nearer the start than the nearer of those last instants are
    // what both read whole.
    let mut edges = Vec::new();
    if old_stopped && let Some(last) = old_rows.last() {
        edges.push(last.ts);
    }
    if new_stopped && let Some(last) = new_rows.last() {
        edges.push(last.ts);
    }
    let edge = if case.forward {
        edges.into_iter().min()
    } else {
        edges.into_iter().max()
    };
    if let Some(edge) = edge {
        let before_edge = |rec: &Rec| {
            if case.forward {
                rec.ts < edge
            } else {
                rec.ts > edge
            }
        };
        old_rows.retain(before_edge);
        new_rows.retain(before_edge);
    }

    Ok(Outcome {
        old_rows: old_held,
        new_rows: new_held,
        old_pages,
        new_pages,
        compared: old_rows.len(),
        long_values,
        difference: difference(&old_rows, &new_rows),
    })
}

/// Merge the members of `extra` (an object) into `into`.
pub(crate) fn merge(into: &mut Value, extra: Option<&Value>) {
    for (key, value) in extra.and_then(Value::as_object).into_iter().flatten() {
        into[key] = value.clone();
    }
}

/// The first way `new` differs from `old`, if any.
fn difference(old: &[Rec], new: &[Rec]) -> Option<String> {
    if old.len() != new.len() {
        return Some(format!(
            "{} records from the existing request, {} from rows",
            old.len(),
            new.len()
        ));
    }
    for (i, (a, b)) in old.iter().zip(new).enumerate() {
        if a.ts != b.ts {
            return Some(format!(
                "record {i}: time {} from the existing request, {} from rows",
                a.ts, b.ts
            ));
        }
    }

    // In order within each file.
    let mut by_file: BTreeMap<u64, (Vec<&Rec>, Vec<&Rec>)> = BTreeMap::new();
    for rec in old {
        by_file.entry(rec.seq).or_default().0.push(rec);
    }
    for rec in new {
        by_file.entry(rec.seq).or_default().1.push(rec);
    }
    for (seq, (a, b)) in &by_file {
        if a != b {
            let at = a.iter().zip(b).position(|(x, y)| x != y);
            return Some(format!(
                "file {seq}: the records differ (first at {at:?}: {:?} against {:?})",
                at.and_then(|i| a.get(i)),
                at.and_then(|i| b.get(i)),
            ));
        }
    }

    None
}
