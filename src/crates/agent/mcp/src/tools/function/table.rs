// SPDX-License-Identifier: GPL-3.0-or-later
//! The answer of a function: a table is filtered, sorted, cut and made readable; anything else is passed on with a
//! word about it.

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

use super::Call;
use super::filter::{Condition, text_of};
use super::info::Pagination;

/// An answer larger than this is cut to one row unless the call narrows it.
const TOO_BIG: usize = 20 * 1024;
const MAX_COLUMNS: usize = 300;
/// What of a column is of no use to a model.
const DISPLAY_ONLY: &[&str] = &[
    "visible",
    "visualization",
    "value_options",
    "sort",
    "sortable",
    "sticky",
    "summary",
    "filter",
    "full_width",
    "wrap",
    "default_expanded_filter",
    "unique_key",
];

const HISTORY_INSTRUCTIONS: &str = include_str!("history.txt");
const TABLE_INSTRUCTIONS: &str = include_str!("table.txt");

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Answer {
    /// The pieces of the content.
    pub(crate) texts: Vec<String>,
    pub(crate) next_cursor: Option<String>,
}

impl Answer {
    fn told(texts: impl IntoIterator<Item = String>) -> Self {
        Self {
            texts: texts.into_iter().collect(),
            next_cursor: None,
        }
    }
}

fn raw(message: &str, body: &str) -> Answer {
    let body = (!body.is_empty()).then(|| body.to_string());
    Answer::told([Some(message.to_string()), body].into_iter().flatten())
}

fn not_a_table(body: &str) -> Answer {
    raw(
        "The function returned JSON but it's not a table format we can filter. Showing raw output.",
        body,
    )
}

/// The type of the values, for a model.
fn scalar(kind: &str) -> &'static str {
    match kind {
        "integer" | "float" | "bar-with-integer" | "duration" | "timestamp" => "number",
        "boolean" => "boolean",
        "string" | "detail-string" => "string",
        "array" => "array",
        _ => "unknown",
    }
}

/// How the integers of a column are written out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Readable {
    /// A time in this many microseconds.
    Time(u64),
    Duration,
}

fn readable(column: &Value) -> Option<Readable> {
    let kind = column.get("type").and_then(Value::as_str);
    let transform = column
        .get("value_options")
        .and_then(|o| o.get("transform"))
        .and_then(Value::as_str);
    match (transform, kind) {
        (Some("datetime"), _) => Some(Readable::Time(1_000)),
        (Some("datetime_usec"), _) => Some(Readable::Time(1)),
        (_, Some("timestamp")) => Some(Readable::Time(1_000_000)),
        (_, Some("duration")) => Some(Readable::Duration),
        _ => None,
    }
}

impl Readable {
    fn write(self, value: &Value) -> Option<String> {
        let number = value.as_i64()?;
        match self {
            Self::Time(unit) => {
                let usec = u64::try_from(number).ok()?.checked_mul(unit)?;
                Some(nd_text::datetime::rfc3339(usec, 0, true))
            }
            Self::Duration => nd_text::duration::format(number, "s", false),
        }
    }
}

fn column_for_model(name: &str, column: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(kind) = column.get("type").and_then(Value::as_str) {
        out.insert("type".into(), scalar(kind).into());
    }
    for (member, value) in column.as_object().into_iter().flatten() {
        let same_name = member == "name" && value.as_str() == Some(name);
        if member != "type" && !DISPLAY_ONLY.contains(&member.as_str()) && !same_name {
            out.insert(member.clone(), value.clone());
        }
    }
    out
}

fn available_columns(columns: &Map<String, Value>) -> String {
    let all: Map<String, Value> = columns
        .iter()
        .map(|(name, column)| (name.clone(), column_for_model(name, column).into()))
        .collect();
    json!({"available_columns": all}).to_string()
}

fn position(column: &Value) -> Option<usize> {
    column
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|i| usize::try_from(i).ok())
}

fn instructions(history: bool) -> String {
    let text = if history {
        HISTORY_INSTRUCTIONS
    } else {
        TABLE_INSTRUCTIONS
    };
    text.to_string()
}

/// A condition with the column it looks at, `None` for any of them.
struct Placed<'a> {
    condition: &'a Condition,
    at: Option<usize>,
}

fn row_matches(row: &[Value], conditions: &[Placed<'_>]) -> bool {
    conditions.iter().all(|placed| match placed.at {
        Some(at) => row
            .get(at)
            .is_some_and(|value| placed.condition.matches(value)),
        None => row
            .iter()
            .any(|value| !value.is_null() && placed.condition.matches(value)),
    })
}

/// How the values of one column are ordered: one way for all of them, `null` above the rest.
fn sort(rows: &mut [&Vec<Value>], at: usize, descending: bool) {
    let any = |test: fn(&Value) -> bool| rows.iter().any(|row| row.get(at).is_some_and(test));
    let (numbers, booleans) = (any(Value::is_number), any(Value::is_boolean));
    let number = |value: &Value| match value {
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::String(text) => text.trim().parse().unwrap_or(0.0),
        other => other.as_f64().unwrap_or(0.0),
    };
    let truth = |value: &Value| match value {
        Value::Bool(b) => *b,
        Value::String(text) => !text.is_empty(),
        _ => false,
    };
    rows.sort_by(|a, b| {
        let a = a.get(at).filter(|v| !v.is_null());
        let b = b.get(at).filter(|v| !v.is_null());
        let order = match (a, b) {
            (Some(a), Some(b)) if numbers => number(a).total_cmp(&number(b)),
            (Some(a), Some(b)) if booleans => truth(a).cmp(&truth(b)),
            (Some(a), Some(b)) => text_of(a).cmp(&text_of(b)),
            (a, b) => match (a.is_none(), b.is_none()) {
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                _ => Ordering::Equal,
            },
        };
        if descending { order.reverse() } else { order }
    });
}

/// The timestamp after the newest row, or before the oldest one.
fn next_cursor(
    pagination: &Pagination,
    columns: &Map<String, Value>,
    rows: &[Value],
    backward: bool,
) -> Option<String> {
    if !pagination.enabled || !pagination.usec {
        return None;
    }
    let at = columns.keys().position(|name| *name == pagination.column)?;
    let times = rows.iter().filter_map(|row| match row.get(at)? {
        Value::String(text) => text.parse().ok(),
        other => other.as_u64(),
    });
    let cursor = if backward {
        times.min()?.checked_sub(1)?
    } else {
        times.max()?.checked_add(1)?
    };
    (cursor > 0).then(|| cursor.to_string())
}

fn no_rows(history: bool, call: &Call) -> String {
    let mut message = String::from("The function returned an empty result (no rows).");
    let asked = call.query.is_some();
    let conditions = call.conditions.len() > usize::from(asked);
    if history || asked || conditions {
        message.push_str("\n\nTips:");
    }
    if history {
        message.push_str(
            "\n• Expand the search time window by adjusting 'after' and 'before' parameters",
        );
    }
    if asked {
        message.push_str(
            "\n• Review the search query terms in 'q' parameter\
             \n  - Use wildcards: '*error*', '*warning*', '*fail*'\
             \n  - Combine terms: '*systemd*|*kernel*', '*eth0*|*eth1*'",
        );
    }
    if conditions {
        message.push_str("\n• Review the conditions - ensure column names and values match");
    }
    message
}

const NO_MATCHES_MISSING: &str = "No rows matched the specified conditions.\n\n\
Note: Some columns were not found, so a full-text search was performed across all columns, but no matches were found.";

const NO_MATCHES: &str = "No results match the specified conditions.\n\n\
Tips:\n\
• Verify the column names in your conditions\n\
• Check the values and operators used\n\
• For 'match' operators, ensure your pattern format is correct\n\
• To match multiple values, use 'match' with patterns separated by the pipe (|) character: '*value1*|*value2*'\n\
• Try broadening your filter criteria";

const MATCHED_ANYWHERE: &str = "Note: Not all columns in the conditions were found, so a full-text search was \
performed across all columns, and matching results were found.";

/// What the client of MCP gets of the answer of a function.
pub(super) fn process(body: &str, call: &Call, pagination: &Pagination) -> Answer {
    let Some(answer) = serde_json::from_str::<Value>(body)
        .ok()
        .filter(|v| !v.is_null())
    else {
        return raw("This response is not valid JSON. Showing raw output.", body);
    };
    let history = answer
        .get("has_history")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if answer.get("type").and_then(Value::as_str) != Some("table") {
        return not_a_table(body);
    }
    let (Some(Value::Array(data)), Some(Value::Object(columns))) =
        (answer.get("data"), answer.get("columns"))
    else {
        return not_a_table(body);
    };
    // what is told when nothing of the table is shown
    let refused = |message: String, with_instructions: bool| {
        let mut texts = vec![message, available_columns(columns)];
        if with_instructions {
            texts.push(instructions(history));
        }
        Answer::told(texts)
    };
    if data.is_empty() {
        return refused(no_rows(history, call), false);
    }

    // a `q` adds one condition, which does not narrow the answer enough
    let narrowed = !call.columns.is_empty()
        || !(call.conditions.is_empty() || call.conditions.len() == 1 && call.query.is_some());
    let too_big = body.len() > TOO_BIG && !narrowed;

    if columns.len() > MAX_COLUMNS {
        return Answer::told([format!(
            "Error: Table has {} columns, which exceeds the maximum supported ({MAX_COLUMNS}). Showing raw output.",
            columns.len()
        )]);
    }
    let mut selected: Vec<Option<(&String, &Value)>> = vec![None; MAX_COLUMNS];
    let mut place = |name, column| {
        if let Some(slot) = position(column).and_then(|at| selected.get_mut(at)) {
            *slot = Some((name, column));
        }
    };
    if call.columns.is_empty() {
        columns
            .iter()
            .for_each(|(name, column)| place(name, column));
    } else {
        let mut unknown = Vec::new();
        for asked in &call.columns {
            match columns.get_key_value(asked) {
                Some((name, column)) => place(name, column),
                None => unknown.push(asked.as_str()),
            }
        }
        if !unknown.is_empty() {
            return Answer::told([
                format!("Column(s) not found: {}", unknown.join(", ")),
                available_columns(columns),
            ]);
        }
    }
    let selected: Vec<(usize, &String, &Value)> = selected
        .into_iter()
        .enumerate()
        .filter_map(|(at, slot)| slot.map(|(name, column)| (at, name, column)))
        .collect();

    let sort_at = match &call.sort_column {
        None => None,
        Some(name) => match columns.get(name) {
            Some(column) => position(column),
            None => {
                return Answer::told([
                    format!("Sort column '{name}' not found."),
                    available_columns(columns),
                ]);
            }
        },
    };

    let mut missing = false;
    let conditions: Vec<Placed<'_>> = call
        .conditions
        .iter()
        .map(|condition| {
            let at = (!condition.every_column())
                .then(|| columns.get(&condition.column).and_then(position))
                .flatten();
            missing |= at.is_none() && !condition.every_column();
            Placed { condition, at }
        })
        .collect();

    let mut rows = Vec::new();
    for row in data {
        let Some(row) = row.as_array() else {
            return not_a_table(body);
        };
        if row_matches(row, &conditions) {
            rows.push(row);
        }
    }
    if missing && rows.is_empty() {
        return refused(NO_MATCHES_MISSING.into(), true);
    }
    if let Some(at) = sort_at {
        sort(&mut rows, at, call.descending);
    }

    // the rows of a log are cut by the function, else the cursor would skip some
    if too_big {
        rows.truncate(1);
    } else if call.limit > 0 && !history {
        rows.truncate(call.limit);
    }
    if rows.is_empty() && !conditions.is_empty() {
        return refused(NO_MATCHES.into(), true);
    }

    let transforms: Vec<Option<Readable>> = selected.iter().map(|&(_, _, c)| readable(c)).collect();
    let shown: Vec<Value> = rows
        .iter()
        .map(|row| {
            selected
                .iter()
                .zip(&transforms)
                .map(|(&(at, _, _), transform)| {
                    let value = row.get(at).unwrap_or(&Value::Null);
                    transform
                        .and_then(|t| t.write(value))
                        .map_or_else(|| value.clone(), Value::String)
                })
                .collect::<Vec<_>>()
                .into()
        })
        .collect();
    let shown_columns: Map<String, Value> = selected
        .iter()
        .zip(&transforms)
        .enumerate()
        .map(|(i, (&(_, name, column), transform))| {
            let mut out = column_for_model(name, column);
            out.insert("index".into(), i.into());
            if transform.is_some() {
                for member in ["type", "max", "min", "units"] {
                    out.shift_remove(member);
                }
                out.insert("type".into(), "string".into());
            }
            (name.clone(), out.into())
        })
        .collect();

    let mut table = Map::new();
    for member in ["status", "type", "update_every", "has_history"] {
        if let Some(value) = answer.get(member) {
            table.insert(member.into(), value.clone());
        }
    }
    table.insert("data".into(), shown.into());
    table.insert("columns".into(), shown_columns.into());
    let cursor = next_cursor(
        pagination,
        columns,
        data,
        call.direction == Some("backward"),
    );
    if let Some(cursor) = &cursor {
        table.insert("nextCursor".into(), cursor.as_str().into());
    }

    // a word found in another column is more telling than the size
    let matched_anywhere = missing && !rows.is_empty();
    let mut texts = Vec::new();
    if matched_anywhere {
        texts.push(MATCHED_ANYWHERE.to_string());
    } else if too_big {
        texts.push(format!(
            "The response is too big, having {} rows and {} columns. Limiting to 1 row for readability.",
            data.len(),
            columns.len()
        ));
        texts.push(instructions(history));
    }
    texts.push(Value::Object(table).to_string());
    Answer {
        texts,
        next_cursor: cursor.filter(|_| matched_anywhere || !too_big),
    }
}
