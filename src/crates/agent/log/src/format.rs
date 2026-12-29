// SPDX-License-Identifier: GPL-3.0-or-later
//! A record as a logfmt line, a JSON line or a journal datagram.

use nd_text::json::escape_into;
use nd_text::number::{print_f64, print_i64, print_u64};
use nd_text::{datetime, datetime::rfc3339};

use crate::field::{Kind, Record, Value};
use crate::types::Priority;

/// The description of an `errno` value, as `strerror()` gives it.
pub(crate) fn errno_text(errno: i32) -> String {
    let text = std::io::Error::from_raw_os_error(errno).to_string();
    match text.rsplit_once(" (os error ") {
        Some((description, _)) => description.to_owned(),
        None => text,
    }
}

pub(crate) fn errno_field(errno: i64) -> Option<String> {
    let errno = i32::try_from(errno).ok().filter(|e| *e != 0)?;
    Some(format!("{errno}, {}", errno_text(errno)))
}

fn number(value: &Value) -> Option<u64> {
    match value {
        Value::Unsigned(n) => Some(*n),
        Value::Signed(n) => u64::try_from(*n).ok(),
        Value::Text(t) => t.parse().ok(),
        Value::Real(_) => None,
    }
}

fn raw(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Text(t) => out.extend_from_slice(t.as_bytes()),
        Value::Unsigned(n) => print_u64(out, *n),
        Value::Signed(n) => print_i64(out, *n),
        Value::Real(n) => print_f64(out, *n),
    }
}

fn needs_quotes(text: &[u8]) -> bool {
    text.is_empty()
        || text
            .iter()
            .any(|&c| c <= b' ' || c >= 0x80 || matches!(c, b'=' | b'"' | b'\\'))
}

/// JSON escapes, also past a NUL, where [`escape_into`] stops.
fn escape(out: &mut Vec<u8>, text: &[u8]) {
    for (i, part) in text.split(|&c| c == 0).enumerate() {
        if i > 0 {
            out.extend_from_slice(b"\\u0000");
        }
        escape_into(out, part);
    }
}

/// One line, without the newline.
pub(crate) fn logfmt(record: &Record) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    let mut text = Vec::new();
    for (key, value) in record.iter() {
        let Some(name) = key.name else { continue };
        text.clear();
        match (key.kind, number(value)) {
            (Kind::Time, Some(0)) => continue,
            (Kind::Time, Some(ut)) => {
                text.extend_from_slice(rfc3339(ut, 3, false).as_bytes());
            }
            (Kind::Priority, Some(n)) => {
                text.extend_from_slice(Priority::from_number(n).name().as_bytes());
            }
            (Kind::Errno, Some(n)) => match i64::try_from(n).ok().and_then(errno_field) {
                Some(errno) => text.extend_from_slice(errno.as_bytes()),
                None => continue,
            },
            _ => raw(&mut text, value),
        }
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend_from_slice(name.as_bytes());
        out.push(b'=');
        let quotes = needs_quotes(&text);
        if quotes {
            out.push(b'"');
        }
        escape(&mut out, &text);
        if quotes {
            out.push(b'"');
        }
    }
    out
}

/// One minified object, without the newline. Numbers stay numbers: no dates and no names of priorities.
pub(crate) fn json(record: &Record) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.push(b'{');
    for (key, value) in record.iter() {
        let Some(name) = key.name else { continue };
        if out.len() > 1 {
            out.push(b',');
        }
        out.push(b'"');
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"\":");
        match value {
            Value::Text(t) => {
                out.push(b'"');
                escape(&mut out, t.as_bytes());
                out.push(b'"');
            }
            other => raw(&mut out, other),
        }
    }
    out.push(b'}');
    out
}

/// The native protocol of the journal.
pub(crate) fn journal(record: &Record) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    let mut text = Vec::new();
    for (key, value) in record.iter() {
        let Some(name) = key.journal else { continue };
        text.clear();
        raw(&mut text, value);
        out.extend_from_slice(name.as_bytes());
        if text.contains(&b'\n') {
            // a value with newlines is sent with its length
            out.push(b'\n');
            out.extend_from_slice(&(text.len() as u64).to_le_bytes());
        } else {
            out.push(b'=');
        }
        out.extend_from_slice(&text);
        out.push(b'\n');
    }
    out
}

/// `Mmm dd hh:mm:ss` in local time, the date of a syslog message.
pub(crate) fn syslog_date(usec: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let iso = datetime::rfc3339(usec, 0, false);
    let part = |range| iso.get(range).unwrap_or_default();
    let month = part(5..7)
        .parse::<usize>()
        .ok()
        .and_then(|m| MONTHS.get(m.checked_sub(1)?))
        .unwrap_or(&"Jan");
    let day: u32 = part(8..10).parse().unwrap_or(1);
    format!("{month} {day:>2} {}", part(11..19))
}
