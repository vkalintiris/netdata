// SPDX-License-Identifier: GPL-3.0-or-later
//! The arguments of the tools, read as C reads them. A `null` is an argument that was not given. C: `mcp-params.c`.

use serde_json::{Map, Value};

use crate::error::McpError;

pub(crate) type Params = Map<String, Value>;

/// A time within this distance of zero is relative.
const RELATIVE_MAX: i64 = 3 * 365 * 86_400;
/// What separates the words of a pattern.
const SEPARATORS: &[char] = &[',', '|', '\t', '\r', '\n', '\x0c', '\x0b'];

pub(crate) fn given<'a>(params: &'a Params, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
}

/// A text that is not empty.
pub(crate) fn string<'a>(params: &'a Params, name: &str) -> Option<&'a str> {
    given(params, name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "double",
        Value::Number(_) => "int",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Whether a text would be read as a pattern and not as a name.
pub(crate) fn is_pattern(text: &str) -> bool {
    text.starts_with('!') || text.contains('*') || text.contains(SEPARATORS)
}

/// How a list of exact names is asked for.
pub(crate) struct List<'a> {
    pub(crate) name: &'a str,
    pub(crate) required: bool,
    /// The tool that tells what the names are.
    pub(crate) tool: Option<&'a str>,
}

impl List<'_> {
    fn hint(&self, what: &str) -> String {
        self.tool
            .map(|tool| format!(" Use the '{tool}' tool to discover {what}."))
            .unwrap_or_default()
    }

    /// The names; empty when none were given.
    pub fn names(&self, params: &Params) -> Result<Vec<String>, McpError> {
        let name = self.name;
        let Some(value) = given(params, name) else {
            if self.required {
                return Err(McpError::bad_request(format!(
                    "Missing required parameter '{name}'.{}",
                    self.hint("available values")
                )));
            }
            return Ok(Vec::new());
        };
        let Value::Array(items) = value else {
            return Err(McpError::bad_request(format!(
                "The '{name}' parameter must be an array of strings, not {}.",
                type_name(value)
            )));
        };
        if items.is_empty() && self.required {
            return Err(McpError::bad_request(format!(
                "The '{name}' parameter cannot be an empty array.{}",
                self.hint("available values")
            )));
        }
        items
            .iter()
            .map(|item| match item.as_str() {
                None => Err(McpError::bad_request(format!(
                    "The '{name}' parameter must be an array of strings."
                ))),
                Some(text) if is_pattern(text) => Err(McpError::bad_request(format!(
                    "The '{name}' parameter must contain exact values, not patterns. Wildcards are not supported.{}",
                    self.hint("exact values")
                ))),
                Some(text) => Ok(text.to_string()),
            })
            .collect()
    }

    /// The names as one pattern.
    pub fn pattern(&self, params: &Params) -> Result<Option<String>, McpError> {
        let names = self.names(params)?;
        Ok((!names.is_empty()).then(|| names.join("|")))
    }
}

/// `{"key": ["value", ...]}` as the label patterns of the daemon.
pub(crate) fn labels(params: &Params, tool: &str) -> Result<Option<String>, McpError> {
    let Some(value) = given(params, "labels") else {
        return Ok(None);
    };
    let refuse = |message: &str| Err(McpError::bad_request(message));
    let Value::Object(labels) = value else {
        return refuse("must be an object where each key maps to an array of string values");
    };
    let mut pairs = Vec::new();
    for (key, values) in labels {
        let Value::Array(values) = values else {
            return refuse("each label key must map to an array of string values");
        };
        for value in values {
            match value.as_str() {
                None => return refuse("label values must be strings"),
                Some("") => return refuse("label values cannot be empty"),
                Some(value) if is_pattern(value) => {
                    return Err(McpError::bad_request(format!(
                        "label values must be exact values, not patterns. Wildcards are not supported. Use the {tool} \
                         tool to discover available label values."
                    )));
                }
                Some(value) => pairs.push(format!("{key}:{value}")),
            }
        }
    }
    Ok((!pairs.is_empty()).then(|| pairs.join("|")))
}

/// A count. Only an integer counts; anything else is `default`.
pub(crate) fn size(
    params: &Params,
    name: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, McpError> {
    let value = match given(params, name) {
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => match n.as_u64() {
            Some(value) => value,
            None => {
                return Err(McpError::bad_request(format!(
                    "{name} must be a positive number"
                )));
            }
        },
        _ => default,
    };
    if value < min || value > max {
        let message = if max == u64::MAX {
            format!("{name} must be at least {min}")
        } else {
            format!("{name} must be between {min} and {max}")
        };
        return Err(McpError::bad_request(message));
    }
    Ok(value)
}

/// Seconds to wait; read as [`size`].
pub(crate) fn timeout(params: &Params, default: u64, min: u64, max: u64) -> Result<u64, McpError> {
    let value = match given(params, "timeout").and_then(Value::as_i64) {
        Some(value) => u64::try_from(value).ok(),
        None => Some(default),
    };
    value.filter(|v| (min..=max).contains(v)).ok_or_else(|| {
        McpError::bad_request(format!("timeout must be between {min} and {max} seconds"))
    })
}

/// A time: a number, RFC3339, `now`, or a duration like `-1h`.
fn time(params: &Params, name: &str, default: i64) -> Result<i64, McpError> {
    let read = match given(params, name) {
        None => return Ok(default),
        Some(Value::Number(n)) => n.as_i64().or_else(|| whole(n.as_f64()?)),
        Some(Value::String(text)) => time_of(text),
        Some(_) => None,
    };
    read.ok_or_else(|| {
        McpError::invalid_params(format!(
            "The '{name}' parameter must be a timestamp in seconds, a number of seconds relative to now, an RFC3339 \
             datetime, 'now', or a duration like '-1h'."
        ))
    })
}

/// A number without a fraction.
pub(crate) fn whole(number: f64) -> Option<i64> {
    (number.fract() == 0.0 && number.abs() < 9.2e18).then_some(number as i64)
}

fn time_of(text: &str) -> Option<i64> {
    if let Some((usec, used)) = nd_text::datetime::parse_rfc3339(text.as_bytes())
        && matches!(text.as_bytes().get(used), None | Some(b' '))
    {
        return Some((usec / 1_000_000) as i64);
    }
    if text == "now" || text.is_empty() {
        return Some(0);
    }
    let number = || text.trim().parse::<f64>().ok().and_then(whole);
    number().or_else(|| nd_text::duration::parse(text, "s", "s"))
}

/// `after` and `before`. Both relative ones are put the way round that the queries want.
pub(crate) fn window(
    params: &Params,
    default: (i64, i64),
    allow_both_zero: bool,
) -> Result<(i64, i64), McpError> {
    let mut after = time(params, "after", default.0)?;
    let mut before = time(params, "before", default.1)?;
    let relative = |t: i64| t.unsigned_abs() <= RELATIVE_MAX.unsigned_abs();
    if after == 0 && before == 0 && !allow_both_zero {
        return Err(McpError::bad_request(
            "Invalid time range: both 'after' and 'before' cannot be zero. Use negative values for relative times \
             (e.g., after=-3600, before=0 for the last hour) or specific timestamps for absolute times.",
        ));
    }
    if relative(after) && relative(before) {
        if after > 0 && before > 0 {
            (after, before) = (-after, -before);
        } else if after > 0 && after + before > 0 {
            after = -after;
        }
    } else if !relative(after) && !relative(before) && after >= before {
        return Err(McpError::bad_request(format!(
            "Invalid time range: 'after' ({after}) must be earlier than 'before' ({before}) when both are absolute \
             timestamps."
        )));
    }
    Ok((after, before))
}

/// The window as absolute times: `before` is relative to `now`, `after` to `before`.
pub(crate) fn absolute(window: (i64, i64), now: i64) -> (i64, i64) {
    let relative = |t: i64| t.unsigned_abs() <= RELATIVE_MAX.unsigned_abs();
    let (after, before) = window;
    let before = if relative(before) {
        now.saturating_add(before)
    } else {
        before
    };
    let after = if relative(after) {
        before.saturating_add(after)
    } else {
        after
    };
    (after, before)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn params(value: Value) -> Params {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn times_are_read_in_every_form() {
        let read = |after: Value, before: Value| {
            window(
                &params(json!({"after": after, "before": before})),
                (-3600, 0),
                false,
            )
        };
        assert_eq!(read(json!("-1h"), json!("now")), Ok((-3600, 0)));
        assert_eq!(read(json!(600), json!(60)), Ok((-600, -60)));
        assert_eq!(read(json!(600), json!(0)), Ok((-600, 0)));
        assert_eq!(
            read(json!("2020-01-01T00:00:00Z"), json!(2_000_000_000)),
            Ok((1_577_836_800, 2_000_000_000))
        );
        assert!(read(json!(0), json!(0)).is_err());
        assert!(read(json!(1_800_000_000), json!(1_700_000_000)).is_err());
        assert_eq!(
            window(&params(json!({})), (-3600, 0), false),
            Ok((-3600, 0))
        );
    }

    #[test]
    fn huge_times_do_not_overflow() {
        let asked = params(json!({"after": i64::MIN, "before": i64::MAX}));
        assert!(window(&asked, (0, 0), false).is_ok());
    }
}
