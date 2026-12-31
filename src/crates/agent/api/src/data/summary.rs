// SPDX-License-Identifier: GPL-3.0-or-later
//! The `summary` and `totals` of v2: what is behind the result, seen by node, context, instance, dimension and label.
//! C: `jsonwrap-summary-*.c`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use nd_text::JsonWriter;
use nd_text::json_keys::JsonKeys;

use super::result::{AlertCounts, AlertStatus, AnswerOptions as _, Counts, Options, Stats, Table};
use super::wrap2::keys;

const INFO: &str = "The summary section breaks down the different sources that contribute \
    data to the query. Use this to detect spikes, dives, anomalies (the % of anomalous samples vs the total samples) \
    and evaluate the different groupings that may be beneficial for the task at hand.";

/// Writes the parts that all these objects share.
pub(super) struct Parts<'a> {
    pub table: &'a Table,
    pub keys: &'static JsonKeys,
    minimal: bool,
}

impl<'a> Parts<'a> {
    pub(super) fn new(table: &'a Table) -> Self {
        Self {
            table,
            keys: keys(table.options),
            minimal: table.options.contains(Options::MINIMAL_STATS),
        }
    }

    fn counts(&self, json: &mut JsonWriter, key: &str, counts: &Counts) {
        if *counts == Counts::default() {
            return;
        }
        json.member_add_object(key);
        for (key, n) in [
            (self.keys.selected, counts.selected),
            (self.keys.excluded, counts.excluded),
            (self.keys.queried, counts.queried),
            (self.keys.failed, counts.failed),
        ] {
            if n != 0 {
                json.member_add_uint64(key, n);
            }
        }
        json.object_close();
    }

    fn alert_members(&self, json: &mut JsonWriter, alerts: &AlertCounts) {
        for (key, n) in [
            (self.keys.clear, alerts.clear),
            (self.keys.warning, alerts.warning),
            (self.keys.critical, alerts.critical),
            (self.keys.other, alerts.other),
        ] {
            if n != 0 {
                json.member_add_uint64(key, n);
            }
        }
    }

    pub(super) fn stats(&self, json: &mut JsonWriter, stats: &Stats) {
        if stats.count == 0 {
            return;
        }
        json.member_add_object(self.keys.statistics);
        json.member_add_double("min", stats.min);
        json.member_add_double("max", stats.max);
        if self.table.options.contains(Options::RAW) {
            json.member_add_uint64(self.keys.count, stats.count);
            json.member_add_double("sum", stats.sum);
            let volume = stats.sum * self.table.window.update_every as f64;
            json.member_add_double(self.keys.volume, volume);
            json.member_add_uint64(self.keys.anomaly_count, stats.anomaly_count);
        } else {
            json.member_add_double("avg", stats.average());
            json.member_add_double(self.keys.anomaly_rate, stats.anomaly_rate());
            let contribution = stats.contribution(&self.table.totals);
            json.member_add_double(self.keys.contribution, contribution);
        }
        json.object_close();
    }

    /// The counts that `minimal-stats` leaves out, then the statistics.
    fn figures(&self, json: &mut JsonWriter, item: &Item<'_>) {
        if !self.minimal {
            if let Some(instances) = &item.instances {
                self.counts(json, self.keys.instances, instances);
            }
            self.counts(json, self.keys.dimensions, &item.metrics);
            if item.alerts != AlertCounts::default() {
                json.member_add_object(self.keys.alerts);
                self.alert_members(json, &item.alerts);
                json.object_close();
            }
        }
        self.stats(json, &item.stats);
    }
}

/// One line of a list, in the form that all lists share.
#[derive(Default)]
struct Item<'a> {
    /// Breaks ties when the items are sorted by contribution.
    name: &'a str,
    priority: u32,
    instances: Option<Counts>,
    metrics: Counts,
    alerts: AlertCounts,
    stats: Stats,
}

/// How a list names the row that stands for those a cardinality limit left out.
struct Rest {
    name_key: &'static str,
    what: &'static str,
    /// Whether the row tells its contribution also outside its statistics.
    contribution: bool,
}

/// Writes one list, folding what is over the limit into one last row. Returns how many items were selected, queried..
fn list<'a>(
    json: &mut JsonWriter,
    parts: &Parts<'_>,
    limit: usize,
    items: impl Iterator<Item = Item<'a>>,
    rest: &Rest,
    mut head: impl FnMut(&mut JsonWriter, usize, &Item<'_>),
    tail: impl Fn(&mut JsonWriter, &Item<'_>),
) -> Counts {
    let mut items: Vec<(usize, Item<'_>)> = items.enumerate().collect();
    let mut totals = Counts::default();
    for (_, item) in &items {
        count(&mut totals, &item.metrics);
    }
    let folded = if limit > 0 && items.len() > limit {
        items.sort_by(|(_, a), (_, b)| {
            let by_sum = b.stats.sum.partial_cmp(&a.stats.sum);
            by_sum
                .unwrap_or(Ordering::Equal)
                .then(a.priority.cmp(&b.priority))
                .then_with(|| a.name.cmp(b.name))
        });
        items.split_off(limit - 1)
    } else {
        Vec::new()
    };
    for (index, item) in &items {
        json.add_array_item_object();
        head(json, *index, item);
        parts.figures(json, item);
        tail(json, item);
        json.object_close();
    }
    if !folded.is_empty() {
        let mut sum = Item::default();
        for (_, item) in &folded {
            if let Some(instances) = &item.instances {
                add(sum.instances.get_or_insert_default(), instances);
            }
            add(&mut sum.metrics, &item.metrics);
            sum.alerts.clear += item.alerts.clear;
            sum.alerts.warning += item.alerts.warning;
            sum.alerts.critical += item.alerts.critical;
            sum.alerts.other += item.alerts.other;
            sum.stats.merge(&item.stats);
        }
        json.add_array_item_object();
        json.member_add_string("id", format!("__remaining_{}__", rest.what));
        json.member_add_string(
            rest.name_key,
            format!("remaining {} {}", folded.len(), rest.what),
        );
        if rest.contribution {
            let contribution = sum.stats.contribution(&parts.table.totals);
            json.member_add_double(parts.keys.contribution, contribution);
        }
        parts.figures(json, &sum);
        json.object_close();
    }
    totals
}

fn add(to: &mut Counts, from: &Counts) {
    to.selected += from.selected;
    to.excluded += from.excluded;
    to.queried += from.queried;
    to.failed += from.failed;
}

/// Counts one item by what happened to its metrics.
fn count(totals: &mut Counts, metrics: &Counts) {
    if metrics.selected == 0 {
        totals.excluded += 1;
        return;
    }
    totals.selected += 1;
    if metrics.queried != 0 {
        totals.queried += 1;
    } else if metrics.failed != 0 {
        totals.failed += 1;
    }
}

fn nothing(_: &mut JsonWriter, _: &Item<'_>) {}

fn nodes(json: &mut JsonWriter, parts: &Parts, table: &Table, limit: usize) -> Counts {
    json.member_add_array("nodes");
    let counts = list(
        json,
        parts,
        limit,
        table.summary.nodes.iter().map(|n| Item {
            name: &n.node.hostname,
            instances: Some(n.instances),
            metrics: n.metrics,
            alerts: n.alerts,
            stats: n.stats,
            ..Item::default()
        }),
        &Rest {
            name_key: parts.keys.hostname,
            what: "nodes",
            contribution: true,
        },
        |json, i, _| {
            let Some(n) = table.summary.nodes.get(i) else {
                return;
            };
            json.member_add_string(parts.keys.machine_guid, &n.node.machine_guid);
            if let Some(id) = n.node.node_id {
                json.member_add_uuid(parts.keys.node_id, Some(id.as_bytes()));
            }
            json.member_add_string(parts.keys.hostname, &n.node.hostname);
            json.member_add_uint64(parts.keys.node_index, i as u64);
            if !parts.minimal {
                json.member_add_object(parts.keys.status);
                json.member_add_uint64(parts.keys.agent_index, 0);
                json.member_add_uint64("code", 200);
                json.member_add_string("msg", "");
                if !n.duration.is_zero() {
                    json.member_add_double("ms", n.duration.as_secs_f64() * 1000.0);
                }
                json.object_close();
            }
        },
        nothing,
    );
    json.array_close();
    counts
}

fn contexts(json: &mut JsonWriter, parts: &Parts, table: &Table) -> Counts {
    json.member_add_array("contexts");
    let counts = list(
        json,
        parts,
        0,
        table.summary.contexts.iter().map(|c| Item {
            name: &c.context.id,
            instances: Some(c.instances),
            metrics: c.metrics,
            alerts: c.alerts,
            stats: c.stats,
            ..Item::default()
        }),
        &Rest {
            name_key: parts.keys.name,
            what: "contexts",
            contribution: false,
        },
        |json, _, item| json.member_add_string("id", item.name),
        nothing,
    );
    json.array_close();
    counts
}

fn instances(json: &mut JsonWriter, parts: &Parts, table: &Table, limit: usize) -> Counts {
    json.member_add_array("instances");
    let counts = list(
        json,
        parts,
        limit,
        table.summary.instances.iter().map(|i| Item {
            name: &i.instance.id,
            metrics: i.metrics,
            alerts: i.alerts,
            stats: i.stats,
            ..Item::default()
        }),
        &Rest {
            name_key: parts.keys.name,
            what: "instances",
            contribution: true,
        },
        |json, i, item| {
            json.member_add_string("id", item.name);
            let Some(i) = table.summary.instances.get(i) else {
                return;
            };
            if i.instance.name != i.instance.id {
                json.member_add_string(parts.keys.name, &i.instance.name);
            }
            json.member_add_uint64(parts.keys.node_index, i.node as u64);
            let contribution = i.stats.contribution(&table.totals);
            if contribution > 0.0 {
                json.member_add_double(parts.keys.contribution, contribution);
            }
        },
        nothing,
    );
    json.array_close();
    counts
}

fn dimensions(json: &mut JsonWriter, parts: &Parts, table: &Table, limit: usize) -> Counts {
    json.member_add_array("dimensions");
    let counts = list(
        json,
        parts,
        limit,
        table.summary.dimensions.iter().map(|d| Item {
            name: &d.name,
            priority: d.priority,
            metrics: d.metrics,
            stats: d.stats,
            ..Item::default()
        }),
        &Rest {
            name_key: parts.keys.name,
            what: "dimensions",
            contribution: true,
        },
        |json, _, item| json.member_add_string("id", item.name),
        |json, item| json.member_add_uint64(parts.keys.priority, item.priority.into()),
    );
    json.array_close();
    counts
}

/// The counts of the keys, and of their values.
fn labels(json: &mut JsonWriter, parts: &Parts, table: &Table, limit: usize) -> (Counts, Counts) {
    let (mut label_keys, mut label_values) = (Counts::default(), Counts::default());
    json.member_add_array("labels");
    for label in &table.summary.labels {
        json.add_array_item_object();
        json.member_add_string("id", &label.key);
        let of_key = Item {
            metrics: label.metrics,
            stats: label.stats,
            ..Item::default()
        };
        parts.figures(json, &of_key);
        count(&mut label_keys, &label.metrics);
        json.member_add_array(parts.keys.label_values);
        let of_values = list(
            json,
            parts,
            limit,
            label.values.iter().map(|v| Item {
                name: &v.value,
                metrics: v.metrics,
                stats: v.stats,
                ..Item::default()
            }),
            &Rest {
                name_key: parts.keys.name,
                what: "values",
                contribution: false,
            },
            |json, _, item| json.member_add_string("id", item.name),
            nothing,
        );
        add(&mut label_values, &of_values);
        json.array_close();
        json.object_close();
    }
    json.array_close();
    (label_keys, label_values)
}

/// Writes `summary` and `totals`. `limit` is the cardinality limit of the request.
pub(super) fn write(json: &mut JsonWriter, table: &Table, limit: usize) {
    let parts = Parts::new(table);
    let keys = parts.keys;
    let limit = if table.options.contains(Options::CARDINALITY_LIMIT_ALL) {
        limit
    } else {
        0
    };

    json.member_add_object("summary");
    if table.options.contains(Options::MCP_INFO) {
        json.member_add_string("info", INFO);
    }

    let nodes = nodes(json, &parts, table, limit);
    let contexts = contexts(json, &parts, table);
    let instances = instances(json, &parts, table, limit);
    let dimensions = dimensions(json, &parts, table, limit);
    let (label_keys, label_values) = labels(json, &parts, table, limit);

    if !parts.minimal {
        json.member_add_array("alerts");
        for (name, alerts) in alerts_by_name(table) {
            json.add_array_item_object();
            json.member_add_string(keys.name, name);
            parts.alert_members(json, &alerts);
            json.object_close();
        }
        json.array_close();
    }
    if table.options.contains(Options::RAW) {
        json.member_add_object("globals");
        parts.stats(json, &table.totals);
        json.object_close();
    }
    json.object_close();

    if !parts.minimal {
        json.member_add_object("totals");
        for (key, totals) in [
            ("nodes", nodes),
            ("contexts", contexts),
            ("instances", instances),
            ("dimensions", dimensions),
            ("label_keys", label_keys),
            ("label_key_values", label_values),
        ] {
            parts.counts(json, key, &totals);
        }
        json.object_close();
    }
}

fn alerts_by_name(table: &Table) -> BTreeMap<&str, AlertCounts> {
    let mut all: BTreeMap<&str, AlertCounts> = BTreeMap::new();
    let alerts = table
        .summary
        .instances
        .iter()
        .flat_map(|i| &i.instance.alerts);
    for alert in alerts {
        let counts = all.entry(&alert.name).or_default();
        *match alert.status {
            AlertStatus::Clear => &mut counts.clear,
            AlertStatus::Warning => &mut counts.warning,
            AlertStatus::Critical => &mut counts.critical,
            AlertStatus::Other => &mut counts.other,
        } += 1;
    }
    all
}
