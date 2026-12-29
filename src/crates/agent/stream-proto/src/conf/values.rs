// SPDX-License-Identifier: GPL-3.0-or-later
//! Option values as `inicfg` reads them (`inicfg_api.c`, `parsers/duration.c`, `parsers/size.c`).

use crate::number::str2ndd;

pub(super) const NANOSECOND: u64 = 1;
pub(super) const SECOND: u64 = 1_000_000_000;

pub(super) fn boolean(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|w| value.eq_ignore_ascii_case(w))
}

/// Unit names and their nanoseconds. The first match without case wins, so `M` is a minute.
const UNITS: [(&str, u64); 42] = {
    const MIN: u64 = 60 * SECOND;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    const WEEK: u64 = 7 * DAY;
    const MONTH: u64 = 30 * DAY;
    const QUARTER: u64 = 3 * MONTH;
    const YEAR: u64 = 365 * DAY;
    [
        ("ns", 1),
        ("nanosecond", 1),
        ("nanoseconds", 1),
        ("us", 1000),
        ("microsecond", 1000),
        ("microseconds", 1000),
        ("ms", 1_000_000),
        ("millisecond", 1_000_000),
        ("milliseconds", 1_000_000),
        ("s", SECOND),
        ("sec", SECOND),
        ("secs", SECOND),
        ("second", SECOND),
        ("seconds", SECOND),
        ("m", MIN),
        ("min", MIN),
        ("minute", MIN),
        ("minutes", MIN),
        ("h", HOUR),
        ("hr", HOUR),
        ("hrs", HOUR),
        ("hour", HOUR),
        ("hours", HOUR),
        ("d", DAY),
        ("day", DAY),
        ("days", DAY),
        ("w", WEEK),
        ("wk", WEEK),
        ("week", WEEK),
        ("weeks", WEEK),
        ("mo", MONTH),
        ("M", MONTH),
        ("month", MONTH),
        ("months", MONTH),
        ("q", QUARTER),
        ("quarter", QUARTER),
        ("quarters", QUARTER),
        ("y", YEAR),
        ("Y", YEAR),
        ("a", YEAR),
        ("year", YEAR),
        ("years", YEAR),
    ]
};

fn unit(name: &[u8]) -> Option<u64> {
    UNITS
        .iter()
        .find(|(n, _)| name.eq_ignore_ascii_case(n.as_bytes()))
        .map(|(_, m)| *m)
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn skip_spaces(s: &[u8]) -> &[u8] {
    &s[s.iter().take_while(|c| is_space(**c)).count()..]
}

/// Rounds half away from zero into the range of an `i64`.
fn round_i64(value: f64) -> Option<i64> {
    let value = value.round();
    let limit = 9_223_372_036_854_775_808.0;
    (value.is_finite() && value >= -limit && value < limit).then_some(value as i64)
}

/// `duration_parse()`: a sum of numbers with units, in `output` units.
pub(super) fn duration(text: &str, default_unit: u64, output: u64) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let mut s = skip_spaces(text.as_bytes());
    let mut sign = 1;
    if let [b'-', rest @ ..] = s {
        (s, sign) = (rest, -1);
    }

    let (mut total, mut ago, mut any) = (0i64, false, false);
    while !s.is_empty() {
        s = skip_spaces(s);
        if s.is_empty() {
            break;
        }
        if s.eq_ignore_ascii_case(b"never") || s.eq_ignore_ascii_case(b"off") {
            return Some(0);
        }

        let (value, used) = str2ndd(s);
        if used == 0 {
            if s.eq_ignore_ascii_case(b"ago") {
                ago = true;
                s = &s[3..];
                break;
            }
            return None;
        }
        s = skip_spaces(&s[used.min(s.len())..]);

        let letters = s.iter().take_while(|c| c.is_ascii_alphabetic()).count();
        let (word, mut rest) = s.split_at(letters);
        let multiplier = if word.is_empty() {
            default_unit
        } else {
            // a unit glued to "ago"
            let glued = word
                .len()
                .checked_sub(3)
                .filter(|n| *n > 0 && *n < 16 && word[*n..].eq_ignore_ascii_case(b"ago"))
                .and_then(|n| unit(&word[..n]).map(|m| (n, m)));
            match glued {
                Some((n, multiplier)) => {
                    ago = true;
                    rest = &s[n..];
                    multiplier
                }
                None => {
                    let word = &word[..word.len().min(15)];
                    if word.eq_ignore_ascii_case(b"ago") {
                        ago = true;
                        s = rest;
                        break;
                    }
                    unit(word)?
                }
            }
        };
        s = rest;

        total = total.checked_add(round_i64(value * multiplier as f64)?)?;
        any = true;
    }

    if total == i64::MIN {
        return None;
    }
    total *= sign;

    if !ago {
        s = skip_spaces(s);
        if !s.is_empty() {
            if !s.eq_ignore_ascii_case(b"ago") {
                return None;
            }
            ago = true;
            s = &s[3..];
        }
    }
    if ago {
        if !any {
            return None;
        }
        if sign > 0 {
            total = -total;
        }
        if !skip_spaces(s).is_empty() {
            return None;
        }
    }

    if output == 1 {
        Some(total)
    } else {
        Some((total as f64 / output as f64).round() as i64)
    }
}

/// A duration option in seconds: the sign is dropped, and it must fit an `int`.
pub(super) fn duration_seconds(value: &str) -> Option<i64> {
    let seconds = i32::try_from(duration(value, SECOND, SECOND)?).ok()?;
    Some(i64::from(seconds).abs())
}

/// Whether a duration that reads as 0 was written as 0, not rounded to it.
pub(super) fn is_explicit_zero(value: &str) -> bool {
    let mut s = skip_spaces(value.as_bytes());
    if s.eq_ignore_ascii_case(b"off") || s.eq_ignore_ascii_case(b"never") {
        return true;
    }

    let mut parsed = false;
    while !s.is_empty() {
        s = skip_spaces(s);
        if s.is_empty() || s.eq_ignore_ascii_case(b"ago") {
            break;
        }
        let used = str2ndd(s).1.min(s.len());
        if used == 0 {
            return false;
        }
        parsed = true;
        let mantissa = s[..used].iter().take_while(|c| !matches!(c, b'e' | b'E'));
        if mantissa.into_iter().any(|c| matches!(c, b'1'..=b'9')) {
            return false;
        }
        s = skip_spaces(&s[used..]);
        s = &s[s.iter().take_while(|c| c.is_ascii_alphabetic()).count()..];
    }
    parsed
}

pub(super) fn has_ago_suffix(value: &str) -> bool {
    let value = value.trim_ascii_end().as_bytes();
    value.len() >= 3 && value[value.len() - 3..].eq_ignore_ascii_case(b"ago")
}

/// Size units and their bytes; case sensitive.
const SIZES: [(&str, u64); 17] = {
    const K: u64 = 1000;
    const KI: u64 = 1024;
    [
        ("B", 1),
        ("k", K),
        ("K", K),
        ("KB", K),
        ("KiB", KI),
        ("M", K * K),
        ("MB", K * K),
        ("MiB", KI * KI),
        ("G", K * K * K),
        ("GB", K * K * K),
        ("GiB", KI * KI * KI),
        ("T", K * K * K * K),
        ("TB", K * K * K * K),
        ("TiB", KI * KI * KI * KI),
        ("P", K * K * K * K * K),
        ("PB", K * K * K * K * K),
        ("PiB", KI * KI * KI * KI * KI),
    ]
};

/// The number at the start of `s` as `strtod()` reads finite ones, with the bytes it took; 0 if there is none.
/// Infinities and NaN cannot make a size.
fn strtod(s: &[u8]) -> (f64, usize) {
    let sign = usize::from(matches!(s.first(), Some(b'+' | b'-')));
    let negate = |v: f64| if s.first() == Some(&b'-') { -v } else { v };
    let digits = |from: usize, radix: u32| {
        from + s.get(from..).map_or(0, |t| {
            t.iter()
                .take_while(|c| (**c as char).is_digit(radix))
                .count()
        })
    };
    // where the digits of a signed exponent marked at `at` start and end, if there are any
    let exponent = |at: usize, mark: u8| {
        if !s.get(at).is_some_and(|c| c.eq_ignore_ascii_case(&mark)) {
            return None;
        }
        let from = at + 1 + usize::from(matches!(s.get(at + 1), Some(b'+' | b'-')));
        let end = digits(from, 10);
        (end > from).then_some(end)
    };
    // the digits before and after the point
    let mantissa = |from: usize, radix: u32| {
        let whole = digits(from, radix);
        let end = if s.get(whole) == Some(&b'.') {
            digits(whole + 1, radix)
        } else {
            whole
        };
        let count = (whole - from) + end.saturating_sub(whole + 1);
        (whole, end, count)
    };

    if matches!(s.get(sign..sign + 2), Some(b"0x" | b"0X")) {
        let (whole, mut end, count) = mantissa(sign + 2, 16);
        if count > 0 {
            // collected exactly and rounded once; past 60 bits only whether something follows matters
            let (mut value, mut scale) = (0u64, 0i32);
            for (i, c) in s.iter().enumerate().take(end).skip(sign + 2) {
                if let Some(digit) = (*c as char).to_digit(16) {
                    let fraction = i > whole;
                    if value >> 60 == 0 {
                        value = value << 4 | u64::from(digit);
                        scale = scale.saturating_sub(if fraction { 4 } else { 0 });
                    } else {
                        value |= u64::from(digit != 0);
                        scale = scale.saturating_add(if fraction { 0 } else { 4 });
                    }
                }
            }
            if let Some(after) = exponent(end, b'p') {
                let text = std::str::from_utf8(&s[end + 1..after]).unwrap_or("0");
                let beyond = if text.starts_with('-') {
                    i32::MIN / 2
                } else {
                    i32::MAX / 2
                };
                scale = scale.saturating_add(text.parse().unwrap_or(beyond));
                end = after;
            }
            return (negate(value as f64 * 2f64.powi(scale)), end);
        }
    }

    let (_, mut end, count) = mantissa(sign, 10);
    if count == 0 {
        return (0.0, 0);
    }
    end = exponent(end, b'e').unwrap_or(end);
    let value = std::str::from_utf8(&s[..end])
        .ok()
        .and_then(|t| t.parse().ok());
    value.map_or((0.0, 0), |v| (v, end))
}

/// `size_parse_bytes()`.
pub(super) fn size_bytes(value: &str) -> Option<u64> {
    let s = skip_spaces(value.as_bytes());
    if value.is_empty() {
        return None;
    }
    if s == b"off" {
        return Some(0);
    }
    let (number, used) = strtod(s);
    if used == 0 || number < 0.0 {
        return None;
    }
    let rest = skip_spaces(&s[used..]);
    let letters = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    // longer units are cut to the length of the longest known one
    let word = &rest[..letters.min(3)];
    let multiplier = if word.is_empty() {
        1
    } else {
        SIZES.iter().find(|(n, _)| n.as_bytes() == word)?.1
    };
    let bytes = (number * multiplier as f64).round();
    (bytes.is_finite() && (0.0..18_446_744_073_709_551_616.0).contains(&bytes))
        .then_some(bytes as u64)
}
