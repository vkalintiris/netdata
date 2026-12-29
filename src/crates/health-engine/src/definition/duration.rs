// SPDX-License-Identifier: GPL-3.0-or-later
//! Durations as `src/libnetdata/parsers/duration.c` reads them.

use crate::number;
use crate::text::is_space;

const SECOND: i64 = 1_000_000_000;
const DAY: i64 = 24 * 3600 * SECOND;

/// The case of the letters does not matter, so `M` is minutes and not months.
const UNITS: &[(&[&str], i64)] = &[
    (&["ns", "nanosecond", "nanoseconds"], 1),
    (&["us", "microsecond", "microseconds"], 1_000),
    (&["ms", "millisecond", "milliseconds"], 1_000_000),
    (&["s", "sec", "secs", "second", "seconds"], SECOND),
    (&["m", "min", "minute", "minutes"], 60 * SECOND),
    (&["h", "hr", "hrs", "hour", "hours"], 3600 * SECOND),
    (&["d", "day", "days"], DAY),
    (&["w", "wk", "week", "weeks"], 7 * DAY),
    (&["mo", "month", "months"], 30 * DAY),
    (&["q", "quarter", "quarters"], 90 * DAY),
    (&["y", "a", "year", "years"], 365 * DAY),
];

fn unit(text: &[u8]) -> Option<i64> {
    UNITS
        .iter()
        .find(|(names, _)| names.iter().any(|name| is(text, name)))
        .map(|(_, nanoseconds)| *nanoseconds)
}

fn is(text: &[u8], word: &str) -> bool {
    text.eq_ignore_ascii_case(word.as_bytes())
}

/// A sum of numbers with units, for example `1h30m`, in seconds. A number without a unit is seconds. `ago` at the end or
/// `-` at the start makes it negative.
pub(crate) fn seconds(text: &[u8]) -> Option<i32> {
    let nanoseconds = nanoseconds(text)?;
    i32::try_from((nanoseconds as f64 / SECOND as f64).round() as i64).ok()
}

fn nanoseconds(text: &[u8]) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let mut rest = skip_spaces(text);
    let negative = rest.first() == Some(&b'-');
    if negative {
        rest = &rest[1..];
    }

    let mut sum = 0i64;
    let mut any = false;
    let mut ago = false;
    loop {
        rest = skip_spaces(rest);
        if rest.is_empty() {
            break;
        }
        if is(rest, "never") || is(rest, "off") {
            return Some(0);
        }

        let (number, length) = number::read(rest);
        if length == 0 {
            if !is(rest, "ago") {
                return None;
            }
            ago = true;
            break;
        }
        rest = skip_spaces(&rest[length..]);

        let letters = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
        let (name, after) = rest.split_at(letters);
        let nanoseconds = match name {
            b"" => {
                rest = after;
                SECOND
            }
            // The number before a lone `ago` is lost, and nothing may follow.
            _ if is(name, "ago") => {
                if !after.iter().all(|c| is_space(*c)) {
                    return None;
                }
                ago = true;
                break;
            }
            _ => match without_ago(name).and_then(unit) {
                Some(nanoseconds) => {
                    rest = &rest[letters - 3..];
                    nanoseconds
                }
                None => {
                    rest = after;
                    unit(name)?
                }
            },
        };

        sum = sum.checked_add(whole(number * nanoseconds as f64)?)?;
        any = true;
    }

    if sum == i64::MIN || ago && !any {
        return None;
    }
    Some(if negative || ago { -sum } else { sum })
}

/// `daysago` is `days` and `ago`.
fn without_ago(name: &[u8]) -> Option<&[u8]> {
    let (unit, end) = name.split_at_checked(name.len().checked_sub(3)?)?;
    is(end, "ago").then_some(unit)
}

fn skip_spaces(text: &[u8]) -> &[u8] {
    let spaces = text.iter().take_while(|c| is_space(**c)).count();
    &text[spaces..]
}

/// Rounds, unless the number does not fit.
fn whole(number: f64) -> Option<i64> {
    let number = number.round();
    let limit = -(i64::MIN as f64);
    (-limit..limit).contains(&number).then_some(number as i64)
}
