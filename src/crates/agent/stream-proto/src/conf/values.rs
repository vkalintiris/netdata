// SPDX-License-Identifier: GPL-3.0-or-later
//! What `stream.conf` adds to the option values of `inicfg`.

use nd_text::{duration, number};

pub(super) fn boolean(value: &str) -> bool {
    ["yes", "true", "on", "auto", "on demand"]
        .iter()
        .any(|w| value.eq_ignore_ascii_case(w))
}

/// A duration option in seconds: the sign is dropped, and it must fit an `int`.
pub(super) fn duration_seconds(value: &str) -> Option<i64> {
    Some(i64::from(duration::parse_seconds(value)?).abs())
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn skip_spaces(s: &[u8]) -> &[u8] {
    &s[s.iter().take_while(|c| is_space(**c)).count()..]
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
        let used = number::str2ndd(s).1.min(s.len());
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
