// SPDX-License-Identifier: GPL-3.0-or-later
//! What surrounds a v2 or v3 answer. C: `jsonwrap-v2.c`, `jsonwrap-objects-tree.c`.

use nd_base::Seconds;
use nd_text::json_keys::{JsonKeys, LONG, SHORT};
use nd_text::{JsonOptions, JsonWriter};

use super::answer::{Answer, MetricInfo, Timings, Versions};
use super::result::{AnswerOptions as _, Column, DimFlags, Options, Stats, Table};
use super::summary::{self, Parts};
use crate::host::Host;
use crate::names::options_names;

const INFO_DB: &str = "The database section provides metadata about the underlying data storage, \
    including retention periods and update frequencies, and data availability \
    across different storage tiers.";
const INFO_VIEW: &str = "The view section provides summarized data for the visible time window. \
    For each dimension returned, it contains the minimum, maximum, and average values, \
    the anomaly rate (% of anomalous samples vs total samples) and contribution percentages, \
    across all points.";

pub(super) fn keys(options: Options) -> &'static JsonKeys {
    if options.contains(Options::LONG_JSON_KEYS) {
        &LONG
    } else {
        &SHORT
    }
}

pub(crate) fn writer(options: Options) -> JsonWriter {
    let (key, value) = if options.contains(Options::GOOGLE_JSON) {
        ("", "'")
    } else {
        ("\"", "\"")
    };
    let format = JsonOptions {
        minify: options.contains(Options::MINIFY),
        ..JsonOptions::default()
    };
    JsonWriter::with(Vec::new(), key, value, 0, true, format)
}

pub(crate) fn options_member(json: &mut JsonWriter, options: Options) {
    json.member_add_array("options");
    for name in options_names(options) {
        json.add_array_item_string(name);
    }
    json.array_close();
}

fn columns(table: &Table) -> impl Iterator<Item = &Column> {
    table.exposed().filter_map(|c| table.columns.get(c))
}

fn strings<S: AsRef<[u8]>>(json: &mut JsonWriter, key: &str, values: impl Iterator<Item = S>) {
    json.member_add_array(key);
    for value in values {
        json.add_array_item_string(value);
    }
    json.array_close();
}

fn integers(json: &mut JsonWriter, key: &str, values: impl Iterator<Item = u64>) {
    json.member_add_array(key);
    for value in values {
        json.add_array_item_uint64(value);
    }
    json.array_close();
}

fn doubles(json: &mut JsonWriter, key: &str, values: impl Iterator<Item = f64>) {
    json.member_add_array(key);
    for value in values {
        json.add_array_item_double(value);
    }
    json.array_close();
}

pub(super) fn ids(json: &mut JsonWriter, key: &str, table: &Table) {
    strings(json, key, columns(table).map(|c| &c.id));
}

pub(super) fn names(json: &mut JsonWriter, key: &str, table: &Table) {
    strings(json, key, columns(table).map(|c| &c.name));
}

/// One text when all agree, else the list of them.
fn units<'a>(json: &mut JsonWriter, values: impl Iterator<Item = &'a str>) {
    let mut all: Vec<&str> = Vec::new();
    for value in values {
        if !all.contains(&value) {
            all.push(value);
        }
    }
    match all.as_slice() {
        [] => {}
        [one] => json.member_add_string("units", one),
        many => strings(json, "units", many.iter()),
    }
}

/// Statistics of the columns, as one array per figure. `anomaly_rate` is in percent.
fn column_stats(
    json: &mut JsonWriter,
    table: &Table,
    stats: fn(&Column) -> &Stats,
    anomaly_rate: fn(&Column) -> f64,
) {
    let keys = keys(table.options);
    let all = || columns(table).map(stats);
    json.member_add_object(keys.statistics);
    doubles(json, "min", all().map(|s| s.min));
    doubles(json, "max", all().map(|s| s.max));
    if table.options.contains(Options::RAW) {
        doubles(json, "sum", all().map(|s| s.sum));
        integers(json, keys.count, all().map(|s| s.count));
        let anomalous = |c: &Column| (anomaly_rate(c) / 100.0 * stats(c).count as f64) as u64;
        integers(json, keys.anomaly_count, columns(table).map(anomalous));
    } else {
        let sum: f64 = all().map(|s| s.sum.abs()).sum();
        doubles(json, "avg", all().map(Stats::average));
        doubles(json, keys.anomaly_rate, columns(table).map(anomaly_rate));
        let share = |s: &Stats| {
            if sum > 0.0 {
                s.sum.abs() * 100.0 / sum
            } else {
                0.0
            }
        };
        doubles(json, keys.contribution, all().map(share));
    }
    json.object_close();
}

pub(super) fn begin(json: &mut JsonWriter, answer: &Answer<'_>) {
    let table = answer.table;
    let options = table.options;
    json.member_add_uint64(
        "api",
        match answer.request.version {
            nd_http::route::ApiVersion::V3 => 3,
            _ => 2,
        },
    );
    if options.contains(Options::DEBUG) {
        json.member_add_string("id", answer.id());
        request_echo(json, answer);
    }
    let minimal = options.contains(Options::MINIMAL_STATS);
    if !minimal {
        versions_member(json, &answer.versions);
    }
    summary::write(json, table, answer.request.cardinality_limit);
    if options.contains(Options::DETAILS) {
        detailed(json, answer);
    }
    if !minimal {
        // charts have no functions of their own any more
        strings(json, "functions", std::iter::empty::<&str>());
    }
}

/// `versions` of the data that dashboards and Cloud keep.
pub(crate) fn versions_member(json: &mut JsonWriter, v: &Versions) {
    json.member_add_object("versions");
    for (key, version) in [
        ("routing_hard_hash", 1),
        ("nodes_hard_hash", v.nodes_hard_hash),
        ("contexts_hard_hash", v.contexts_hard_hash),
        ("contexts_soft_hash", v.contexts_soft_hash),
        ("alerts_hard_hash", v.alerts_hard_hash),
        ("alerts_soft_hash", v.alerts_soft_hash),
    ] {
        json.member_add_uint64(key, version);
    }
    json.object_close();
}

/// `agents`: who answered, and how long it took.
pub(crate) fn agents_member(
    json: &mut JsonWriter,
    agent: &Host,
    now: Seconds,
    rfc3339: bool,
    timings: &Timings,
) {
    json.member_add_array("agents");
    json.add_array_item_object();
    json.member_add_string("mg", agent.machine_guid.to_string());
    json.member_add_uuid("nd", agent.node_id.as_ref().map(|id| id.as_bytes()));
    json.member_add_string("nm", &agent.hostname);
    json.member_add_time_t_formatted("now", now, rfc3339);
    json.member_add_uint64("ai", 0);
    super::wrap1::timings(json, timings);
    json.object_close();
    json.array_close();
}

/// The request as it was understood.
fn request_echo(json: &mut JsonWriter, answer: &Answer<'_>) {
    let r = answer.request;
    let rfc3339 = r.options.contains(Options::RFC3339);
    json.member_add_object("request");
    json.member_add_string("format", r.format.name());
    options_member(json, r.options);
    json.member_add_object("scope");
    json.member_add_string_opt("scope_nodes", r.scope.nodes.as_deref());
    json.member_add_string_opt("scope_contexts", r.scope.contexts.as_deref());
    json.object_close();

    json.member_add_object("selectors");
    json.member_add_string_opt("nodes", r.select.nodes.as_deref());
    json.member_add_string_opt("contexts", r.select.contexts.as_deref());
    json.member_add_string_opt("instances", r.select.instances.as_deref());
    json.member_add_string_opt("dimensions", r.select.dimensions.as_deref());
    json.member_add_string_opt("labels", r.select.labels.as_deref());
    json.member_add_string_opt("alerts", r.alerts.as_deref());
    json.object_close();

    json.member_add_object("window");
    json.member_add_time_t_formatted("after", r.window.after, rfc3339);
    json.member_add_time_t_formatted("before", r.window.before, rfc3339);
    json.member_add_uint64("points", r.window.points as u64);
    match r.tier {
        Some(tier) => json.member_add_uint64("tier", tier as u64),
        None => json.member_add_null("tier"),
    }
    json.object_close();

    json.member_add_object("aggregations");
    json.member_add_object("time");
    json.member_add_string("time_group", r.time_group.name());
    let options = Some(&r.time_group_options).filter(|o| !o.is_empty());
    json.member_add_string_opt("time_group_options", options);
    if r.resampling > 0 {
        json.member_add_time_t("time_resampling", r.resampling);
    } else {
        json.member_add_null("time_resampling");
    }
    json.object_close();
    json.member_add_array("metrics");
    for pass in r.group_by.iter().flatten().take_while(|p| !p.by.is_empty()) {
        json.add_array_item_object();
        strings(json, "group_by", pass.by.names());
        strings(json, "group_by_label", pass.labels.iter());
        json.member_add_string("aggregation", pass.aggregation.name());
        json.object_close();
    }
    json.array_close();
    json.object_close();
    json.member_add_uint64("timeout", r.timeout_ms);
    json.object_close();
}

/// Closes and opens the levels of a tree when the key of a level changes.
struct Levels<const N: usize> {
    open: [Option<String>; N],
}

impl<const N: usize> Levels<N> {
    /// Whether the object of `level` must be opened for `key`. What was open from there on is closed.
    fn enter(&mut self, json: &mut JsonWriter, level: usize, key: &str) -> bool {
        if self.open[level].as_deref() == Some(key) {
            return false;
        }
        self.close(json, level);
        self.open[level] = Some(key.to_string());
        true
    }

    fn close(&mut self, json: &mut JsonWriter, level: usize) {
        for open in self.open[level..].iter_mut().rev() {
            if open.take().is_some() {
                // the object of the key and the one of its children
                json.object_close();
                json.object_close();
            }
        }
    }
}

/// `detailed`: nodes, their contexts, instances and dimensions, as a tree. The metrics come in the order of the tree.
fn detailed(json: &mut JsonWriter, answer: &Answer<'_>) {
    let table = answer.table;
    let parts = Parts::new(table);
    let keys = parts.keys;
    let rfc3339 = table.options.contains(Options::RFC3339);
    let unqueried = table.options.contains(Options::ALL_DIMENSIONS);

    json.member_add_object("detailed");
    json.member_add_object("nodes");
    let mut levels = Levels::<3> {
        open: [None, None, None],
    };
    for report in &table.metrics {
        if !answer.watch.more(json.as_bytes().len()) {
            break;
        }
        let queried = report.flags.contains(DimFlags::QUERIED);
        if !queried && !unqueried {
            continue;
        }
        let Some(metric) = answer.metrics.get(report.input) else {
            continue;
        };
        let instance = &metric.instance;
        let node = &instance.node;
        if levels.enter(json, 0, &node.machine_guid) {
            json.member_add_object(&node.machine_guid);
            if let Some(id) = node.node_id {
                json.member_add_uuid(keys.node_id, Some(id.as_bytes()));
            }
            let index = table
                .summary
                .nodes
                .iter()
                .position(|n| n.node.machine_guid == node.machine_guid);
            json.member_add_uint64(keys.node_index, index.unwrap_or(0) as u64);
            json.member_add_string(keys.hostname, &node.hostname);
            json.member_add_object("contexts");
        }
        if levels.enter(json, 1, &instance.context.id) {
            json.member_add_object(&instance.context.id);
            json.member_add_object("instances");
        }
        if levels.enter(json, 2, &instance.id) {
            json.member_add_object(&instance.id);
            instance_members(json, keys, metric);
            json.member_add_object("dimensions");
        }

        json.member_add_object(&*metric.id);
        json.member_add_string(keys.name, &*metric.name);
        json.member_add_uint64(keys.queried, queried.into());
        json.member_add_time_t_formatted(keys.first_entry, metric.first, rfc3339);
        let last = if metric.last == 0 {
            answer.now
        } else {
            metric.last
        };
        json.member_add_time_t_formatted(keys.last_entry, last, rfc3339);
        // a dimension that is only part of a total is shown as nothing
        let column = report
            .column
            .filter(|_| !report.flags.contains(DimFlags::HIDDEN));
        if let Some(column) = column.and_then(|c| table.columns.get(c)) {
            json.member_add_string("as", &column.name);
        }
        parts.stats(json, &report.stats);
        json.object_close();
    }
    levels.close(json, 0);
    json.object_close();
    json.object_close();
}

fn instance_members(json: &mut JsonWriter, keys: &JsonKeys, metric: &MetricInfo) {
    let instance = &metric.instance;
    json.member_add_string(keys.name, &instance.name);
    json.member_add_time_t(keys.update_every, instance.update_every.into());
    json.member_add_object("labels");
    for (name, value) in &instance.labels {
        json.member_add_string(name, value);
    }
    json.object_close();
    if metric.alerts.is_empty() {
        return;
    }
    json.member_add_object("alerts");
    for alert in metric.alerts.iter() {
        json.member_add_object(&alert.name);
        json.member_add_string(keys.status, alert.status);
        json.member_add_double(keys.value, alert.value);
        json.member_add_string(keys.units, &alert.units);
        json.object_close();
    }
    json.object_close();
}

pub(super) fn end(json: &mut JsonWriter, answer: &Answer<'_>, min: f64, max: f64) {
    let table = answer.table;
    let options = table.options;
    let rfc3339 = options.contains(Options::RFC3339);

    json.member_add_object("db");
    if options.contains(Options::MCP_INFO) {
        json.member_add_string("info", INFO_DB);
    }
    let db = &table.db;
    json.member_add_uint64("tiers", db.tier_count as u64);
    json.member_add_time_t("update_every", db.update_every);
    json.member_add_time_t_formatted("first_entry", db.first, rfc3339);
    json.member_add_time_t_formatted("last_entry", db.last, rfc3339);
    let of_contexts = || {
        let contexts = table.summary.contexts.iter();
        contexts.map(|c| c.context.units.as_str())
    };
    units(json, of_contexts());
    json.member_add_object("dimensions");
    ids(json, "ids", table);
    // a query that found nothing has names of dimensions, none, and no figures of them
    if !table.columns.is_empty() {
        strings(json, "units", columns(table).map(|c| &c.source_units));
        column_stats(json, table, |c| &c.stored, |c| c.stored.anomaly_rate());
    }
    json.object_close();
    json.member_add_array("per_tier");
    for (i, tier) in db.tiers.iter().take(db.tier_count).enumerate() {
        json.add_array_item_object();
        json.member_add_uint64("tier", i as u64);
        json.member_add_uint64("queries", tier.queries);
        json.member_add_uint64("points", tier.points);
        json.member_add_time_t("update_every", tier.update_every);
        json.member_add_time_t_formatted("first_entry", tier.first, rfc3339);
        json.member_add_time_t_formatted("last_entry", tier.last, rfc3339);
        json.object_close();
    }
    json.array_close();
    json.object_close();

    json.member_add_object("view");
    view(json, answer);
    json.member_add_double("min", min);
    json.member_add_double("max", max);
    json.object_close();

    if !options.contains(Options::MINIMAL_STATS) {
        let total_ms = answer.timings.received.elapsed().as_secs_f64() * 1000.0;
        agents_member(json, answer.agent, answer.now, rfc3339, &answer.timings);

        json.member_add_object("timings");
        json.member_add_double("routing_ms", 0.0);
        json.member_add_double("node_max_ms", 0.0);
        json.member_add_double("total_ms", total_ms);
        json.object_close();
    }
}

fn view(json: &mut JsonWriter, answer: &Answer<'_>) {
    let table = answer.table;
    let options = table.options;
    let rfc3339 = options.contains(Options::RFC3339);
    if options.contains(Options::MCP_INFO) {
        json.member_add_string("info", INFO_VIEW);
    }
    match table.summary.contexts.as_slice() {
        [] => {}
        [one] => json.member_add_string("title", &one.context.title),
        many => {
            let ids: Vec<_> = many.iter().map(|c| c.context.id.as_str()).collect();
            json.member_add_string("title", format!("Chart for contexts: {}", ids.join(", ")));
        }
    }
    json.member_add_time_t("update_every", table.window.update_every);
    json.member_add_time_t_formatted("after", table.window.after, rfc3339);
    json.member_add_time_t_formatted("before", table.window.before, rfc3339);
    if options.contains(Options::DEBUG) {
        json.member_add_string("format", answer.request.format.name());
        options_member(json, options);
        json.member_add_string("time_group", answer.request.time_group.name());
    }
    if options.intersects(Options::DEBUG | Options::RAW) {
        let t = &table.trimming;
        json.member_add_object("partial_data_trimming");
        json.member_add_time_t("max_update_every", t.max_update_every);
        json.member_add_time_t_formatted("expected_after", t.expected_after, rfc3339);
        json.member_add_time_t_formatted("trimmed_after", t.trimmed_after, rfc3339);
        json.object_close();
    }
    if let Some(cardinality) = &table.cardinality {
        // whoever merges answers proves with the cut that a merged top is exact
        json.member_add_object("cardinality");
        json.member_add_uint64("folded", cardinality.folded as u64);
        json.member_add_double("cut", cardinality.cut);
        json.object_close();
    }
    if options.contains(Options::RAW) {
        json.member_add_uint64("points", table.rows as u64);
    }
    if columns(table).next().is_some() {
        units(json, columns(table).map(|c| c.units.as_str()));
    } else if let Some(replaced) = table.replaced_units {
        units(json, std::iter::once(replaced));
    } else {
        let contexts = table.summary.contexts.iter();
        units(json, contexts.map(|c| c.context.units.as_str()));
    }
    if let Some(chart_type) = answer.chart_type {
        json.member_add_string("chart_type", chart_type.name());
    }

    json.member_add_object("dimensions");
    strings(json, "grouped_by", grouped_by(table).into_iter());
    ids(json, "ids", table);
    names(json, "names", table);
    if !table.columns.is_empty() {
        strings(json, "units", columns(table).map(|c| &c.units));
        integers(
            json,
            "priorities",
            columns(table).map(|c| c.priority.into()),
        );
        integers(
            json,
            "aggregated",
            columns(table).map(|c| c.contributors.into()),
        );
        column_stats(json, table, |c| &c.view, Column::view_anomaly_rate);
    }
    if options.contains(Options::GROUP_BY_LABELS) && !table.columns.is_empty() {
        json.member_add_object("labels");
        for key in &table.label_keys {
            json.member_add_array(key);
            for column in columns(table) {
                match column.labels.iter().find(|(name, _)| name == key) {
                    Some((_, values)) => {
                        json.add_array_item_array();
                        for value in values {
                            json.add_array_item_string(value);
                        }
                        json.array_close();
                    }
                    None => json.add_array_item_null(),
                }
            }
            json.array_close();
        }
        json.object_close();
    }
    json.object_close();
}

/// The keys of the last pass.
fn grouped_by(table: &Table) -> Vec<String> {
    let passes = table.group_by.iter().flat_map(|p| p.iter());
    let Some(pass) = passes.take_while(|p| !p.by.is_empty()).last() else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for name in pass.by.names() {
        if name == "label" {
            keys.extend(pass.labels.iter().map(|label| format!("label:{label}")));
        } else {
            keys.push(name.to_string());
        }
    }
    keys
}
