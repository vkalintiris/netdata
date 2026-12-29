// SPDX-License-Identifier: GPL-3.0-or-later
//! The `result` of `json2`: `[time, [value, anomaly rate, annotations, ..], ..]`. C: `rrdr2json_v2()`.

use nd_text::JsonWriter;

use super::result::{Aggregation, AnswerOptions as _, GroupBy, Options, Pass, Table, ValueFlags};
use super::rows::row_order;
use super::wrap2::keys;
use crate::Watch;

const INFO: &str = "The 'result' section contains the actual time-series data points.
Each point of each dimension is represented as an array of 3 values:
  a) the value itself, aggregated as requested
  b) the point anomaly rate percentage (% of anomalous samples vs total samples)
  c) the point annotations, a combined bitmap of 1+2+4, where:
     1 = empty data, value should be ignored
     2 = counter has been reset or overflown, value may not be accurate
     4 = partial data, at least one of the sources aggregated had gaps at that time
Summarized data across the entire time-frame is provided at the 'view' section.";

/// The last pass makes a percentage. An answer to the older `percentage-of-instance` does not carry its hidden totals.
fn ends_in_percentage(passes: &[Pass; 2]) -> bool {
    passes
        .iter()
        .take_while(|p| !p.by.is_empty())
        .try_fold(false, |_, p| {
            (!p.by.contains(GroupBy::PERCENTAGE_OF_INSTANCE))
                .then_some(p.aggregation == Aggregation::Percentage)
        })
        .unwrap_or(false)
}

pub(super) fn write(json: &mut JsonWriter, table: &Table, watch: &Watch<'_>) {
    let options = table.options;
    let keys = keys(options);
    // Cloud merges raw answers of many agents, so it needs to know what is behind each value
    let grouped = table.group_by.as_deref();
    let send_count = options.contains(Options::RAW) && grouped.is_some();
    let send_hidden = send_count && table.has_hidden() && grouped.is_some_and(ends_in_percentage);

    json.member_add_object("result");
    if options.contains(Options::MCP_INFO) {
        json.member_add_string("info", INFO);
    }
    let columns: Vec<usize> = table.exposed().collect();
    json.member_add_array("labels");
    json.add_array_item_string("time");
    for column in columns.iter().filter_map(|&c| table.columns.get(c)) {
        json.add_array_item_string(&column.id);
    }
    json.array_close();

    json.member_add_object(keys.point_schema);
    let schema = [
        ("value", true),
        (keys.anomaly_rate, true),
        (keys.point_annotations, true),
        ("count", send_count),
        ("hidden", send_hidden),
    ];
    for (i, (name, _)) in schema.into_iter().filter(|(_, there)| *there).enumerate() {
        json.member_add_uint64(name, i as u64);
    }
    json.object_close();

    json.member_add_array("data");
    if !columns.is_empty() {
        for row in row_order(table) {
            if !watch.more(json.as_bytes().len()) {
                break;
            }
            json.add_array_item_array();
            let time = table.time(row);
            if options.contains(Options::MILLISECONDS) {
                json.add_array_item_time_ms(time);
            } else {
                json.add_array_item_time_t_formatted(time, options.contains(Options::RFC3339));
            }
            for &c in &columns {
                let flags = table.flags(row, c);
                json.add_array_item_array();
                json.add_array_item_double(if !flags.contains(ValueFlags::EMPTY) {
                    table.value(row, c)
                } else if options.contains(Options::NULL2ZERO) {
                    0.0
                } else {
                    f64::NAN
                });
                json.add_array_item_double(table.anomaly_rate(row, c));
                json.add_array_item_uint64(flags.bits().into());
                if send_count {
                    json.add_array_item_uint64(table.count(row, c).into());
                }
                if send_hidden {
                    json.add_array_item_double(table.hidden(row, c).unwrap_or(f64::NAN));
                }
                json.array_close();
            }
            json.array_close();
        }
    }
    json.array_close();
    json.object_close();
}
