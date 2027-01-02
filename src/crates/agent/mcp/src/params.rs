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

/// A time: a number, RFC3339, `now`, or a duration like `-1h`. An empty text asks for the default. `relative_to` is
/// what a relative time counts from, for the message.
pub(crate) fn time(
    params: &Params,
    name: &str,
    default: i64,
    relative_to: &str,
) -> Result<i64, McpError> {
    let read = match given(params, name) {
        None => return Ok(default),
        Some(Value::String(text)) if text.is_empty() => return Ok(default),
        Some(Value::Number(n)) => n.as_i64().or_else(|| whole(n.as_f64()?.round())),
        Some(Value::String(text)) => time_of(text),
        Some(_) => None,
    };
    read.ok_or_else(|| {
        // "now" is an offset of zero, which is no time when it counts from another one
        let now = if relative_to == "now" {
            "\"now\", "
        } else {
            ""
        };
        McpError::invalid_params(format!(
            "Invalid value for parameter '{name}'. Use an RFC3339 datetime with a time and a timezone (e.g. \
             \"2024-01-15T10:30:00Z\"), a Unix epoch timestamp in seconds, a number of seconds relative to \
             {relative_to} (e.g. -3600), a duration relative to {relative_to} (e.g. \"-7d\" or \"7 days ago\"), {now}or \
             an empty string for the default."
        ))
    })
}

/// A number without a fraction.
pub(crate) fn whole(number: f64) -> Option<i64> {
    (number.fract() == 0.0 && number.abs() < 9.2e18).then_some(number as i64)
}

fn time_of(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Some((usec, used)) = nd_text::datetime::parse_rfc3339(text)
        && used == text.len()
    {
        return Some((usec / 1_000_000) as i64);
    }
    if text.eq_ignore_ascii_case("now") {
        return Some(0);
    }
    if !is_duration_or_number(text) {
        return None;
    }
    let number = || text.parse::<f64>().ok().and_then(whole);
    number().or_else(|| nd_text::duration::parse(text, "s", "s"))
}

/// The reader of durations takes more than a time can be: it adds up the numbers of `2027-01-01`, a date without a time
/// and a zone, and reads `1h off` or a lone dot as zero. Here every number has digits, and only the last one may be
/// without a unit.
fn is_duration_or_number(text: &str) -> bool {
    if text.contains('\0') {
        return false;
    }
    let mut rest = text.strip_prefix('-').unwrap_or(text).as_bytes();
    let mut found = false;
    while let Some(&first) = rest.first() {
        if first.is_ascii_alphabetic() || first.is_ascii_whitespace() {
            if rest.eq_ignore_ascii_case(b"off") || rest.eq_ignore_ascii_case(b"never") {
                return false;
            }
            rest = rest.get(1..).unwrap_or_default();
            continue;
        }
        let digits = rest.strip_prefix(b"-").or(rest.strip_prefix(b"+"));
        let digits = digits.unwrap_or(rest);
        let digits = digits.strip_prefix(b".").unwrap_or(digits);
        if !digits.first().is_some_and(u8::is_ascii_digit) {
            return false;
        }
        let (_, used) = nd_text::number::str2ndd(rest);
        // a reader that takes nothing would keep us here
        rest = rest
            .get(used.max(1)..)
            .unwrap_or_default()
            .trim_ascii_start();
        found = true;
        if rest.first().is_some_and(|next| !next.is_ascii_alphabetic()) {
            return false;
        }
    }
    found
}

/// The baseline of a comparison as absolute times: `baseline_before` is relative to the start of `window`, which is
/// absolute, and `baseline_after` to `baseline_before`. One that is not given ends where the window begins, and is
/// `times` the window.
pub(crate) fn baseline(
    params: &Params,
    window: (i64, i64),
    times: i64,
) -> Result<(i64, i64), McpError> {
    let asked_after = time(params, "baseline_after", 0, "'baseline_before'")?;
    let asked_before = time(params, "baseline_before", 0, "'after'")?;
    let earlier = |from: i64, by: i64| from.saturating_sub(by.saturating_abs());
    let relative = |t: i64| t.unsigned_abs() <= RELATIVE_MAX.unsigned_abs();

    let (after, before) = window;
    let end = if relative(asked_before) {
        earlier(after, asked_before)
    } else {
        asked_before
    };
    let start = if asked_after == 0 {
        earlier(end, before.saturating_sub(after).saturating_mul(times))
    } else if relative(asked_after) {
        earlier(end, asked_after)
    } else {
        asked_after
    };
    if start >= end {
        return Err(McpError::invalid_params(format!(
            "Invalid baseline: 'baseline_after' ({start}) must be earlier than 'baseline_before' ({end})."
        )));
    }
    Ok((start, end))
}

/// `after` and `before`. Both relative ones are put the way round that the queries want.
pub(crate) fn window(
    params: &Params,
    default: (i64, i64),
    allow_both_zero: bool,
) -> Result<(i64, i64), McpError> {
    let mut after = time(params, "after", default.0, "'before'")?;
    let mut before = time(params, "before", default.1, "now")?;
    let relative = |t: i64| t.unsigned_abs() <= RELATIVE_MAX.unsigned_abs();
    if after == 0 && before == 0 && !allow_both_zero {
        return Err(McpError::invalid_params(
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
        return Err(McpError::invalid_params(format!(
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
    fn a_text_that_is_no_time_is_refused() {
        let read = |text: &str| time(&params(json!({"before": text})), "before", 77, "now");
        for text in [
            "2027-01-01",
            "01.01.2027",
            "yesterday",
            "off",
            "1h off",
            "never",
            ".",
            "-",
            "1h -",
            "tomorrow 1h",
            "2027-02-31T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "2027-01-01T00:00:00Z or so",
            "2027-01-01T00:00:00+24:00",
            "2027-01-01T00:00:00+01:60",
            "2027-01-01T00:00:00",
            "-1h\0",
            "ago",
            " ",
        ] {
            let error = read(text).expect_err(text);
            assert!(error.message.contains("'before'"), "{}", error.message);
        }
        for (text, time) in [
            ("", 77),
            ("NOW", 0),
            (" now ", 0),
            ("-3600", -3600),
            ("1705318200", 1_705_318_200),
            ("7d", 604_800),
            ("7 days ago", -604_800),
            ("2h30m ago", -9000),
            ("1d12h", 129_600),
            ("-1.5h", -5400),
            ("2024-02-29T00:00:00Z", 1_709_164_800),
            ("2024-01-15T10:30:00-05:30 ", 1_705_334_400),
        ] {
            assert_eq!(read(text), Ok(time), "{text:?}");
        }
        let number = params(json!({"before": -1.5}));
        assert_eq!(time(&number, "before", 0, "now"), Ok(-2));
    }

    #[test]
    fn a_baseline_counts_from_the_window_and_comes_before_it() {
        const NOW: i64 = 1_800_000_000;
        let read = |asked: Value| baseline(&params(asked), (NOW - 100, NOW), 4);
        assert_eq!(read(json!({})), Ok((NOW - 500, NOW - 100)));
        assert_eq!(
            read(json!({"baseline_before": "-1h"})),
            Ok((NOW - 4100, NOW - 3700))
        );
        assert_eq!(
            read(json!({"baseline_after": -50})),
            Ok((NOW - 150, NOW - 100))
        );
        assert_eq!(
            read(json!({"baseline_after": 50, "baseline_before": 10})),
            Ok((NOW - 160, NOW - 110))
        );
        let absolute = json!({"baseline_after": NOW - 1000, "baseline_before": NOW - 900});
        assert_eq!(read(absolute), Ok((NOW - 1000, NOW - 900)));
        assert!(read(json!({"baseline_after": NOW - 50})).is_err());
        assert!(read(json!({"baseline_after": "last week"})).is_err());
    }

    #[test]
    fn huge_times_do_not_overflow() {
        let asked = params(json!({"after": i64::MIN, "before": i64::MAX}));
        assert!(window(&asked, (0, 0), false).is_ok());
        let asked = params(json!({"baseline_after": i64::MIN, "baseline_before": i64::MAX}));
        assert!(baseline(&asked, (i64::MIN, i64::MAX), 4).is_ok());
    }
}
