// SPDX-License-Identifier: GPL-3.0-or-later
//! What a call asks that the function cannot do, told so that a model can correct itself.

use std::fmt::Write;

use serde_json::{Map, Value};

use super::Call;
use super::filter::Operator;
use super::info::{Info, Required};

fn given(param: &Required, selections: Option<&Map<String, Value>>) -> bool {
    match selections.and_then(|s| s.get(&param.id)) {
        Some(Value::String(text)) => !param.many && !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

/// How to give the parameters that are missing.
fn how_to_give(out: &mut String, info: &Info, missing_time: bool, missing: &[&Required]) {
    out.push_str(
        "This function has some required parameters.\nPlease repeat the request adding the following:\n\n",
    );
    let time = missing_time && info.timeframe;
    if time {
        out.push_str(
            "TIMEFRAME PARAMETERS (Required):\n\
             - 'after': Start time (timestamp in seconds or RFC3339 datetime string)\n\
             - 'before': End time (timestamp in seconds or RFC3339 datetime string)\n",
        );
        if info.direction {
            out.push_str("- 'direction': Query direction ('forward' or 'backward')\n");
        }
        if info.last {
            out.push_str("- 'limit': Maximum number of entries to return\n");
        }
        out.push('\n');
    }
    for (i, param) in missing.iter().enumerate() {
        let _ = write!(
            out,
            "SELECTION {}:\nDescription: {}\nkey: '{}'\n{}",
            i + 1,
            param.help,
            param.id,
            if param.many {
                "With one or more of the following values:\n"
            } else {
                "With one of the following values:\n"
            }
        );
        for choice in &param.choices {
            let _ = write!(out, "   - '{}'", choice.id);
            if !choice.name.is_empty() && choice.name != choice.id {
                let _ = write!(out, ": {}", choice.name);
            }
            if !choice.info.is_empty() {
                let _ = write!(out, " ({})", choice.info);
            }
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str("\nExample:\n\n```json\n{\n");
    if time {
        out.push_str("  \"after\": 1648627200,\n  \"before\": 1648630800,\n");
        if info.direction {
            out.push_str("  \"direction\": \"backward\",\n");
        }
        if info.last {
            out.push_str("  \"limit\": 100,\n");
        }
    }
    let examples: Vec<String> = missing
        .iter()
        .map(|param| {
            let ids = param.choices.iter().map(|c| Value::from(c.id.as_str()));
            let example = if param.many {
                let mut two: Vec<String> = ids.take(2).map(|id| id.to_string()).collect();
                if two.is_empty() {
                    two = vec!["\"value1\"".into(), "\"value2\"".into()];
                }
                format!("[{}]", two.join(", "))
            } else {
                ids.map(|id| id.to_string())
                    .next()
                    .unwrap_or_else(|| "\"value\"".into())
            };
            format!("    {}: {example}", Value::from(param.id.as_str()))
        })
        .collect();
    let _ = write!(
        out,
        "  \"selections\": {{\n{}\n  }}\n}}\n```",
        examples.join(",\n")
    );
}

/// `None` when the function can take the call.
pub(super) fn violations(
    call: &Call,
    info: &Info,
    selections: Option<&Map<String, Value>>,
) -> Option<String> {
    let mut summary = Vec::new();
    let mut details = String::new();

    if !info.history
        && (call.after > 0 || call.before > 0 || call.anchor > 0 || call.direction.is_some())
    {
        summary.push("Invalid timeframe parameters for non-history function");
        details.push_str(
            "❌ TIMEFRAME PARAMETERS NOT SUPPORTED\n\
             \x20  Problem: This function does not support time-based parameters\n\
             \x20  Invalid parameters: after, before, cursor, direction\n\
             \x20  Solution: Remove all timeframe parameters from your request\n\n",
        );
    }

    let missing_time = info.history && call.after == 0;
    let (mut operators, mut wildcards, mut invalid) = (false, false, Vec::new());
    if info.history {
        for condition in &call.conditions {
            if !matches!(condition.operator, Operator::Equal | Operator::Match) {
                operators = true;
                invalid.push(format!(
                    "'{}' (uses {} operator)",
                    condition.column,
                    condition.operator.name()
                ));
            } else if let Some(pattern) = condition.wildcards()
                && condition.column != "*"
            {
                wildcards = true;
                invalid.push(format!(
                    "'{}' (uses wildcards in pattern '{pattern}')",
                    condition.column
                ));
            }
        }
    }
    let invalid = invalid.join(", ");
    let sorting = info.history && call.sort_column.is_some();
    let missing: Vec<&Required> = info
        .required
        .iter()
        .filter(|param| !given(param, selections))
        .collect();
    let unwanted = info.required.is_empty() && selections.is_some_and(|s| !s.is_empty());

    if missing_time {
        summary.push("Missing required timeframe parameters");
        details.push_str(
            "❌ MISSING TIMEFRAME PARAMETERS\n\
             \x20  Problem: History functions require the 'after' parameter\n\
             \x20  Required: 'after' parameter must be specified (cannot be 0)\n\
             \x20  Time relationship: 'before' is relative to now, 'after' is relative to 'before'\n\
             \x20  Solution: Add after parameter, e.g., \"after\": -3600 (1 hour before 'before')\n\n",
        );
    }
    if operators {
        summary.push("Invalid condition operators used");
        let _ = write!(
            details,
            "❌ INVALID CONDITION OPERATORS\n\
             \x20  Problem: Invalid operators used in conditions for: {invalid}\n\
             \x20  Allowed: Only '==' (equals) and 'match' (for value lists)\n\
             \x20  Solution: Change operators to '==' or use 'match' with pipe-separated values\n\n"
        );
    }
    if wildcards {
        summary.push("Invalid wildcard patterns in conditions");
        let _ = write!(
            details,
            "❌ INVALID WILDCARD PATTERNS\n\
             \x20  Problem: Wildcard patterns not supported in conditions for: {invalid}\n\
             \x20  Solution: Use exact values or pipe-separated lists (e.g., 'value1|value2|value3')\n\n"
        );
    }
    if sorting {
        summary.push("Invalid column sorting for history function");
        details.push_str(
            "❌ INVALID COLUMN SORTING\n\
             \x20  Problem: Column-based sorting not supported for history functions\n\
             \x20  Solution: Remove 'sort_column' parameter and use 'direction' for time-based sorting\n\n",
        );
    }
    if !missing.is_empty() {
        summary.push("Missing or invalid required parameters");
        let ids: Vec<&str> = missing.iter().map(|param| param.id.as_str()).collect();
        let _ = write!(
            details,
            "❌ MISSING OR INVALID REQUIRED PARAMETERS\n\
             \x20  Problem: Required parameters missing or invalid: {}\n\
             \x20  Solution: Provide all required parameters with valid values\n\n",
            ids.join(", ")
        );
        how_to_give(&mut details, info, missing_time, &missing);
    }
    if unwanted {
        summary.push("Invalid selections parameter for function without requirements");
        details.push_str(
            "❌ INVALID SELECTIONS PARAMETER\n\
             \x20  Problem: This function does not accept the 'selections' parameter\n\
             \x20  Solution: Remove the 'selections' parameter from your request\n\n",
        );
    }

    if summary.is_empty() {
        return None;
    }
    let summary: String = summary
        .iter()
        .enumerate()
        .map(|(i, issue)| format!("{}. {issue}\n", i + 1))
        .collect();
    Some(format!(
        "FUNCTION EXECUTION FAILED\n\nSummary of issues:\n{summary}\nDetailed explanations:\n\n{details}"
    ))
}
