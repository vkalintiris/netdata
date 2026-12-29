// SPDX-License-Identifier: GPL-3.0-or-later
//! A value with its unit, as badges and alert notifications show it (`format_value_and_unit()`).

use crate::cstr::until_nul;

/// The size of the C buffer of the callers (`VALUE_STRING_SIZE`): at most 99 bytes come out.
const MAX: usize = 99;

fn truncated(mut text: Vec<u8>, max: usize) -> Vec<u8> {
    text.truncate(max);
    text
}

/// Seconds, minutes and hours are written as `1 day 02:03:04` and the like. `None` when the value is not one.
fn time(value: f64, units: &[u8]) -> Option<String> {
    let (unit, suffix) = match units {
        b"seconds" => (1, ""),
        b"seconds ago" => (1, " ago"),
        b"minutes" => (60, ""),
        b"minutes ago" => (60, " ago"),
        b"hours" => (3600, ""),
        b"hours ago" => (3600, " ago"),
        _ => return None,
    };

    if value == 0.0 {
        return Some("now".to_string());
    }
    // 2^64: the first value that does not fit a size_t
    if value.is_nan() || value.is_infinite() || value < 0.0 || value >= 2f64.powi(64) {
        return Some("undefined".to_string());
    }
    let v = value as u64;

    Some(match unit {
        1 => {
            let (d, h, m, s) = (v / 86_400, v % 86_400 / 3600, v % 3600 / 60, v % 60);
            let days = if d == 1 { "day" } else { "days" };
            if d != 0 {
                format!("{d} {days} {h:02}:{m:02}:{s:02}{suffix}")
            } else {
                format!("{h:02}:{m:02}:{s:02}{suffix}")
            }
        }
        60 => {
            let (d, h, m) = (v / 1440, v % 1440 / 60, v % 60);
            if d != 0 {
                format!("{d}d {h:02}h {m:02}m{suffix}")
            } else {
                format!("{h}h {m}m{suffix}")
            }
        }
        _ => {
            let (d, h) = (v / 24, v % 24);
            if d != 0 {
                format!("{d}d {h}h{suffix}")
            } else {
                format!("{h}h{suffix}")
            }
        }
    })
}

/// The number with `precision` decimals (at most 50), or with a precision chosen by its size when `None`, then the
/// units, separated by a space when they start with a letter or a digit.
fn number(value: f64, units: &[u8], precision: Option<usize>) -> Vec<u8> {
    let separator: &[u8] = if units.first().is_some_and(u8::is_ascii_alphanumeric) {
        b" "
    } else {
        b""
    };

    let mut out = match precision {
        Some(p) => format!("{value:.*}", p.min(50)).into_bytes(),
        None => {
            let abs = value.abs();
            let decimals = match abs {
                a if a >= 1000.0 => 0,
                a if a >= 10.0 => 1,
                a if a >= 0.1 => 2,
                a if a >= 0.01 => 4,
                a if a >= 0.001 => 5,
                a if a >= 0.0001 => 6,
                _ => 7,
            };
            let mut text = truncated(format!("{value:.decimals$}").into_bytes(), MAX);

            if decimals != 0 {
                // trailing zeros of the fraction, never the first digit
                let stop = usize::from(value < 0.0);
                while text.len() > stop + 1 {
                    match text.last() {
                        Some(b'0') => {
                            text.pop();
                        }
                        Some(b'.') => {
                            text.pop();
                            break;
                        }
                        _ => break,
                    }
                }
            }
            text
        }
    };

    out.extend_from_slice(separator);
    out.extend_from_slice(units);
    truncated(out, MAX)
}

/// `format_value_and_unit()`. `precision` is the number of decimals; `None` picks it from the value. Units such as
/// `seconds`, `on/off` or `percent` change the form.
pub fn format_value_and_unit(
    value: f64,
    units: impl AsRef<[u8]>,
    precision: Option<usize>,
) -> Vec<u8> {
    let mut units = until_nul(units.as_ref());

    if let Some(text) = time(value, units) {
        return text.into_bytes();
    }

    let words = match units {
        b"on/off" | b"on-off" | b"onoff" => Some(("on", "off")),
        b"up/down" | b"up-down" | b"updown" => Some(("up", "down")),
        b"ok/error" | b"ok-error" | b"okerror" => Some(("ok", "error")),
        b"ok/failed" | b"ok-failed" | b"okfailed" => Some(("ok", "failed")),
        _ => None,
    };
    if let Some((yes, no)) = words {
        return (if value != 0.0 { yes } else { no }).into();
    }

    match units {
        b"empty" | b"null" => units = b"",
        b"percentage" | b"percent" | b"pcent" => units = b"%",
        _ => {}
    }

    if !value.is_finite() {
        return b"-".to_vec();
    }

    number(value, units, precision)
}

#[cfg(test)]
mod tests;
