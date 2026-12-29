// SPDX-License-Identifier: GPL-3.0-or-later
//! The answer of v2 and v3: a row for each dimension, instance, context and node with dictionaries of their names, or a
//! row for each group.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_base::Seconds;
use nd_query::{Context, MetricInput, Node, Stats};
use nd_text::JsonWriter;
use nd_text::json_keys::SHORT;
use nd_weights::{Aggregate, Weight};

use super::{Scored, result_limit, statistics, tiers, times};
use crate::data::{
    AnswerOptions as _, Options, Timings, Versions, agents_member, options_member, versions_member,
    writer,
};
use crate::host::Host;

const POINT: [&str; 5] = ["min", "avg", "max", "sum", "count"];

pub(super) fn write(
    scored: &Scored<'_>,
    versions: &Versions,
    agent: &Host,
    now: Seconds,
    received: Instant,
) -> Vec<u8> {
    let options = scored.weights.options;
    let grouped = !scored.request.group_by.is_empty();
    let executed = Instant::now();
    let mut json = writer(options);
    json.member_add_uint64("api", 2);
    request(&mut json, scored);
    view(&mut json, scored, grouped);
    json.member_add_object("db");
    statistics(&mut json, scored.weights, tiers(scored.metrics));
    json.object_close();
    versions_member(&mut json, versions);
    schema(
        &mut json,
        scored.weights.windows.baseline.is_some(),
        grouped,
    );
    let (returned, total, correlated) = if grouped {
        groups(&mut json, scored)
    } else {
        let all = scored.weights.results.len();
        (rows(&mut json, scored), all, all)
    };
    let timings = Timings {
        received,
        prepared: executed,
        executed,
    };
    let rfc3339 = options.contains(Options::RFC3339);
    agents_member(&mut json, agent, now, rfc3339, &timings);
    json.member_add_uint64("correlated_dimensions", correlated as u64);
    json.member_add_uint64("total_dimensions_count", scored.weights.examined as u64);
    let unit = if grouped { "groups" } else { "dimensions" };
    result_limit(&mut json, scored.weights.limit, total, returned, unit);
    json.finalize()
}

/// The request as it was understood.
fn request(json: &mut JsonWriter, scored: &Scored<'_>) {
    let (request, weights) = (scored.request, scored.weights);
    let options = weights.options;
    let rfc3339 = options.contains(Options::RFC3339);
    let windows = weights.windows;
    let or_all = |json: &mut JsonWriter, key: &str, value: &Option<String>| {
        json.member_add_string(key, value.as_deref().unwrap_or("*"));
    };
    json.member_add_object("request");
    json.member_add_string("method", weights.method.name());
    options_member(json, options);
    let (scope, select) = (&request.scope, &request.select);
    json.member_add_object("scope");
    or_all(json, "scope_nodes", &scope.nodes);
    or_all(json, "scope_contexts", &scope.contexts);
    or_all(json, "scope_instances", &scope.instances);
    or_all(json, "scope_labels", &scope.labels);
    json.object_close();
    json.member_add_object("selectors");
    or_all(json, "nodes", &select.nodes);
    or_all(json, "contexts", &select.contexts);
    or_all(json, "instances", &select.instances);
    or_all(json, "dimensions", &select.dimensions);
    or_all(json, "labels", &select.labels);
    or_all(json, "alerts", &request.alerts);
    json.object_close();

    json.member_add_object("window");
    let highlight = windows.highlight;
    times(
        json,
        ["after", "before"],
        highlight.after,
        highlight.before,
        rfc3339,
    );
    json.member_add_uint64("points", windows.points as u64);
    match request.query.tier {
        Some(tier) => json.member_add_uint64("tier", tier as u64),
        None => json.member_add_null("tier"),
    }
    json.object_close();
    if let Some(baseline) = windows.baseline {
        json.member_add_object("baseline");
        times(
            json,
            ["baseline_after", "baseline_before"],
            baseline.span.after,
            baseline.span.before,
            rfc3339,
        );
        json.object_close();
    }

    json.member_add_object("aggregations");
    json.member_add_object("time");
    json.member_add_string("time_group", request.query.grouping.name());
    match &request.time_group_options {
        Some(text) => json.member_add_string("time_group_options", text),
        None => json.member_add_null("time_group_options"),
    }
    json.object_close();
    json.member_add_array("metrics");
    json.add_array_item_object();
    json.member_add_array("group_by");
    let names = request.group_by.names();
    if request.group_by.is_empty() {
        json.add_array_item_string("none");
    }
    for name in names {
        json.add_array_item_string(name);
    }
    json.array_close();
    json.member_add_string("aggregation", request.aggregation.name());
    json.object_close();
    json.array_close();
    json.object_close();

    // the time the query may take, as the engine reads what was asked
    let timeout = match request.query.timeout_ms {
        0 => 5 * 60 * 1000,
        ms => ms.max(1000),
    };
    json.member_add_uint64("timeout", timeout.unsigned_abs());
    json.object_close();
}

/// What the rows are about.
fn view(json: &mut JsonWriter, scored: &Scored<'_>, grouped: bool) {
    let windows = scored.weights.windows;
    let rfc3339 = scored.weights.options.contains(Options::RFC3339);
    let window = |json: &mut JsonWriter, key: &str, after, before: Seconds, points: usize| {
        json.member_add_object(key);
        times(json, ["after", "before"], after, before, rfc3339);
        json.member_add_time_t("duration", before - after);
        json.member_add_uint64("points", points as u64);
        json.object_close();
    };
    json.member_add_object("view");
    json.member_add_string("format", if grouped { "grouped" } else { "full" });
    json.member_add_string("time_group", scored.request.query.grouping.name());
    let highlight = windows.highlight;
    window(
        json,
        "window",
        highlight.after,
        highlight.before,
        windows.points,
    );
    if let Some(baseline) = windows.baseline {
        let points = windows.points << baseline.shifts;
        window(
            json,
            "baseline",
            baseline.span.after,
            baseline.span.before,
            points,
        );
    }
    json.object_close();
}

/// What the items of a row mean.
fn schema(json: &mut JsonWriter, baseline: bool, grouped: bool) {
    let strings = |json: &mut JsonWriter, key: &str, values: &[&str]| {
        json.member_add_array(key);
        for value in values {
            json.add_array_item_string(value);
        }
        json.array_close();
    };
    let item = |json: &mut JsonWriter, name: &str, kind: &str| {
        json.add_array_item_object();
        json.member_add_string("name", name);
        json.member_add_string("type", kind);
    };
    json.member_add_object(if grouped { "v_schema" } else { "schema" });
    json.member_add_string("type", "array");
    json.member_add_array("items");
    if grouped {
        item(json, "weight", "array");
        strings(json, "labels", &POINT);
        json.object_close();
    } else {
        item(json, "row_type", "integer");
        strings(json, "value", &["dimension", "instance", "context", "node"]);
        json.object_close();
        for (name, dictionary) in [
            ("ni", "nodes"),
            ("ci", "contexts"),
            ("ii", "instances"),
            ("di", "dimensions"),
        ] {
            item(json, name, "integer");
            json.member_add_string("dictionary", dictionary);
            json.object_close();
        }
        item(json, "weight", "number");
        json.object_close();
    }
    let names = ["timeframe", "baseline timeframe"];
    for name in names.iter().take(1 + usize::from(baseline)) {
        item(json, name, "array");
        let labels: Vec<&str> = POINT.iter().copied().chain(["anomaly_count"]).collect();
        strings(json, "labels", &labels);
        json.member_add_object("calculations");
        json.member_add_string("anomaly rate", "anomaly_count * 100 / count");
        json.object_close();
        json.object_close();
    }
    json.array_close();
    json.object_close();
}

/// The totals of the stored points of a window.
fn point(json: &mut JsonWriter, stats: &Stats) {
    json.add_array_item_array();
    json.add_array_item_double(stats.min);
    json.add_array_item_double(stats.average());
    json.add_array_item_double(stats.max);
    json.add_array_item_double(stats.sum);
    json.add_array_item_uint64(stats.count);
    json.add_array_item_uint64(stats.anomaly_count);
    json.array_close();
}

/// Indexes in the order the keys were first seen.
struct Dictionary<K, V> {
    index: HashMap<K, usize>,
    entries: Vec<V>,
}

impl<K: Hash + Eq, V> Dictionary<K, V> {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            entries: Vec::new(),
        }
    }

    fn add(&mut self, key: K, entry: impl FnOnce() -> V) -> usize {
        *self.index.entry(key).or_insert_with(|| {
            self.entries.push(entry());
            self.entries.len() - 1
        })
    }
}

/// What the rows point into.
#[derive(Default)]
struct Dictionaries<'a> {
    nodes: Vec<(&'a Node, Duration)>,
    contexts: Dictionary<&'a str, &'a Context>,
    /// Keyed by id and name, as children may name one id in two ways.
    instances: Dictionary<(&'a str, &'a str), (&'a str, &'a str)>,
    dimensions: Dictionary<(&'a str, &'a str), (&'a str, &'a str)>,
}

impl<K: Hash + Eq, V> Default for Dictionary<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

/// The type of a row, which also says how many of the places after the node it has.
#[derive(Clone, Copy)]
enum Row {
    Dimension,
    Instance,
    Context,
    Node,
}

/// One row: its type, the places of what it is about, its weight and its windows.
fn row(
    json: &mut JsonWriter,
    kind: Row,
    places: [Option<usize>; 4],
    total: &Aggregate,
    baseline: bool,
) {
    let shown = match kind {
        Row::Dimension => 4,
        Row::Instance => 3,
        Row::Context => 2,
        Row::Node => 1,
    };
    json.add_array_item_array();
    json.add_array_item_uint64(kind as u64);
    for (i, place) in places.iter().enumerate() {
        match place {
            _ if i >= shown => json.add_array_item_null(),
            Some(place) => json.add_array_item_uint64(*place as u64),
            None => json.add_array_item_int64(-1),
        }
    }
    json.add_array_item_double(total.average());
    point(json, &total.highlighted);
    if baseline {
        point(json, &total.baseline);
    }
    json.array_close();
}

/// Splits where the metric of two neighbours differs in `key`.
fn runs<'r, 'a, K: PartialEq>(
    results: &'r [(&'a Weight, &'a MetricInput)],
    key: impl Fn(&'a MetricInput) -> K + 'r,
) -> impl Iterator<Item = &'r [(&'a Weight, &'a MetricInput)]> {
    results.chunk_by(move |a, b| key(a.1) == key(b.1))
}

fn total(results: &[(&Weight, &MetricInput)]) -> Aggregate {
    let mut all = Aggregate::default();
    results.iter().for_each(|(w, _)| all.add(w));
    all
}

/// The rows and their dictionaries. Returns how many dimensions were written.
fn rows(json: &mut JsonWriter, scored: &Scored<'_>) -> usize {
    let weights = scored.weights;
    let baseline = weights.windows.baseline.is_some();
    let results: Vec<(&Weight, &MetricInput)> = weights
        .results
        .iter()
        .filter_map(|w| Some((w, scored.metrics.get(w.metric)?)))
        .collect();
    let mut known = Dictionaries::default();
    let mut written = 0;
    json.member_add_array("result");
    // the selection gives the metrics of a node, a context and an instance next to each other
    for of_node in runs(&results, |m| m.instance.node.machine_guid.as_str()) {
        let Some((first, metric)) = of_node.first() else {
            continue;
        };
        let node = &*metric.instance.node;
        let ni = known.nodes.len();
        let spent = of_node.iter().map(|(w, _)| w.duration).sum();
        known.nodes.push((node, spent));
        for of_context in runs(of_node, |m| m.instance.context.id.as_str()) {
            let Some((first, metric)) = of_context.first() else {
                continue;
            };
            let context = &*metric.instance.context;
            let ci = first
                .context_selected
                .then(|| known.contexts.add(&context.id, || context));
            for of_instance in runs(of_context, |m| Arc::as_ptr(&m.instance)) {
                let Some((first, metric)) = of_instance.first() else {
                    continue;
                };
                let instance = &*metric.instance;
                let named = (instance.id.as_str(), instance.name.as_str());
                let ii = first
                    .instance_selected
                    .then(|| known.instances.add(named, || named));
                for (weight, metric) in of_instance.iter().filter(|(w, _)| w.selected) {
                    let named = (&*metric.id, &*metric.name);
                    let di = known.dimensions.add(named, || named);
                    let mut one = Aggregate::default();
                    one.add(weight);
                    let places = [Some(ni), ci, ii, Some(di)];
                    row(json, Row::Dimension, places, &one, baseline);
                    written += 1;
                }
                if ii.is_some() {
                    let places = [Some(ni), ci, ii, None];
                    row(json, Row::Instance, places, &total(of_instance), baseline);
                }
            }
            if ci.is_some() {
                let places = [Some(ni), ci, None, None];
                row(json, Row::Context, places, &total(of_context), baseline);
            }
        }
        if first.node_selected {
            let places = [Some(ni), None, None, None];
            row(json, Row::Node, places, &total(of_node), baseline);
        }
    }
    json.array_close();
    dictionaries(json, &known);
    written
}

fn dictionaries(json: &mut JsonWriter, known: &Dictionaries<'_>) {
    // C has no long keys here
    let keys = &SHORT;
    let named = |json: &mut JsonWriter, key: &str, index: &str, entries: &[(&str, &str)]| {
        json.member_add_array(key);
        for (i, (id, name)) in entries.iter().enumerate() {
            json.add_array_item_object();
            json.member_add_string("id", id);
            if id != name {
                json.member_add_string(keys.name, name);
            }
            json.member_add_uint64(index, i as u64);
            json.object_close();
        }
        json.array_close();
    };
    json.member_add_object("dictionaries");
    json.member_add_array("nodes");
    for (i, (node, spent)) in known.nodes.iter().enumerate() {
        json.add_array_item_object();
        json.member_add_string(keys.machine_guid, &node.machine_guid);
        if let Some(id) = node.node_id.filter(|id| !id.is_nil()) {
            json.member_add_uuid(keys.node_id, Some(id.as_bytes()));
        }
        json.member_add_string(keys.hostname, &node.hostname);
        json.member_add_uint64(keys.node_index, i as u64);
        json.member_add_object("st");
        json.member_add_uint64("ai", 0);
        json.member_add_uint64("code", 200);
        json.member_add_string("msg", "");
        json.member_add_double("ms", spent.as_secs_f64() * 1000.0);
        json.object_close();
        json.object_close();
    }
    json.array_close();
    json.member_add_array("contexts");
    for (i, context) in known.contexts.entries.iter().enumerate() {
        json.add_array_item_object();
        json.member_add_string("id", &context.id);
        json.member_add_string("units", &context.units);
        json.member_add_uint64("ci", i as u64);
        json.object_close();
    }
    json.array_close();
    named(json, "instances", "ii", &known.instances.entries);
    named(json, "dimensions", "di", &known.dimensions.entries);
    json.object_close();
}

/// A row for each group. Returns how many were written, how many there are, and the dimensions in them.
fn groups(json: &mut JsonWriter, scored: &Scored<'_>) -> (usize, usize, usize) {
    let weights = scored.weights;
    let request = scored.request;
    let grouped = weights.group(scored.metrics, request.group_by, request.aggregation);
    let (groups, total) = grouped.map_or_else(|| (Vec::new(), 0), |g| (g.groups, g.total));
    let keys = &SHORT;
    json.member_add_array("result");
    for group in &groups {
        let all = &group.weight;
        json.add_array_item_object();
        json.member_add_string("id", &group.id);
        if group.id != group.name {
            json.member_add_string(keys.name, &group.name);
        }
        json.member_add_array("v");
        json.add_array_item_array();
        json.add_array_item_double(all.min);
        json.add_array_item_double(all.average());
        json.add_array_item_double(all.max);
        json.add_array_item_double(all.sum);
        json.add_array_item_uint64(all.count);
        json.array_close();
        point(json, &all.highlighted);
        if weights.windows.baseline.is_some() {
            point(json, &all.baseline);
        }
        json.array_close();
        json.object_close();
    }
    json.array_close();
    (groups.len(), total, weights.results.len())
}
