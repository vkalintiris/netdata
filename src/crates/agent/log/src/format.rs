// SPDX-License-Identifier: GPL-3.0-or-later
//! A record as a logfmt line or a JSON line.

use nd_text::datetime::rfc3339;
use nd_text::json::escape_into;
use nd_text::number::{print_f64, print_i64, print_u64};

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

pub(crate) fn raw(out: &mut Vec<u8>, value: &Value) {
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

/// Appends a value as people read it: a date, the name of a priority, an error with its description. `false` when there is
/// nothing to show.
pub(crate) fn readable(out: &mut Vec<u8>, kind: Kind, value: &Value) -> bool {
    match (kind, number(value)) {
        (Kind::Time, Some(0)) => return false,
        (Kind::Time, Some(ut)) => out.extend_from_slice(rfc3339(ut, 3, false).as_bytes()),
        (Kind::Priority, Some(n)) => {
            out.extend_from_slice(Priority::from_number(n).name().as_bytes());
        }
        (Kind::Errno, Some(n)) => match i64::try_from(n).ok().and_then(errno_field) {
            Some(errno) => out.extend_from_slice(errno.as_bytes()),
            None => return false,
        },
        _ => raw(out, value),
    }
    true
}

/// One line, without the newline.
pub(crate) fn logfmt(record: &Record) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    let mut text = Vec::new();
    for (key, value) in record.iter() {
        let Some(name) = key.name else { continue };
        text.clear();
        if !readable(&mut text, key.kind, value) {
            continue;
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
