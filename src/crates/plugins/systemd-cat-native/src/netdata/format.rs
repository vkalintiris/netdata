// SPDX-License-Identifier: GPL-3.0-or-later
//! A record as a journal entry, a logfmt line or a JSON line.

use std::time::{SystemTime, UNIX_EPOCH};

use nd_text::datetime::rfc3339;
use nd_text::json::escape_into;

use super::Record;
use super::fields::{Field, Kind, Priority};
use crate::system;

/// The native protocol of the journal. Empty values are left out.
#[cfg(any(unix, test))]
pub(super) fn journal(record: &Record) -> Vec<u8> {
    let mut out = Vec::new();
    for (field, value) in &record.values {
        if !value.is_empty() {
            crate::entry::push_field(&mut out, field.journal_name().as_bytes(), value);
        }
    }
    out
}

/// The fields that text formats show, in their order.
fn shown(record: &Record) -> Vec<(&'static str, Field, &[u8])> {
    let mut shown: Vec<_> = record
        .values
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .filter_map(|(field, value)| Some((field.key()?, *field, value.as_slice())))
        .collect();
    shown.sort_by_key(|(_, field, _)| field.order());
    shown
}

fn number(value: &[u8]) -> Option<u64> {
    std::str::from_utf8(value).ok()?.parse().ok()
}

/// What logfmt shows for a value; `None` to leave the field out.
fn readable(kind: Kind, value: &[u8]) -> Option<Vec<u8>> {
    Some(match (kind, number(value)) {
        (Kind::Priority, _) => Priority::parse(value).name().into(),
        (Kind::Errno | Kind::Time, Some(0)) => return None,
        (Kind::Errno, Some(errno)) => {
            let errno = i32::try_from(errno).ok()?;
            match system::errno_description(errno) {
                Some(description) => format!("{errno}, {description}").into_bytes(),
                None => errno.to_string().into_bytes(),
            }
        }
        (Kind::Time, Some(usec)) => rfc3339(usec, 3, false).into_bytes(),
        _ => value.to_vec(),
    })
}

fn quoted(out: &mut Vec<u8>, text: &[u8]) {
    out.push(b'"');
    escape_into(out, text);
    out.push(b'"');
}

fn now_usec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

/// `key=value` pairs, without the newline.
pub(super) fn logfmt(record: &Record) -> Vec<u8> {
    let mut out = format!("time={}", rfc3339(now_usec(), 3, false)).into_bytes();
    for (key, field, value) in shown(record) {
        let Some(text) = readable(field.kind(), value) else {
            continue;
        };
        out.push(b' ');
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        let plain = text
            .iter()
            .all(|&c| c > b' ' && c < 0x80 && !matches!(c, b'=' | b'"' | b'\\'));
        if plain {
            out.extend_from_slice(&text);
        } else {
            quoted(&mut out, &text);
        }
    }
    out
}

/// One minified object, without the newline. What is not [`Kind::Plain`] is a number, as in the logs of the daemon.
pub(super) fn json(record: &Record) -> Vec<u8> {
    let mut out = format!("{{\"time\":{}", now_usec()).into_bytes();
    for (key, field, value) in shown(record) {
        out.extend_from_slice(b",\"");
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(b"\":");
        match number(value) {
            Some(n) if field.kind() != Kind::Plain => {
                out.extend_from_slice(n.to_string().as_bytes());
            }
            _ => quoted(&mut out, value),
        }
    }
    out.push(b'}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(fields: &[(&str, &str)]) -> Record {
        let mut record = Record::default();
        for (name, value) in fields {
            let field = Field::by_journal_name(name.as_bytes()).unwrap();
            record.set(field, value.as_bytes().to_vec());
        }
        record
    }

    /// The line without its first field, the time.
    fn after_time(line: Vec<u8>, separator: char) -> String {
        let line = String::from_utf8(line).unwrap();
        line.split_once(separator).unwrap().1.to_owned()
    }

    #[test]
    fn logfmt_has_its_own_order_names_and_quotes() {
        let line = logfmt(&record(&[
            ("MESSAGE", "two\nlines \"q\""),
            ("PRIORITY", "3"),
            ("INVOCATION_ID", "not shown"),
            ("ERRNO", "2"),
            ("ND_ALERT_VALUE", ""),
            ("ND_ALERT_STATUS_OLD", "CLEAR"),
        ]));
        // Windows has no words for the numbers of Unix
        let errno = if cfg!(windows) {
            "2"
        } else {
            "\"2, No such file or directory\""
        };
        assert_eq!(
            after_time(line, ' '),
            format!(
                "level=error errno={errno} alert_status_old=CLEAR msg=\"two\\nlines \\\"q\\\"\""
            )
        );
    }

    #[test]
    fn json_keeps_level_and_thread_numbers() {
        let line = json(&record(&[
            ("MESSAGE", "1"),
            ("PRIORITY", "6"),
            ("TID", "7"),
        ]));
        assert_eq!(
            after_time(line, ','),
            "\"level\":6,\"tid\":7,\"msg\":\"1\"}"
        );
    }

    #[test]
    fn the_journal_gets_every_field_that_has_a_value() {
        let entry = journal(&record(&[
            ("INVOCATION_ID", "i"),
            ("MESSAGE", "m"),
            ("ND_REQUEST", ""),
        ]));
        assert_eq!(entry, b"INVOCATION_ID=i\nMESSAGE=m\n");
    }
}
