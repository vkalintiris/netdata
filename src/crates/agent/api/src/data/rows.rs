// SPDX-License-Identifier: GPL-3.0-or-later
//! Rows of plain values in JSON, and the table of the Google charts. C: `rrdr2json()`.

use chrono::{Datelike, Local, TimeZone, Timelike};
use nd_base::Seconds;
use nd_text::datetime;
use nd_text::json::escape_into;
use nd_text::number::{print_f64, print_i64};

use super::result::{AnswerOptions as _, Options, Table, ValueFlags};
use crate::Watch;

/// Which numbers of the cells go into the rows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum What {
    Values,
    AnomalyRates,
}

/// The rows as answers list them: the newest first, unless asked otherwise.
pub(super) fn row_order(table: &Table) -> Box<dyn Iterator<Item = usize>> {
    if table.options.contains(Options::REVERSED) {
        Box::new(0..table.rows)
    } else {
        Box::new((0..table.rows).rev())
    }
}

fn local(time: Seconds) -> Option<[u32; 6]> {
    let t = Local.timestamp_opt(time, 0).single()?;
    let year = u32::try_from(t.year()).ok()?;
    Some([year, t.month(), t.day(), t.hour(), t.minute(), t.second()])
}

/// `2026-12-29 18:00:00` in local time.
pub(super) fn local_date(time: Seconds) -> String {
    local(time).map_or_else(String::new, |[y, m, d, h, min, s]| {
        datetime::date(y, m, d, h, min, s)
    })
}

/// `Date(2026,11,29,18,0,0)` in local time: JavaScript counts months from 0.
fn js_date(time: Seconds) -> String {
    local(time).map_or_else(
        || "Date(0)".to_string(),
        |[y, m, d, h, min, s]| datetime::js_date(y, m - 1, d, h, min, s),
    )
}

pub(super) fn push_value(out: &mut Vec<u8>, table: &Table, row: usize, column: usize) {
    if !table.flags(row, column).contains(ValueFlags::EMPTY) {
        print_f64(out, table.value(row, column));
    } else if table.options.contains(Options::NULL2ZERO) {
        out.push(b'0');
    } else {
        out.extend_from_slice(b"null");
    }
}

fn separated<T>(
    out: &mut Vec<u8>,
    items: impl Iterator<Item = T>,
    separator: &str,
    mut write: impl FnMut(&mut Vec<u8>, T),
) {
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.extend_from_slice(separator.as_bytes());
        }
        write(out, item);
    }
}

/// `{"labels":["time","a"],"data":[[t,1]]}`, or rows as objects with `objectrows`.
pub(super) fn json(table: &Table, what: What, watch: &Watch<'_>) -> Vec<u8> {
    let options = table.options;
    let columns: Vec<usize> = table.exposed().collect();
    let objects = options.contains(Options::OBJECT_ROWS);
    let name = |out: &mut Vec<u8>, c: usize| {
        out.push(b'"');
        escape_into(out, table.columns.get(c).map_or("", |c| c.name.as_str()));
        out.push(b'"');
    };

    let mut out = b"{\"labels\":[\"time\"".to_vec();
    if columns.is_empty() {
        out.extend_from_slice(b",\"no data\"],\"data\":[]}");
        return out;
    }
    for &c in &columns {
        out.push(b',');
        name(&mut out, c);
    }
    out.extend_from_slice(b"],\"data\":[\n");
    separated(&mut out, row_order(table), ",\n", |out, row| {
        if !watch.more(out.len()) {
            return;
        }
        let time = table.time(row);
        out.extend_from_slice(if objects { b"{\"time\":" } else { b"[" });
        if options.contains(Options::GOOGLE_JSON) {
            out.extend_from_slice(b"new ");
            out.extend_from_slice(js_date(time).as_bytes());
        } else if options.contains(Options::RFC3339) {
            let text = datetime::rfc3339(time.max(0) as u64 * 1_000_000, 0, true);
            out.extend_from_slice(format!("\"{text}\"").as_bytes());
        } else {
            print_i64(out, time);
            if options.contains(Options::MILLISECONDS) {
                out.extend_from_slice(b"000");
            }
        }
        for &c in &columns {
            out.push(b',');
            if objects {
                name(out, c);
                out.push(b':');
            }
            match what {
                What::Values => push_value(out, table, row, c),
                What::AnomalyRates => print_f64(out, table.anomaly_rate(row, c)),
            }
        }
        out.push(if objects { b'}' } else { b']' });
    });
    out.extend_from_slice(b"\n]}");
    out
}

/// A string in single quotes, for the flavour of JSON that is JavaScript.
fn single_quoted(out: &mut Vec<u8>, text: &str) {
    out.push(b'\'');
    for c in text.bytes() {
        match c {
            0..b' ' => out.extend_from_slice(format!("\\u{c:04X}").as_bytes()),
            b'\\' | b'\'' => out.extend_from_slice(&[b'\\', c]),
            _ => out.push(c),
        }
    }
    out.push(b'\'');
}

/// The `DataTable` of the Google charts. With `google_json`, keys have no quotes and strings have single ones.
pub(super) fn datatable(table: &Table, watch: &Watch<'_>) -> Vec<u8> {
    let google = table.options.contains(Options::GOOGLE_JSON);
    let key = |name: &str| {
        if google {
            name.to_string()
        } else {
            format!("\"{name}\"")
        }
    };
    let string = |out: &mut Vec<u8>, text: &str| {
        if google {
            single_quoted(out, text);
        } else {
            out.push(b'"');
            escape_into(out, text);
            out.push(b'"');
        }
    };
    let columns: Vec<usize> = table.exposed().collect();
    let names = columns
        .iter()
        .filter_map(|&c| table.columns.get(c))
        .map(|c| c.name.as_str());

    let mut out = format!("{{{}:[\n", key("cols")).into_bytes();
    let heads = [
        ("time", "datetime", ""),
        ("", "string", "annotation"),
        ("", "string", "annotationText"),
    ]
    .into_iter()
    .chain(names.map(|name| (name, "number", "")))
    .chain(columns.is_empty().then_some(("no data", "number", "")));
    separated(&mut out, heads, ",\n", |out, (label, kind, role)| {
        out.push(b'{');
        let members = [
            ("id", ""),
            ("label", label),
            ("pattern", ""),
            ("type", kind),
        ];
        separated(out, members.into_iter(), ",", |out, (name, value)| {
            out.extend_from_slice(key(name).as_bytes());
            out.push(b':');
            string(out, value);
        });
        if !role.is_empty() {
            out.extend_from_slice(format!(",{}:{{{}:", key("p"), key("role")).as_bytes());
            string(out, role);
            out.push(b'}');
        }
        out.push(b'}');
    });
    out.extend_from_slice(format!("\n],{}:[\n", key("rows")).as_bytes());
    if !columns.is_empty() {
        let cell = format!("{{{}:", key("v"));
        separated(&mut out, row_order(table), ",\n", |out, row| {
            if !watch.more(out.len()) {
                return;
            }
            out.extend_from_slice(format!("{{{}:[{cell}", key("c")).as_bytes());
            string(out, &js_date(table.time(row)));
            // one annotation per row is all that Google supports
            let reset = columns
                .iter()
                .any(|&c| table.flags(row, c).contains(ValueFlags::RESET));
            for text in ["RESET OR OVERFLOW", "The counters have been wrapped."] {
                out.extend_from_slice(format!("}},{cell}").as_bytes());
                if reset {
                    string(out, text);
                } else {
                    out.extend_from_slice(b"null");
                }
            }
            for &c in &columns {
                out.extend_from_slice(format!("}},{cell}").as_bytes());
                push_value(out, table, row, c);
            }
            out.extend_from_slice(b"}]}");
        });
    }
    out.extend_from_slice(b"\n]}");
    out
}
