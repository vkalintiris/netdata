// SPDX-License-Identifier: GPL-3.0-or-later
//! The contexts of many nodes as one list.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nd_contexts::{Context, OpenHost, Span, merge_texts};
use nd_model::LabelSummary;
use nd_model::{Chart, Text};
use nd_text::JsonWriter;

use super::request::Asked;
use super::search::Matched;
use crate::Watch;
use crate::names::ContextsOptions as O;

/// Names in the order they were first seen.
#[derive(Default)]
pub(super) struct Names {
    list: Vec<Text>,
    seen: HashSet<Text>,
}

impl Names {
    pub fn add(&mut self, name: &Text) {
        if self.seen.insert(name.clone()) {
            self.list.push(name.clone());
        }
    }

    pub fn append(&mut self, other: Self) {
        other.list.iter().for_each(|name| self.add(name));
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The array `key`, cut when there are more names than `limit`; 0 is no limit.
    pub fn write(&self, json: &mut JsonWriter, key: &str, limit: usize) {
        json.member_add_array(key);
        let total = self.list.len();
        let shown = if limit > 0 && total > limit {
            limit - 1
        } else {
            total
        };
        for name in self.list.iter().take(shown) {
            json.add_array_item_string(&**name);
        }
        if shown < total {
            json.add_array_item_string(format!("... {} {key} more", total - shown));
        }
        json.array_close();
    }
}

/// One context, of all the nodes that have it.
struct Entry {
    id: Text,
    title: Text,
    units: Text,
    family: Text,
    priority: u32,
    first: i64,
    last: i64,
    collected: bool,
    instances: Names,
    dimensions: Names,
    labels: LabelSummary,
    matched: Matched,
}

/// The contexts in the order they were first seen.
#[derive(Default)]
pub(super) struct Merged {
    list: Vec<Entry>,
    by_id: HashMap<Text, usize>,
}

/// The time a context or a part of it has data for, as the options of the answer show it.
fn times(span: Option<Span>) -> (i64, i64) {
    span.map_or((0, 0), |s| (s.first, s.last))
}

fn earliest(a: i64, b: i64) -> i64 {
    match (a, b) {
        (0, b) => b,
        (a, 0) => a,
        (a, b) => a.min(b),
    }
}

impl Merged {
    pub fn needs_instances(asked: &Asked) -> bool {
        asked.what == super::What::Contexts
            && asked
                .options
                .intersects(O::INSTANCES | O::DIMENSIONS | O::LABELS)
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn add(
        &mut self,
        asked: &Asked,
        context: &Arc<Context<Chart>>,
        open: Option<&OpenHost<Chart>>,
        matched: Option<Matched>,
    ) {
        let summary = context.summary();
        let (first, last) = times(summary.span);
        let collected = summary.span.is_some_and(|s| s.collected);
        let at = match self.by_id.get(&context.id) {
            Some(&at) => {
                if let Some(entry) = self.list.get_mut(at) {
                    entry.collected |= collected;
                    // What is collected now wins over what is only stored.
                    let takes_new = collected || !entry.collected;
                    if takes_new {
                        if entry.title != summary.title {
                            entry.title = merge_texts(&entry.title, &summary.title);
                        }
                        if entry.family != summary.family {
                            entry.family = merge_texts(&entry.family, &summary.family);
                        }
                        entry.priority = entry.priority.min(summary.priority);
                    }
                    entry.first = earliest(entry.first, first);
                    entry.last = entry.last.max(last);
                }
                at
            }
            None => {
                self.list.push(Entry {
                    id: context.id.clone(),
                    title: summary.title.clone(),
                    units: summary.units.clone(),
                    family: summary.family.clone(),
                    priority: summary.priority,
                    first,
                    last,
                    collected,
                    instances: Names::default(),
                    dimensions: Names::default(),
                    labels: LabelSummary::default(),
                    matched: Matched::default(),
                });
                self.by_id.insert(context.id.clone(), self.list.len() - 1);
                self.list.len() - 1
            }
        };
        let Some(entry) = self.list.get_mut(at) else {
            return;
        };
        if let Some(matched) = matched {
            entry.matched.merge(matched);
        }
        let Some(open) = open.filter(|_| Self::needs_instances(asked)) else {
            return;
        };
        let in_window = |span: Option<Span>, update_every: u32| {
            asked.window.is_none_or(|window| {
                span.is_some_and(|span| span.overlaps(window, asked.now, update_every))
            })
        };
        for instance in open.instances(context) {
            let info = instance.info();
            if !in_window(instance.span(), info.update_every) {
                continue;
            }
            if asked.has(O::INSTANCES) {
                entry.instances.add(&info.name);
            }
            if asked.has(O::DIMENSIONS) {
                for metric in instance.metrics() {
                    if in_window(metric.span(), info.update_every) {
                        entry.dimensions.add(&metric.name);
                    }
                }
            }
            if asked.has(O::LABELS)
                && let Ok(labels) = instance.labels()
            {
                entry.labels.add(&labels);
            }
        }
    }
}

/// What a list that was cut says about it.
pub(super) fn write_truncated(json: &mut JsonWriter, total: usize, returned: usize) {
    json.member_add_object("__truncated__");
    json.member_add_uint64("total_contexts", total as u64);
    json.member_add_uint64("returned", returned as u64);
    json.member_add_uint64("remaining", (total - returned) as u64);
    json.object_close();
}

const DETAILS: O = O::TITLES
    .union(O::FAMILY)
    .union(O::UNITS)
    .union(O::PRIORITIES)
    .union(O::RETENTION)
    .union(O::LIVENESS)
    .union(O::DIMENSIONS)
    .union(O::LABELS)
    .union(O::INSTANCES);

const NEXT_STEPS: &str = "Next Steps: Query time-series data with the 'query_metrics' tool, using different aggregations to inspect different views:\n   - 'group_by: dimension' will aggregate all time-series by the listed dimensions\n   - 'group_by: instance' will aggregate all time-series by the listed instances\n   - 'group_by: label, group_by_label: {label_key}' will aggregate by the listed label values\n\nDimensions, instances and labels can also be used for filtering in 'query_metrics':\n   - 'dimensions: dimension1|dimension2|*dimension*' will select only the time-series with the given dimension\n   - 'instances: instance1|instance2|*instance*' will select only the time-series with the given instance\n   - 'labels' can be specified in two formats:\n      \u{2022} String format: 'labels: key1:value1|key1:value2|key2:value3' (values with same key are ORed, different keys are ANDed)\n      \u{2022} Structured format: 'labels: {\"key1\": [\"value1\", \"value2\"], \"key2\": \"value3\"}' (array values are ORed, different keys are ANDed)";
const DETAILS_NEXT: &str = "Next Steps: run the 'get_metrics_details' tool to get more information for the contexts of interest.";
const GROUPED: &str = "The response has been grouped into categories to minimize size.\nNext Steps: repeat the 'list_metrics' call with a pattern to match what is interesting, or run 'get_metrics_details' to get more information for the contexts of interest.";

/// The member `contexts`: ids alone, or an object for each with what the options ask for.
pub(super) fn write(json: &mut JsonWriter, asked: &Asked, merged: &Merged, watch: &Watch<'_>) {
    let total = merged.list.len();
    let limit = asked.limit;
    let mcp = asked.has(O::MCP);
    if mcp && limit > 0 && total > limit {
        json.member_add_object("contexts");
        write_categories(json, merged, limit);
        json.object_close();
        json.member_add_string("info", GROUPED);
        return;
    }
    let shown = if limit > 0 { total.min(limit) } else { total };
    if !asked.options.intersects(DETAILS) {
        json.member_add_array("contexts");
        for entry in merged.list.iter().take(shown) {
            json.add_array_item_string(&*entry.id);
        }
        if shown < total {
            json.add_array_item_string(format!("... {} contexts more", total - shown));
        }
        json.array_close();
        if mcp {
            json.member_add_string("info", DETAILS_NEXT);
        }
        return;
    }
    let rfc3339 = asked.has(O::RFC3339);
    json.member_add_object("contexts");
    for entry in merged.list.iter().take(shown) {
        if !watch.more(json.as_bytes().len()) {
            break;
        }
        json.member_add_object(&*entry.id);
        if asked.has(O::TITLES) {
            json.member_add_string("title", &*entry.title);
        }
        if asked.has(O::FAMILY) {
            json.member_add_string("family", &*entry.family);
        }
        if asked.has(O::UNITS) {
            json.member_add_string("units", &*entry.units);
        }
        if asked.has(O::PRIORITIES) {
            json.member_add_uint64("priority", entry.priority.into());
        }
        if asked.has(O::RETENTION) {
            let last = if entry.collected {
                asked.now
            } else {
                entry.last
            };
            json.member_add_time_t_formatted("first_entry", entry.first, rfc3339);
            json.member_add_time_t_formatted("last_entry", last, rfc3339);
        }
        if asked.has(O::LIVENESS) {
            json.member_add_boolean("live", entry.collected);
        }
        if asked.has(O::DIMENSIONS) {
            entry.dimensions.write(json, "dimensions", limit);
        }
        if asked.has(O::LABELS) {
            entry.labels.write_json(json, "labels", limit);
        }
        if asked.has(O::INSTANCES) {
            entry.instances.write(json, "instances", limit);
        }
        json.object_close();
    }
    if shown < total {
        write_truncated(json, total, shown);
    }
    json.object_close();
    if mcp {
        json.member_add_string("info", NEXT_STEPS);
    }
}

/// For a model with little room: the contexts by the first two words of their ids, with a few of each.
fn write_categories(json: &mut JsonWriter, merged: &Merged, limit: usize) {
    let mut categories: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for entry in &merged.list {
        let id: &str = &entry.id;
        let category = id
            .match_indices('.')
            .nth(1)
            .or_else(|| id.match_indices('.').next())
            .and_then(|(end, _)| id.get(..end))
            .unwrap_or(id);
        let found = *at.entry(category).or_insert_with(|| {
            categories.push((category, Vec::new()));
            categories.len() - 1
        });
        if let Some((_, ids)) = categories.get_mut(found) {
            ids.push(id);
        }
    }
    let samples = (limit / categories.len().max(1)).max(3);
    json.member_add_object("__info__");
    json.member_add_string("status", "categorized");
    json.member_add_uint64("total_contexts", merged.list.len() as u64);
    json.member_add_uint64("categories", categories.len() as u64);
    json.member_add_uint64("samples_per_category", samples as u64);
    json.member_add_string(
        "help",
        "Results grouped by category with samples. Use 'metrics' parameter with specific patterns like 'system.*' to get full details for a category.",
    );
    json.object_close();
    for (category, ids) in &categories {
        json.member_add_array(category);
        let shown = if ids.len() > samples {
            samples - 1
        } else {
            ids.len()
        };
        for id in ids.iter().take(shown) {
            json.add_array_item_string(id);
        }
        if shown < ids.len() {
            json.add_array_item_string(format!("... and {} more", ids.len() - shown));
        }
        json.array_close();
    }
}

impl Merged {
    /// The contexts that a search matched, with what matched.
    pub fn matched(&self) -> impl Iterator<Item = (&Text, &Text, &Text, &Text, &Matched)> {
        self.list
            .iter()
            .map(|e| (&e.id, &e.title, &e.family, &e.units, &e.matched))
    }
}
