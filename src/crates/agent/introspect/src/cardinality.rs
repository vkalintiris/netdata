// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-metrics-cardinality`: how many instances and time series each context or each node has, and how many of
//! them are not collected any more. C: `function_metrics_cardinality()`.

use indexmap::IndexMap;
use nd_base::Seconds;
use nd_text::fields::{
    FieldFilter, FieldOptions, FieldSummary, FieldType, finalize_with_expiry, table_begin,
};
use nd_text::{JsonOptions, JsonWriter};

use crate::table::{Cell, Column, default_charts, strings, write};
use crate::{Introspection, Stop, Stopped, arguments};

pub(crate) const HELP: &str = "Displays metrics cardinality statistics showing distribution of instances and \
                               time-series across contexts and nodes. To change grouping, append parameter to function \
                               name: 'netdata-metrics-cardinality' (default, group by context) or \
                               'netdata-metrics-cardinality group:by-node' (group by node).";

const UPDATE_EVERY: i64 = 10;

/// All, collected now, and only in the database.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Split {
    all: u64,
    current: u64,
    old: u64,
}

impl Split {
    fn count(&mut self, is_current: bool, how_many: u64) {
        self.all += how_many;
        if is_current {
            self.current += how_many;
        } else {
            self.old += how_many;
        }
    }
    fn add(&mut self, other: Self) {
        self.all += other.all;
        self.current += other.current;
        self.old += other.old;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    nodes: Split,
    instances: Split,
    metrics: Split,
}

impl Counts {
    fn add(&mut self, other: Self) {
        self.nodes.add(other.nodes);
        self.instances.add(other.instances);
        self.metrics.add(other.metrics);
    }
}

struct Row {
    key: String,
    counts: Counts,
    total: Counts,
}

fn percent(part: u64, of: u64) -> Cell {
    Cell::Double(if of == 0 {
        0.0
    } else {
        part as f64 * 100.0 / of as f64
    })
}

/// The counts of every context of every host, added up by context or by host name.
fn count(
    agent: &Introspection,
    by_node: bool,
    stop: Stop<'_>,
) -> Result<IndexMap<String, Counts>, Stopped> {
    let mut found: IndexMap<String, Counts> = IndexMap::new();
    for host in agent.hosts.all() {
        if stop() {
            return Err(Stopped);
        }
        let Some(contexts) = agent.contexts.host(&host.machine_guid) else {
            continue;
        };
        let online = host.is_online();
        let hostname = host.info().hostname.clone();
        let contexts = contexts.open_in_passing();
        for context in contexts.contexts() {
            if stop() {
                return Err(Stopped);
            }
            let mut counts = Counts::default();
            counts.nodes.count(online, 1);
            for instance in contexts.instances(&context) {
                let collected = instance.span().is_some_and(|span| span.collected);
                counts.instances.count(collected, 1);
                if collected {
                    for metric in instance.metrics() {
                        let current = metric.span().is_some_and(|span| span.collected);
                        counts.metrics.count(current, 1);
                    }
                } else {
                    let metrics = instance.metrics().count() as u64;
                    counts.metrics.count(false, metrics);
                }
            }
            let key: &str = if by_node { &hostname } else { &context.id };
            match found.get_mut(key) {
                Some(sum) => sum.add(counts),
                None => {
                    found.insert(key.to_owned(), counts);
                }
            }
        }
    }
    Ok(found)
}

fn columns(by_node: bool) -> Vec<Column<Row>> {
    let (key, name) = if by_node {
        ("Hostname", "Hostname")
    } else {
        ("Context", "Context Name")
    };
    let mut all = vec![
        Column::new(key, name, FieldType::String, |r: &Row| Cell::text(&r.key)).options(
            FieldOptions {
                full_width: true,
                unique_key: true,
                visible: true,
                ..FieldOptions::default()
            },
        ),
    ];

    type Of = fn(&Counts) -> u64;
    let numbers = |units, list: &[(&'static str, &'static str, bool, Of)]| {
        list.iter()
            .map(|&(key, name, visible, of)| {
                let column = Column::number(key, name, move |r: &Row| Cell::Uint(of(&r.counts)))
                    .units(units);
                if visible { column.visible() } else { column }
            })
            .collect::<Vec<_>>()
    };
    if !by_node {
        all.extend(numbers(
            "nodes",
            &[
                ("All Nodes", "Number of Nodes", false, |c| c.nodes.all),
                ("Curr. Nodes", "Number of Online Nodes", true, |c| {
                    c.nodes.current
                }),
                ("Old Nodes", "Number of Offline Nodes", true, |c| {
                    c.nodes.old
                }),
            ],
        ));
    }
    all.extend(numbers(
        "instances",
        &[
            ("All Instances", "Total Number of Instances", false, |c| {
                c.instances.all
            }),
            (
                "Curr. Instances",
                "Total Number of Currently Collected Instances",
                true,
                |c| c.instances.current,
            ),
            (
                "Old Instances",
                "Total Number of Archived Instances",
                true,
                |c| c.instances.old,
            ),
        ],
    ));
    all.extend(numbers(
        "metrics",
        &[
            ("All Dimensions", "Total Number of Time-Series", true, |c| {
                c.metrics.all
            }),
            (
                "Curr. Dimensions",
                "Total Number of Currently Collected Time-Series",
                false,
                |c| c.metrics.current,
            ),
            (
                "Old Dimensions",
                "Total Number of Archived Time-Series",
                false,
                |c| c.metrics.old,
            ),
        ],
    ));

    type Ratio = fn(&Row) -> (u64, u64);
    let ratios: [(&str, &str, bool, Ratio); 8] = [
        (
            "Ephemeral Instances",
            "Percentage of Archived Instances vs All Instances of the row",
            true,
            |r| (r.counts.instances.old, r.counts.instances.all),
        ),
        (
            "Ephemeral Dimensions",
            "Percentage of Archived Time-Series vs All Time-Series of the row",
            false,
            |r| (r.counts.metrics.old, r.counts.metrics.all),
        ),
        (
            "All Instances %",
            "Percentage of All Instances of row vs the sum of All Instances across all rows",
            true,
            |r| (r.counts.instances.all, r.total.instances.all),
        ),
        (
            "Curr. Instances %",
            "Percentage of Currently Collected Instances of row vs the sum of Currently Collected Instances across all \
             rows",
            false,
            |r| (r.counts.instances.current, r.total.instances.current),
        ),
        (
            "Old Instances %",
            "Percentage of Old Instances of row vs the sum of Old Instances across all rows",
            true,
            |r| (r.counts.instances.old, r.total.instances.old),
        ),
        (
            "All Dimensions %",
            "Percentage of All Time-Series of row vs the sum of All Time-Series across all rows",
            false,
            |r| (r.counts.metrics.all, r.total.metrics.all),
        ),
        (
            "Curr. Dimensions %",
            "Percentage of Currently Collected Time-Series of row vs the sum of Currently Collected Time-Series across \
             all rows",
            false,
            |r| (r.counts.metrics.current, r.total.metrics.current),
        ),
        (
            "Old Dimensions %",
            "Percentage of Archived Time-Series of row vs the sum of Archived Time-Series across all rows",
            false,
            |r| (r.counts.metrics.old, r.total.metrics.old),
        ),
    ];
    all.extend(ratios.into_iter().map(|(key, name, visible, of)| {
        let column = Column::percent(key, name, 2, move |r: &Row| {
            let (part, whole) = of(r);
            percent(part, whole)
        })
        .summary(FieldSummary::Max)
        .filter(FieldFilter::Range);
        if visible { column.visible() } else { column }
    }));
    all
}

fn params(json: &mut JsonWriter) {
    strings(json, "accepted_params", &["group"]);
    json.member_add_array("required_params");
    json.add_array_item_object();
    json.member_add_string("id", "group");
    json.member_add_string("name", "Grouping");
    json.member_add_string("help", "Select how to group the metrics");
    json.member_add_boolean("unique_view", true);
    json.member_add_string("type", "select");
    json.member_add_array("options");
    for (id, name) in [
        ("by-context", "Group by Context"),
        ("by-node", "Group by Node"),
    ] {
        json.add_array_item_object();
        json.member_add_string("id", id);
        json.member_add_string("name", name);
        json.object_close();
    }
    json.array_close();
    json.object_close();
    json.array_close();
}

fn charts(json: &mut JsonWriter) {
    json.member_add_object("charts");
    for (name, columns, kind) in [
        (
            "Instances Ephemerality",
            &["Curr. Instances", "Old Instances"][..],
            "doughnut",
        ),
        (
            "Dimensions Ephemerality",
            &["Curr. Dimensions", "Old Dimensions"],
            "doughnut",
        ),
        ("Instances Total", &["All Instances"], "value"),
        ("Dimensions Total", &["All Dimensions"], "value"),
    ] {
        json.member_add_object(name);
        strings(json, "columns", columns);
        json.member_add_string("name", name);
        json.member_add_string("type", kind);
        json.member_add_string("groupBy", "all");
        json.member_add_string("aggregation", "sum");
        json.object_close();
    }
    json.object_close();
    default_charts(
        json,
        &[&["Instances Ephemerality"], &["Dimensions Ephemerality"]],
    );
}

pub(crate) fn answer(
    agent: &Introspection,
    command: &str,
    now: u64,
    stop: Stop<'_>,
) -> Result<Vec<u8>, Stopped> {
    let now = Seconds::try_from(now / 1_000_000).unwrap_or(Seconds::MAX);
    let hostname = agent.hosts.localhost().map(|h| h.info().hostname.clone());
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    table_begin(&mut json, hostname.as_deref(), UPDATE_EVERY, HELP);
    params(&mut json);

    let mut by_node = false;
    for argument in arguments(command) {
        match argument {
            "group:by-node" => by_node = true,
            "group:by-context" => by_node = false,
            "info" => return Ok(json.finalize()),
            _ => {}
        }
    }

    let found = count(agent, by_node, stop)?;
    let mut total = Counts::default();
    for counts in found.values() {
        total.add(*counts);
    }
    let rows: Vec<Row> = found
        .into_iter()
        .map(|(key, counts)| Row { key, counts, total })
        .collect();

    write(&mut json, &columns(by_node), &rows, stop)?;
    json.member_add_string("default_sort_column", "Old Instances");
    charts(&mut json);
    Ok(finalize_with_expiry(json, now.saturating_add(1)))
}
