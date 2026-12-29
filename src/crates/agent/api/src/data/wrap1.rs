// SPDX-License-Identifier: GPL-3.0-or-later
//! What `jsonwrap` puts around a v1 answer. C: `jsonwrap-v1.c`.

use std::collections::HashSet;
use std::time::Instant;

use nd_text::JsonWriter;

use super::answer::{Answer, MetricInfo, Timings};
use super::result::{AnswerOptions as _, Options, ValueFlags};
use super::wrap2::{ids, names, options_member};
use crate::names::words;

pub(super) fn begin(json: &mut JsonWriter, answer: &Answer<'_>) {
    let (request, table) = (answer.request, answer.table);
    let options = table.options;
    let rfc3339 = options.contains(Options::RFC3339);
    let columns: Vec<usize> = table.exposed().collect();
    // the metric behind a column; the folded rest has none
    let metric =
        |c: usize| -> Option<&MetricInfo> { answer.metrics.get(table.columns.get(c)?.source?) };

    let id = answer.id();
    json.member_add_uint64("api", 1);
    json.member_add_string("id", &id);
    json.member_add_string("name", &id);
    json.member_add_time_t("view_update_every", table.window.update_every);
    json.member_add_time_t("update_every", table.db.update_every);
    json.member_add_time_t_formatted("first_entry", table.db.first, rfc3339);
    json.member_add_time_t_formatted("last_entry", table.db.last, rfc3339);
    json.member_add_time_t_formatted("after", table.window.after, rfc3339);
    json.member_add_time_t_formatted("before", table.window.before, rfc3339);
    json.member_add_string("group", request.time_group.name());
    options_member(json, options);
    names(json, "dimension_names", table);
    ids(json, "dimension_ids", table);

    if options.contains(Options::ALL_DIMENSIONS) {
        full_lists(json, answer);
    }
    // charts have no functions of their own any more
    json.member_add_array("functions");
    json.array_close();

    if answer.chart.is_none() {
        json.member_add_array("chart_ids");
        for &c in &columns {
            json.add_array_item_string_opt(metric(c).map(|m| m.instance.id.as_str()));
        }
        json.array_close();
    }
    if let Some(keys) = &request.chart_label_key {
        json.member_add_object("chart_labels");
        for key in words(keys) {
            json.member_add_array(key);
            for &c in &columns {
                let label =
                    metric(c).and_then(|m| m.instance.labels.iter().find(|(name, _)| name == key));
                match label {
                    Some((_, value)) => json.add_array_item_string(value),
                    None => json.add_array_item_null(),
                }
            }
            json.array_close();
        }
        json.object_close();
    }

    json.member_add_array("latest_values");
    for &c in &columns {
        let latest = metric(c).and_then(|m| m.last_value);
        json.add_array_item_double(latest.unwrap_or(f64::NAN));
    }
    json.array_close();
    json.member_add_array("view_latest_values");
    let newest = table.rows.checked_sub(1);
    for &c in &columns {
        let value = newest
            .filter(|&row| !table.flags(row, c).contains(ValueFlags::EMPTY))
            .map(|row| table.value(row, c));
        let null = if options.contains(Options::NULL2ZERO) {
            0.0
        } else {
            f64::NAN
        };
        json.add_array_item_double(value.unwrap_or(null));
    }
    json.array_close();

    let rows = if columns.is_empty() { 0 } else { table.rows };
    json.member_add_uint64("dimensions", columns.len() as u64);
    json.member_add_uint64("points", rows as u64);
    json.member_add_string("format", request.format.name());
    json.member_add_array("db_points_per_tier");
    for tier in table.db.tiers.iter().take(table.db.tier_count) {
        json.add_array_item_uint64(tier.points);
    }
    json.array_close();
}

/// Everything the request could have selected, as pairs of id and name.
fn full_lists(json: &mut JsonWriter, answer: &Answer<'_>) {
    fn pair(json: &mut JsonWriter, seen: &mut HashSet<(String, String)>, a: &str, b: &str) {
        if seen.insert((a.to_string(), b.to_string())) {
            json.add_array_item_array();
            json.add_array_item_string(a);
            json.add_array_item_string(b);
            json.array_close();
        }
    }
    let summary = &answer.table.summary;

    json.member_add_array("full_chart_list");
    let mut seen = HashSet::new();
    for i in &summary.instances {
        pair(json, &mut seen, &i.instance.id, &i.instance.name);
    }
    json.array_close();

    json.member_add_array("full_dimension_list");
    seen.clear();
    for m in answer.metrics {
        pair(json, &mut seen, &m.id, &m.name);
    }
    json.array_close();

    json.member_add_array("full_chart_labels");
    seen.clear();
    for label in &summary.labels {
        for value in &label.values {
            pair(json, &mut seen, &label.key, &value.value);
        }
    }
    json.array_close();
}

pub(super) fn end(json: &mut JsonWriter, answer: &Answer<'_>, min: f64, max: f64) {
    json.member_add_double("min", min);
    json.member_add_double("max", max);
    timings(json, &answer.timings);
}

/// `timings` of the agent.
pub(super) fn timings(json: &mut JsonWriter, t: &Timings) {
    let finished = Instant::now();
    let ms = |from: Instant, to: Instant| to.saturating_duration_since(from).as_secs_f64() * 1000.0;
    json.member_add_object("timings");
    json.member_add_double("prep_ms", ms(t.received, t.prepared));
    json.member_add_double("query_ms", ms(t.prepared, t.executed));
    json.member_add_double("output_ms", ms(t.executed, finished));
    json.member_add_double("total_ms", ms(t.received, finished));
    json.member_add_double("cloud_ms", ms(t.received, finished));
    json.object_close();
}
