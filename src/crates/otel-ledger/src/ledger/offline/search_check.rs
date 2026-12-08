//! The `search` operation against `rows` and `stats` as its oracles: one
//! question asked with `search` until it is complete or hands over, and
//! compared three ways (the comparisons of the handler's tests, over real
//! files):
//!
//! - the sections of each answer equal those of `stats` asked over exactly
//!   the part the answer covers. A part without a second is checked as
//!   holding no bucket and no match: `stats` refuses an empty window;
//! - the lines of the series, then of `rows` continued from `then.rows`,
//!   equal the lines of `rows` alone, by identity and in order;
//! - the counts of the series, then of `stats` continued from `then.stats`
//!   to the end, add up to one `stats` answer over the range.
//!
//! The series runs under the budget of the case; the oracles answer under
//! fixed budgets, so `stats` is one call and a `rows` page ends only when
//! full. A budget of zero ends every call once the files of its leading
//! second are read (the most parts, the same on every machine); the
//! plugin's own budget gives parts that differ from run to run, and the
//! verdict must not.
//!
//! What is compared in part, by design of the answers:
//!
//! - the lines only as far as [`Case::max_rows`] on each side: a list of a
//!   question that matches often has no end worth walking to;
//! - in the added counts, a bucket's values of `by` where some call listed
//!   only part of them (`unlisted`), and the values of a key some call
//!   truncated or could not count: parts list different values there, so
//!   only the totals add up. Each part alone is still compared whole with
//!   its `stats` answer.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use super::rows_check::answer_op;
use crate::ledger::rpc::LogsOpsHandler;

/// A walk longer than this is a bug of the walk.
const MAX_CALLS: usize = 100_000;

/// The budget of the calls of the `search` series, and of the `rows` and
/// `stats` calls that continue it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Budget {
    /// Every call stops once the files of its leading second are read.
    Zero,
    /// A call ends only when its list is full or its window is read.
    Hour,
    /// The plugin's budgets.
    Paced,
}

impl std::str::FromStr for Budget {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "zero" => Ok(Budget::Zero),
            "hour" => Ok(Budget::Hour),
            "paced" => Ok(Budget::Paced),
            _ => Err(format!("`{name}` is not one of zero, hour, paced")),
        }
    }
}

impl Budget {
    /// The budget of a call, or `None` for the plugin's own.
    pub(super) fn fixed(self) -> Option<Duration> {
        match self {
            Budget::Zero => Some(Duration::ZERO),
            Budget::Hour => Some(super::FIXED_BUDGET),
            Budget::Paced => None,
        }
    }
}

/// One `search` question.
#[derive(Debug, Clone)]
pub struct Case {
    /// The `search` request, without `next`.
    pub request: Value,
    pub budget: Budget,
    /// The lines each side holds before the lists are compared.
    pub max_rows: usize,
}

/// What the walks gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The calls of the `search` series.
    pub calls: usize,
    /// Of them, those that covered no second.
    pub empty_parts: usize,
    /// The series ended with `then`.
    pub hands_over: bool,
    /// The lines compared, and those of the series alone.
    pub lines: usize,
    pub search_lines: usize,
    /// The calls of `rows` and of `stats` that continued the series.
    pub rows_calls: usize,
    pub stats_calls: usize,
    /// The matches of the range, from the timeline of `stats` alone (0
    /// when the question asks no timeline).
    pub total: u64,
    /// The first difference found, if any.
    pub difference: Option<String>,
}

/// The `search` request that asks the list of `rows` with the sections of
/// `stats`, two requests of the reference corpus; `None` when `rows` is not
/// the default list (forward, or from an anchor), which `search` refuses.
pub fn request(rows: &Value, stats: &Value) -> anyhow::Result<Option<Value>> {
    if rows.get("anchor").is_some() || rows.get("direction").is_some_and(|d| d != "backward") {
        return Ok(None);
    }
    anyhow::ensure!(
        rows["query"] == stats["query"],
        "the two requests ask different queries"
    );
    let mut body = json!({"op": "search", "query": rows["query"]});
    for (from, member) in [
        (rows, "limit"),
        (rows, "max_bytes"),
        (stats, "timeline"),
        (stats, "values"),
    ] {
        if let Some(value) = from.get(member) {
            body[member] = value.clone();
        }
    }
    Ok(Some(body))
}

/// `body`, a `search` request, as the request of `op` over the same query.
fn as_op(body: &Value, op: &str) -> Value {
    let mut out = json!({"op": op, "query": body["query"]});
    let members: &[&str] = match op {
        "rows" => &["limit", "max_bytes"],
        _ => &["timeline", "values"],
    };
    for member in members {
        if let Some(value) = body.get(*member) {
            out[*member] = value.clone();
        }
    }
    out
}

fn ids(v: &Value, into: &mut Vec<String>) {
    for row in v["rows"].as_array().into_iter().flatten() {
        into.push(row["id"].as_str().unwrap_or_default().to_string());
    }
}

fn uncounted(v: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    for issue in v["status"]["issues"].as_array().into_iter().flatten() {
        if issue["kind"] == "uncounted" {
            out.push(issue);
        }
    }
    out
}

/// The `search` series of `body`: its answers in order. Each call must end
/// in exactly one way, start where the call before ended, and, when it goes
/// on with `next`, have covered at least one more second.
async fn series(asked: &LogsOpsHandler, body: &Value) -> anyhow::Result<Vec<Value>> {
    let mut answers: Vec<Value> = Vec::new();
    let mut next: Option<Value> = None;
    let mut edge = body["query"]["before"].as_u64();
    loop {
        anyhow::ensure!(answers.len() < MAX_CALLS, "the search series did not end");
        let mut call = body.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = answer_op(asked, call).await?;
        let n = answers.len() + 1;
        let status = &v["status"];
        let (after, before) = (
            status["covered"]["after"].as_u64(),
            status["covered"]["before"].as_u64(),
        );
        anyhow::ensure!(
            before == edge && after <= before,
            "call {n} covers {}, the call before ended at {edge:?}",
            status["covered"]
        );
        let goes_on = status.get("next").cloned();
        let ways = [
            status["complete"] == true,
            goes_on.is_some(),
            v.get("then").is_some(),
        ];
        anyhow::ensure!(
            ways.iter().filter(|way| **way).count() == 1,
            "call {n} ends in {ways:?} (complete, next, then): not in one way"
        );
        if let Some(to) = &goes_on {
            anyhow::ensure!(
                after < before && to["op"] == "search" && to["before"].as_u64() == after,
                "call {n} covers {} and goes on with {to}",
                status["covered"]
            );
        }
        edge = after;
        answers.push(v);
        match goes_on {
            Some(to) => next = Some(to),
            None => return Ok(answers),
        }
    }
}

/// The answers of `ask` continued from `next` (or from the start) until
/// complete, or until they hold `max_rows` lines.
async fn to_the_end(
    ops: &LogsOpsHandler,
    ask: &Value,
    mut next: Option<Value>,
    max_rows: Option<usize>,
) -> anyhow::Result<(Vec<Value>, bool)> {
    let mut answers = Vec::new();
    let mut rows = 0;
    loop {
        anyhow::ensure!(answers.len() < MAX_CALLS, "the walk did not end");
        let mut call = ask.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = answer_op(ops, call).await?;
        let complete = v["status"]["complete"] == true;
        rows += v["rows"].as_array().map_or(0, Vec::len);
        next = Some(v["status"]["next"].clone());
        answers.push(v);
        if complete || max_rows.is_some_and(|max| rows >= max) {
            return Ok((answers, complete));
        }
    }
}

/// A slot's count, its records no file could count `by` for, and its
/// values of `by`: `None` when some piece listed only part of them.
type Slot = (u64, u64, Option<BTreeMap<String, u64>>);
/// A key's matches, those without the key, and its values: `None` when
/// some call truncated them.
type Key = (u64, u64, Option<BTreeMap<String, u64>>);

/// The buckets of `answers` added by slot of the grid, and their values
/// added by key (`None` for a key some call could not count).
fn added(answers: &[Value]) -> (BTreeMap<i64, Slot>, BTreeMap<String, Option<Key>>) {
    let mut slots: BTreeMap<i64, Slot> = BTreeMap::new();
    let mut keys: BTreeMap<String, Option<Key>> = BTreeMap::new();
    for v in answers {
        let timeline = &v["timeline"];
        let step = timeline["step"].as_i64().unwrap_or(1).max(1);
        let origin = timeline["origin"].as_i64().unwrap_or(0);
        for bucket in timeline["buckets"].as_array().into_iter().flatten() {
            let start = bucket["start"].as_i64().unwrap_or_default();
            let slot = slots
                .entry((start - origin).div_euclid(step))
                .or_insert_with(|| (0, 0, Some(BTreeMap::new())));
            slot.0 += bucket["count"].as_u64().unwrap_or_default();
            slot.1 += bucket["uncounted"].as_u64().unwrap_or_default();
            if bucket["unlisted"].as_u64().unwrap_or_default() > 0 {
                slot.2 = None;
            }
            for pair in bucket["by"].as_array().into_iter().flatten() {
                let series = &timeline["series"][pair[0].as_u64().unwrap_or(u64::MAX) as usize];
                if let Some(by) = &mut slot.2 {
                    *by.entry(series.to_string()).or_insert(0) +=
                        pair[1].as_u64().unwrap_or_default();
                }
            }
        }
        for found in v["values"].as_array().into_iter().flatten() {
            let key = keys
                .entry(found["key"].as_str().unwrap_or_default().to_string())
                .or_insert_with(|| Some((0, 0, Some(BTreeMap::new()))));
            if found["countable"] != true {
                *key = None;
            }
            let Some(key) = key else { continue };
            key.0 += found["matches"].as_u64().unwrap_or_default();
            key.1 += found["null"].as_u64().unwrap_or_default();
            if found["truncated"] == true {
                key.2 = None;
            }
            for pair in found["values"].as_array().into_iter().flatten() {
                if let Some(values) = &mut key.2 {
                    *values.entry(pair[0].to_string()).or_insert(0) +=
                        pair[1].as_u64().unwrap_or_default();
                }
            }
        }
    }
    (slots, keys)
}

/// The first way the added counts of the parts differ from the whole's.
/// Where one side has no list of values (see [`added`]) the lists are not
/// compared, the totals are.
fn added_difference(parts: &[Value], whole: &Value) -> Option<String> {
    let (part_slots, part_keys) = added(parts);
    let (whole_slots, whole_keys) = added(std::slice::from_ref(whole));
    for slot in part_slots.keys().chain(whole_slots.keys()) {
        let (a, b) = (part_slots.get(slot), whole_slots.get(slot));
        let same = match (a, b) {
            (Some(a), Some(b)) => {
                (a.0, a.1) == (b.0, b.1) && (a.2.is_none() || b.2.is_none() || a.2 == b.2)
            }
            _ => false,
        };
        if !same {
            return Some(format!(
                "slot {slot} of the timeline: the parts add up to {a:?}, stats alone gives {b:?}"
            ));
        }
    }
    for key in part_keys.keys().chain(whole_keys.keys()) {
        let same = match (part_keys.get(key), whole_keys.get(key)) {
            (Some(Some(a)), Some(Some(b))) => {
                (a.0, a.1) == (b.0, b.1) && (a.2.is_none() || b.2.is_none() || a.2 == b.2)
            }
            (Some(_), Some(_)) => true,
            _ => false,
        };
        if !same {
            return Some(format!(
                "the values of {key}: the parts do not add up to stats alone"
            ));
        }
    }
    None
}

/// Ask `case` with `search` of `asked` and compare with `rows` and `stats`
/// of `oracle`, which answers under fixed budgets.
pub(crate) async fn check(
    asked: &LogsOpsHandler,
    oracle: &LogsOpsHandler,
    case: &Case,
) -> anyhow::Result<Outcome> {
    let body = &case.request;
    let answers = series(asked, body).await?;
    let mut difference = None;

    let mut empty_parts = 0;
    for (i, v) in answers.iter().enumerate() {
        let covered = &v["status"]["covered"];
        let found = if covered["after"] == covered["before"] {
            empty_parts += 1;
            let mut matches = 0;
            for key in v["values"].as_array().into_iter().flatten() {
                matches += key["matches"].as_u64().unwrap_or(1);
            }
            let buckets = v["timeline"]["buckets"].as_array().map_or(0, Vec::len);
            (buckets + matches as usize > 0)
                .then(|| format!("{buckets} buckets and {matches} matches of values"))
        } else {
            let mut ask = as_op(body, "stats");
            ask["query"]["after"] = covered["after"].clone();
            ask["query"]["before"] = covered["before"].clone();
            let stats = answer_op(oracle, ask).await?;
            anyhow::ensure!(
                stats["status"]["complete"] == true,
                "stats over {covered} was not one call"
            );
            let same = (v.get("timeline"), v.get("values"), uncounted(v))
                == (
                    stats.get("timeline"),
                    stats.get("values"),
                    uncounted(&stats),
                );
            (!same).then(|| "counts that differ from stats over it".to_string())
        };
        if let Some(found) = found {
            difference.get_or_insert(format!("call {} covers {covered} with {found}", i + 1));
        }
    }

    let then = answers.last().and_then(|v| v.get("then"));
    let mut lines = Vec::new();
    for v in &answers {
        ids(v, &mut lines);
    }
    let search_lines = lines.len();
    let mut listed = then.is_none();
    let mut rows_calls = 0;
    if let Some(then) = then
        && lines.len() < case.max_rows
    {
        let left = case.max_rows - lines.len();
        let (rest, complete) = to_the_end(
            asked,
            &as_op(body, "rows"),
            Some(then["rows"].clone()),
            Some(left),
        )
        .await?;
        rows_calls = rest.len();
        listed = complete;
        for v in &rest {
            ids(v, &mut lines);
        }
    }
    let (alone, alone_complete) =
        to_the_end(oracle, &as_op(body, "rows"), None, Some(case.max_rows)).await?;
    let mut alone_lines = Vec::new();
    for v in &alone {
        ids(v, &mut alone_lines);
    }
    // A list that ended is compared whole; one cut at `max_rows` as far as
    // both sides reach.
    let compared = match (listed, alone_complete) {
        (true, true) => lines.len().max(alone_lines.len()),
        (true, false) => lines.len() + 1,
        (false, true) => alone_lines.len() + 1,
        (false, false) => lines.len().min(alone_lines.len()),
    };
    let (a, b) = (
        &lines[..compared.min(lines.len())],
        &alone_lines[..compared.min(alone_lines.len())],
    );
    if a != b {
        let at = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        difference.get_or_insert(format!(
            "line {at}: {:?} from search and then.rows ({} lines), {:?} from rows alone ({} lines)",
            a.get(at),
            a.len(),
            b.get(at),
            b.len()
        ));
    }

    let mut parts = answers.clone();
    let mut stats_calls = 0;
    if let Some(then) = then {
        let (rest, _) = to_the_end(
            asked,
            &as_op(body, "stats"),
            Some(then["stats"].clone()),
            None,
        )
        .await?;
        stats_calls = rest.len();
        parts.extend(rest);
    }
    let whole = answer_op(oracle, as_op(body, "stats")).await?;
    anyhow::ensure!(
        whole["status"]["complete"] == true,
        "stats over the range was not one call"
    );
    if let Some(found) = added_difference(&parts, &whole) {
        difference.get_or_insert(found);
    }
    let mut total = 0;
    for bucket in whole["timeline"]["buckets"]
        .as_array()
        .into_iter()
        .flatten()
    {
        total += bucket["count"].as_u64().unwrap_or_default();
    }

    Ok(Outcome {
        calls: answers.len(),
        empty_parts,
        hands_over: then.is_some(),
        lines: a.len(),
        search_lines,
        rows_calls,
        stats_calls,
        total,
        difference,
    })
}
