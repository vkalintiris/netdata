// SPDX-License-Identifier: GPL-3.0-or-later
//! Rows as text: CSV and its relatives, and one value per row. C: `rrdr2csv()`, `rrdr2ssv()`.

use nd_http::html_escape;
use nd_text::json::escape_into;
use nd_text::number::{print_f64, print_i64};

use super::result::{AnswerOptions as _, Options, Table};
use super::rows::{local_date, push_value, row_order};
use crate::Watch;
use crate::names::Format;

struct Style {
    start: &'static str,
    separator: &'static str,
    end: &'static str,
    /// Between rows, not after the header.
    between: &'static str,
    before: &'static str,
    after: &'static str,
}

const fn plain(separator: &'static str, end: &'static str) -> Style {
    Style {
        start: "",
        separator,
        end,
        between: "",
        before: "",
        after: "",
    }
}

fn style(format: Format, wrapped: bool) -> Style {
    // files for spreadsheets have the line ends of Windows, strings in JSON do not
    let end = if wrapped { "\n" } else { "\r\n" };
    match format {
        Format::Tsv => plain("\t", end),
        Format::Markdown => plain("|", end),
        Format::Html => Style {
            start: "<tr><td>",
            separator: "</td><td>",
            end: "</td></tr>\n",
            between: "",
            before: "<html>\n<center>\n<table border=\"0\" cellpadding=\"5\" cellspacing=\"5\">\n",
            after: "</table>\n</center>\n</html>\n",
        },
        Format::CsvJsonArray => Style {
            start: "[",
            separator: ",",
            end: "]",
            between: ",\n",
            before: "[\n",
            after: "\n]",
        },
        _ => plain(",", end),
    }
}

/// CSV, TSV, Markdown, HTML and the array of arrays. `wrapped` is for a member of a JSON answer.
pub(super) fn csv(table: &Table, format: Format, wrapped: bool, watch: &Watch<'_>) -> Vec<u8> {
    let options = table.options;
    let json = format == Format::CsvJsonArray;
    let style = style(format, wrapped);
    let quote: &[u8] = if json || options.contains(Options::LABEL_QUOTES) {
        b"\""
    } else {
        b""
    };
    let columns: Vec<usize> = table.exposed().collect();

    let mut out = style.before.as_bytes().to_vec();
    if !columns.is_empty() {
        let mut header = |cells: &mut dyn Iterator<Item = &str>| {
            out.extend_from_slice(style.start.as_bytes());
            for (i, name) in cells.enumerate() {
                if i > 0 {
                    out.extend_from_slice(style.separator.as_bytes());
                }
                out.extend_from_slice(quote);
                match format {
                    Format::CsvJsonArray => escape_into(&mut out, name),
                    Format::Html => out.extend_from_slice(html_escape(name).as_bytes()),
                    _ => out.extend_from_slice(name.as_bytes()),
                }
                out.extend_from_slice(quote);
            }
            out.extend_from_slice(style.end.as_bytes());
        };
        let names = columns.iter().filter_map(|&c| table.columns.get(c));
        header(&mut std::iter::once("time").chain(names.map(|c| c.name.as_str())));
        if format == Format::Markdown {
            header(&mut std::iter::repeat_n(":---:", columns.len() + 1));
        }
        for row in row_order(table) {
            if !watch.more(out.len()) {
                break;
            }
            let time = table.time(row);
            out.extend_from_slice(style.between.as_bytes());
            out.extend_from_slice(style.start.as_bytes());
            // JSON has no dates
            if json || options.intersects(Options::SECONDS | Options::MILLISECONDS) {
                print_i64(&mut out, time);
                if options.contains(Options::MILLISECONDS) {
                    out.extend_from_slice(b"000");
                }
            } else {
                out.extend_from_slice(local_date(time).as_bytes());
            }
            for &c in &columns {
                out.extend_from_slice(style.separator.as_bytes());
                push_value(&mut out, table, row, c);
            }
            out.extend_from_slice(style.end.as_bytes());
        }
    }
    out.extend_from_slice(style.after.as_bytes());
    out
}

/// One value per row, and the smallest and largest of them.
pub(super) fn ssv(table: &Table, separator: u8, watch: &Watch<'_>) -> (Vec<u8>, f64, f64) {
    let mut out = Vec::new();
    let (mut min, mut max) = (f64::NAN, f64::NAN);
    for (i, row) in row_order(table).enumerate() {
        if !watch.more(out.len()) {
            break;
        }
        let one = table.reduce(row, table.options);
        min = min.min(one.value);
        max = max.max(one.value);
        if i > 0 {
            out.push(separator);
        }
        // NaN is written as null
        print_f64(&mut out, one.value);
    }
    (out, min, max)
}
