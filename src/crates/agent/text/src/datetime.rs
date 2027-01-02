// SPDX-License-Identifier: GPL-3.0-or-later
//! Dates: RFC 3339, ISO 8601, the HTTP form of RFC 7231, and the fixed forms of the data exports.
//!
//! Local time follows `TZ` and the system zone database, on Windows the zone of the computer, as in the C daemon.

use crate::cstr::{at, skip_spaces, until_nul};
use crate::localtime::{Tm, days_from_civil, local, utc};

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const USEC: u64 = 1_000_000;

fn broken_down(usec: u64, in_utc: bool) -> Option<Tm> {
    let t = (usec / USEC) as i64;
    if in_utc { utc(t) } else { local(t) }
}

/// The offset from UTC as whole hours and the remaining minutes, both truncated toward zero.
fn offset_parts(offset: i64) -> (i64, i64) {
    (offset / 3600, offset % 3600 / 60)
}

/// `rfc3339_datetime_ut()`: `2024-05-06T07:08:09.12Z`, or `+03:00` for local time. The fraction, of at most 9
/// digits, is left out when it is zero. Empty when the time cannot be broken down.
pub fn rfc3339(usec: u64, fraction_digits: usize, in_utc: bool) -> String {
    use std::fmt::Write;

    let Some(tm) = broken_down(usec, in_utc) else {
        return String::new();
    };
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.year.clamp(0, 9999),
        tm.month,
        tm.day,
        tm.hour,
        tm.minute,
        tm.second
    );

    let digits = fraction_digits.min(9);
    let fraction = usec % USEC;
    if digits != 0 && fraction != 0 {
        let scaled = if digits <= 6 {
            fraction / 10u64.pow(6 - digits as u32)
        } else {
            fraction * 10u64.pow(digits as u32 - 6)
        };
        let _ = write!(out, ".{scaled:0digits$}");
    }

    let (hours, minutes) = offset_parts(tm.offset);
    if in_utc || (hours == 0 && minutes == 0) {
        out.push('Z');
    } else {
        let sign = if hours >= 0 { '+' } else { '-' };
        let _ = write!(out, "{sign}{:02}:{:02}", hours.abs(), minutes.abs());
    }
    out
}

/// One numeric field of `strptime()`: at most `width` digits, stopping before the value could exceed `max`.
fn field(s: &[u8], i: &mut usize, min: i64, max: i64, width: usize) -> Option<i64> {
    *i = skip_spaces(s, *i);
    if !at(s, *i).is_ascii_digit() {
        return None;
    }
    let mut n = 0i64;
    let mut used = 0;
    loop {
        n = n * 10 + i64::from(at(s, *i) - b'0');
        *i += 1;
        used += 1;
        if used >= width || n * 10 > max || !at(s, *i).is_ascii_digit() {
            break;
        }
    }
    (min..=max).contains(&n).then_some(n)
}

fn days_of(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `rfc3339_parse_ut()`: microseconds since the epoch and the number of bytes used; text may follow. A zone
/// (`Z` or `±hh:mm`) is required.
pub fn parse_rfc3339(text: impl AsRef<[u8]>) -> Option<(u64, usize)> {
    let s = until_nul(text.as_ref());
    let mut i = 0;
    let literal = |i: &mut usize, c: u8| (at(s, *i) == c).then(|| *i += 1);

    // strptime() skips any isspace() byte in front of a number, but not in front of a literal
    let year = field(s, &mut i, 0, 9999, 4)?;
    literal(&mut i, b'-')?;
    let month = field(s, &mut i, 1, 12, 2)?;
    literal(&mut i, b'-')?;
    let day = field(s, &mut i, 1, days_of(year, month), 2)?;
    literal(&mut i, b'T')?;
    let hour = field(s, &mut i, 0, 23, 2)?;
    literal(&mut i, b':')?;
    let minute = field(s, &mut i, 0, 59, 2)?;
    literal(&mut i, b':')?;
    let second = field(s, &mut i, 0, 61, 2)?;

    let mut usec = 0u64;
    if at(s, i) == b'.' {
        i += 1;
        let start = i;
        while at(s, i).is_ascii_digit() {
            if i - start == 9 {
                return None;
            }
            usec = usec * 10 + u64::from(s[i] - b'0');
            i += 1;
        }
        let digits = (i - start) as u32;
        if digits == 0 {
            return None;
        }
        if digits <= 6 {
            usec *= 10u64.pow(6 - digits);
        } else {
            usec /= 10u64.pow(digits - 6);
        }
    }

    let mut offset = 0i64;
    match at(s, i) {
        sign @ (b'+' | b'-') => {
            let digit = |k: usize| {
                at(s, i + k)
                    .is_ascii_digit()
                    .then(|| i64::from(s[i + k] - b'0'))
            };
            let hours = digit(1)? * 10 + digit(2)?;
            if at(s, i + 3) != b':' {
                return None;
            }
            let minutes = digit(4)? * 10 + digit(5)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            offset = hours * 3600 + minutes * 60;
            if sign == b'-' {
                offset = -offset;
            }
            i += 6;
        }
        b'Z' => i += 1,
        _ => return None,
    }

    let epoch = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    let timestamp = (epoch as u64)
        .wrapping_mul(USEC)
        .wrapping_add(usec)
        .wrapping_sub((offset as u64).wrapping_mul(USEC));
    Some((timestamp, i))
}

/// `rfc7231_datetime()`: `Mon, 06 May 2024 07:08:09 GMT`. Empty when it does not fit the 30 bytes of C.
pub fn rfc7231(seconds: i64) -> String {
    let Some(tm) = utc(seconds) else {
        return String::new();
    };
    let out = format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[tm.weekday as usize],
        tm.day,
        MONTHS[tm.month as usize - 1],
        tm.year,
        tm.hour,
        tm.minute,
        tm.second
    );
    if out.len() < 30 { out } else { String::new() }
}

/// `buffer_date()`: `2014-04-01 03:28:20`, for a year of at most four digits.
pub fn date(year: u32, month: u32, day: u32, hours: u32, minutes: u32, seconds: u32) -> String {
    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02}:{seconds:02}")
}

/// `buffer_jsdate()`: `Date(2014,4,1,3,28,20)`. The month is written as given.
pub fn js_date(year: u32, month: u32, day: u32, hours: u32, minutes: u32, seconds: u32) -> String {
    format!("Date({year:04},{month},{day},{hours},{minutes},{seconds})")
}

#[cfg(test)]
mod tests;
