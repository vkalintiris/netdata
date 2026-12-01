//! The `record` operation against `rows`: the rows of a question walked
//! page by page, and every `every`-th of them read again by its id with
//! `record`, which must give the same row with every value whole.

use serde_json::{Value, json};

use super::rows_check::answer_op;
use crate::ledger::rpc::LogsOpsHandler;

/// A walk longer than this is a bug of the walk.
const MAX_PAGES: usize = 1_000_000;

/// One question: its rows, and which of them are read again.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub after: u32,
    pub before: u32,
    #[serde(default)]
    pub forward: bool,
    /// The rows of a `rows` page, at most 500.
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// The pages walked; the question's window need not be walked whole.
    #[serde(default = "default_pages")]
    pub pages: usize,
    /// Every this-many-th row is read again, the first included.
    #[serde(default = "default_every")]
    pub every: usize,
}

fn default_limit() -> usize {
    500
}

fn default_pages() -> usize {
    4
}

fn default_every() -> usize {
    1
}

/// What the walk and the reads gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub rows: usize,
    pub records: usize,
    /// Values `rows` cut and `record` gave whole.
    pub long_values: usize,
    pub difference: Option<String>,
}

/// What `record` must answer for `row` of a `rows` page, which references
/// `resource` and `scope`: the same row, every value whole, with its
/// resource and scope beside it. A value the page cut (listed in its `cut`
/// with its full length) must come back at that length, starting with what
/// the page gave, and is then taken from `record`'s answer. With the number
/// of such values.
pub(crate) fn expected_record(
    row: &Value,
    resource: &Value,
    scope: &Value,
    record: &Value,
) -> Result<(Value, usize), String> {
    let mut row = row.clone();
    let mut resource = resource.clone();
    let mut scope = scope.clone();
    let object = row.as_object_mut().ok_or("a row is not an object")?;
    let cuts = object.remove("cut").unwrap_or(json!([]));
    object.insert("resource".to_string(), json!(0));
    object.insert("scope".to_string(), json!(0));

    let mut long = 0;
    for cut in cuts.as_array().ok_or("`cut` is not a list")? {
        let key = cut[0].as_str().ok_or("a cut has no key")?;
        let len = cut[1].as_u64().ok_or("a cut has no length")? as usize;
        let whole = |given: &mut Value, full: &Value| -> Result<(), String> {
            let full = full
                .as_str()
                .ok_or_else(|| format!("{key}: no whole value"))?;
            let shown = given.as_str().ok_or_else(|| format!("{key}: no value"))?;
            if full.len() != len || !full.starts_with(shown) {
                return Err(format!(
                    "{key}: the whole value ({} bytes) is not the cut one ({len} bytes)",
                    full.len()
                ));
            }
            *given = json!(full);
            Ok(())
        };
        // Where the cut value is: a member of the row, its resource or scope
        // (keys without their prefix there), or its fields.
        let (pairs, whole_pairs, name) =
            if let Some(rest) = key.strip_prefix("resource.attributes.") {
                (&mut resource, &record["resource"], rest)
            } else if let Some(rest) = key.strip_prefix("scope.attributes.") {
                (
                    &mut scope["attributes"],
                    &record["scope"]["attributes"],
                    rest,
                )
            } else if let Some(rest) = key.strip_prefix("scope.") {
                whole(&mut scope[rest], &record["scope"][rest])?;
                long += 1;
                continue;
            } else if let Some(given) = row.get_mut(key) {
                whole(given, &record["record"][key])?;
                long += 1;
                continue;
            } else {
                (&mut row["fields"], &record["record"]["fields"], key)
            };
        let pairs = pairs.as_array_mut().ok_or("no pairs to hold a cut value")?;
        for (i, pair) in pairs.iter_mut().enumerate() {
            if pair[0] == name {
                whole(&mut pair[1], &whole_pairs[i][1])?;
                long += 1;
            }
        }
    }
    let expected = json!({"record": row, "resource": resource, "scope": scope});
    Ok((expected, long))
}

/// Walk `case` with `rows` and read the chosen rows again with `record`.
pub(crate) async fn check(ops: &LogsOpsHandler, case: &Case) -> anyhow::Result<Outcome> {
    let mut outcome = Outcome {
        rows: 0,
        records: 0,
        long_values: 0,
        difference: None,
    };
    let body = json!({
        "op": "rows",
        "query": {"after": case.after, "before": case.before},
        "limit": case.limit,
        "direction": if case.forward { "forward" } else { "backward" },
    });
    let mut next: Option<Value> = None;
    for page in 0..case.pages.min(MAX_PAGES) {
        let mut call = body.clone();
        if let Some(n) = &next {
            call["next"] = n.clone();
        }
        let v = answer_op(ops, call).await?;
        for row in v["rows"].as_array().into_iter().flatten() {
            outcome.rows += 1;
            if !(outcome.rows - 1).is_multiple_of(case.every.max(1)) {
                continue;
            }
            let resource = &v["resources"][row["resource"].as_u64().unwrap_or(0) as usize];
            let scope = &v["scopes"][row["scope"].as_u64().unwrap_or(0) as usize];
            let record = answer_op(ops, json!({"op": "record", "id": row["id"]})).await?;
            outcome.records += 1;
            match expected_record(row, resource, scope, &record) {
                Ok((expected, long)) if expected == record => outcome.long_values += long,
                Ok(_) => {
                    outcome.difference = Some(format!(
                        "page {page}: the record of {} differs from its row",
                        row["id"]
                    ));
                    return Ok(outcome);
                }
                Err(e) => {
                    outcome.difference = Some(format!("page {page}: {}: {e}", row["id"]));
                    return Ok(outcome);
                }
            }
        }
        if v["status"]["complete"] == true {
            break;
        }
        let n = v["status"]["next"].clone();
        if next.as_ref() == Some(&n) {
            anyhow::bail!("the walk did not move: {n}");
        }
        next = Some(n);
    }
    Ok(outcome)
}
