// SPDX-License-Identifier: GPL-3.0-or-later
//! Durations such as `1d2h`, `-5 min` or `3 weeks ago`, in configuration files and API parameters.

use crate::cstr::{at, is_space, skip_spaces, until_nul};
use crate::number::str2ndd;

const USEC: u64 = 1_000;
const MSEC: u64 = 1_000 * USEC;
const SEC: u64 = 1_000 * MSEC;
const MIN: u64 = 60 * SEC;
const HOUR: u64 = 60 * MIN;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const MONTH: u64 = 30 * DAY;
const QUARTER: u64 = 3 * MONTH;
const YEAR: u64 = 365 * DAY;

/// Name, nanoseconds, and whether formatting uses it. The order matters: lookups ignore case and take the first
/// hit, so `M` reads as minutes, and formatting goes from the end.
const UNITS: [(&str, u64, bool); 43] = [
    ("ns", 1, true),
    ("nanosecond", 1, false),
    ("nanoseconds", 1, false),
    ("us", USEC, true),
    ("microsecond", USEC, false),
    ("microseconds", USEC, false),
    ("ms", MSEC, true),
    ("millisecond", MSEC, false),
    ("milliseconds", MSEC, false),
    ("s", SEC, true),
    ("sec", SEC, false),
    ("secs", SEC, false),
    ("second", SEC, false),
    ("seconds", SEC, false),
    ("m", MIN, true),
    ("min", MIN, false),
    ("minute", MIN, false),
    ("minutes", MIN, false),
    ("h", HOUR, true),
    ("hr", HOUR, false),
    ("hrs", HOUR, false),
    ("hour", HOUR, false),
    ("hours", HOUR, false),
    ("d", DAY, true),
    ("day", DAY, false),
    ("days", DAY, false),
    ("w", WEEK, false),
    ("wk", WEEK, false),
    ("week", WEEK, false),
    ("weeks", WEEK, false),
    ("mo", MONTH, true),
    ("M", MONTH, false),
    ("month", MONTH, false),
    ("months", MONTH, false),
    ("q", QUARTER, false),
    ("quarter", QUARTER, false),
    ("quarters", QUARTER, false),
    ("y", YEAR, true),
    ("Y", YEAR, false),
    ("a", YEAR, false),
    ("year", YEAR, false),
    ("years", YEAR, false),
    ("", 0, false),
];

fn find_unit(unit: &[u8]) -> Option<usize> {
    let unit: &[u8] = if unit.is_empty() { b"ns" } else { unit };
    UNITS
        .iter()
        .position(|(name, mult, _)| *mult != 0 && name.as_bytes().eq_ignore_ascii_case(unit))
}

/// Rounds to the nearest multiple count, ties toward zero for even resolutions (`duration_round_to_resolution()`).
pub fn round_to_resolution(value: i64, resolution: i64) -> i64 {
    let half = (resolution - 1) / 2;
    match value.signum() {
        1 => value.wrapping_add(half) / resolution,
        -1 => value.wrapping_sub(half) / resolution,
        _ => 0,
    }
}

/// `duration_parse()`. Numbers without a unit are in `default_unit`; the result is in `output_unit`, rounded.
/// `never` and `off` are zero. `None` for text that is not a duration or does not fit.
pub fn parse(duration: impl AsRef<[u8]>, default_unit: &str, output_unit: &str) -> Option<i64> {
    let text = until_nul(duration.as_ref());
    if text.is_empty() {
        return None;
    }
    let default_unit = find_unit(default_unit.as_bytes())?;
    let output = UNITS[find_unit(output_unit.as_bytes())?].1;

    let mut s = skip_spaces(text, 0);
    let negative = at(text, s) == b'-';
    if negative {
        s += 1;
    }

    let mut total: i64 = 0;
    let mut ago = false;
    let mut parsed_any = false;
    let is_ago = |from: usize| text[from..].eq_ignore_ascii_case(b"ago");

    loop {
        s = skip_spaces(text, s);
        if s >= text.len() {
            break;
        }
        let rest = &text[s..];
        if rest.eq_ignore_ascii_case(b"never") || rest.eq_ignore_ascii_case(b"off") {
            return Some(0);
        }

        let (value, used) = str2ndd(rest);
        if used == 0 {
            if !is_ago(s) {
                return None;
            }
            ago = true;
            s += 3;
            break;
        }
        s = skip_spaces(text, s + used);

        let start = s;
        while at(text, s).is_ascii_alphabetic() {
            s += 1;
        }
        let mut length = s - start;

        let mut unit = None;
        if length == 0 {
            unit = Some(default_unit);
        } else if length >= 3 && text[s - 3..s].eq_ignore_ascii_case(b"ago") {
            // as in `daysago`
            length -= 3;
            if length > 0 && length < 16 {
                unit = find_unit(&text[start..start + length]);
                if unit.is_some() {
                    ago = true;
                    s -= 3;
                }
            }
        }
        let unit = match unit {
            Some(u) => u,
            None => {
                let name = &text[start..start + (s - start).min(15)];
                if name.eq_ignore_ascii_case(b"ago") {
                    ago = true;
                    break;
                }
                find_unit(name)?
            }
        };

        let nanoseconds = round_to_i64(value * UNITS[unit].1 as f64)?;
        total = total.checked_add(nanoseconds)?;
        parsed_any = true;
    }

    if total == i64::MIN {
        return None;
    }
    if negative {
        total = -total;
    }

    if !ago {
        while is_space(at(text, s)) {
            s += 1;
        }
        if s < text.len() {
            if !is_ago(s) {
                return None;
            }
            ago = true;
            s += 3;
        }
    }

    if ago {
        if !parsed_any {
            return None;
        }
        // a leading minus and `ago` say the same thing once
        if !negative {
            total = -total;
        }
        if skip_spaces(text, s) < text.len() {
            return None;
        }
    }

    Some(if output == 1 {
        total
    } else {
        (total as f64 / output as f64).round() as i64
    })
}

fn round_to_i64(value: f64) -> Option<i64> {
    let value = value.round();
    let limit = (1u64 << 63) as f64;
    (value.is_finite() && value >= -limit && value < limit).then_some(value as i64)
}

/// `duration_parse_seconds()`.
pub fn parse_seconds(duration: impl AsRef<[u8]>) -> Option<i32> {
    parse(duration, "s", "s")?.try_into().ok()
}

/// `duration_snprintf()`: `value` is in `unit`, which is also the smallest unit written. Zero is `off`.
/// `None` for an unknown unit or a count that does not fit in 64 bits.
pub fn format(value: i64, unit: &str, add_spaces: bool) -> Option<String> {
    use std::fmt::Write;

    if value == 0 {
        return Some("off".to_string());
    }
    let smallest = find_unit(unit.as_bytes())?;
    let mut sign = if value < 0 { "-" } else { "" };
    let mut nsec = u128::from(value.unsigned_abs()) * u128::from(UNITS[smallest].1);
    let mut out = String::new();

    for (i, &(name, multiplier, formatter)) in UNITS.iter().enumerate().rev() {
        if nsec == 0 {
            break;
        }
        if multiplier == 0 || (!formatter && i != smallest) {
            continue;
        }

        let multiplier = u128::from(multiplier);
        // only the smallest unit rounds, so that the text parses back to the value
        let rounded = if i == smallest {
            (nsec / multiplier + u128::from(nsec % multiplier > multiplier / 2)) * multiplier
        } else {
            nsec
        };

        let count = rounded / multiplier;
        if count > 0 {
            let count = u64::try_from(count).ok()?;
            let space = if add_spaces && !out.is_empty() {
                " "
            } else {
                ""
            };
            let _ = write!(out, "{space}{sign}{count}{name}");
            sign = "";

            let used = u128::from(count) * multiplier;
            if used >= nsec {
                break;
            }
            nsec -= used;
        }

        if i == smallest {
            break;
        }
    }

    if out.is_empty() {
        out.push_str("off");
    }
    Some(out)
}

#[cfg(test)]
mod tests;
