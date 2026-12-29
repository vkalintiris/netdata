// SPDX-License-Identifier: GPL-3.0-or-later
//! `q`: the contexts that have the searched text in their names, texts, instances, dimensions or labels.

use std::sync::Arc;

use nd_contexts::{Context, OpenHost, Span};
use nd_model::LabelSummary;
use nd_model::{Chart, Text};
use nd_text::JsonWriter;
use nd_text::pattern::SimplePattern;

use super::contexts::{Names, write_truncated};
use super::request::Asked;
use super::walk::Found;
use crate::Watch;
use crate::names::ContextsOptions as O;

const ID: u8 = 1;
const TITLE: u8 = 2;
const UNITS: u8 = 4;
const FAMILY: u8 = 8;
const INSTANCE: u8 = 16;
const DIMENSION: u8 = 32;
const LABEL: u8 = 64;

const KINDS: [(u8, &str); 7] = [
    (ID, "id"),
    (TITLE, "title"),
    (UNITS, "units"),
    (FAMILY, "families"),
    (INSTANCE, "instances"),
    (DIMENSION, "dimensions"),
    (LABEL, "labels"),
];

/// What of a context matched.
#[derive(Default)]
pub(super) struct Matched {
    kinds: u8,
    instances: Names,
    dimensions: Names,
    labels: LabelSummary,
}

impl Matched {
    pub fn merge(&mut self, other: Self) {
        self.kinds |= other.kinds;
        self.instances.append(other.instances);
        self.dimensions.append(other.dimensions);
        self.labels.merge(&other.labels);
    }
}

/// How much was looked at.
#[derive(Default)]
pub(super) struct Counters {
    strings: u64,
    labels: u64,
}

/// `None` when nothing of the context matches.
pub(super) fn search(
    asked: &Asked,
    q: &SimplePattern,
    context: &Arc<Context<Chart>>,
    open: &OpenHost<Chart>,
    counters: &mut Counters,
) -> Option<Matched> {
    let mut matched = Matched::default();
    let mut looks = |text: &Text| {
        counters.strings += 1;
        q.matches(&**text)
    };
    let summary = context.summary();
    let texts = [
        (ID, O::empty(), &context.id),
        (FAMILY, O::FAMILY, &summary.family),
        (TITLE, O::TITLES, &summary.title),
        (UNITS, O::UNITS, &summary.units),
    ];
    for (kind, option, text) in texts {
        if asked.has(option) && looks(text) {
            matched.kinds |= kind;
        }
    }
    let in_window = |span: Option<Span>| {
        asked
            .window
            .is_none_or(|window| span.is_some_and(|s| s.overlaps(window, asked.now, 0)))
    };
    for instance in open.instances(context) {
        if !in_window(instance.span()) {
            continue;
        }
        let name = instance.info().name.clone();
        if asked.has(O::INSTANCES) && (looks(&instance.id) || (name != instance.id && looks(&name)))
        {
            matched.instances.add(&name);
            matched.kinds |= INSTANCE;
        }
        if asked.has(O::DIMENSIONS) {
            for metric in instance.metrics() {
                if in_window(metric.span())
                    && (looks(&metric.id) || (metric.name != metric.id && looks(&metric.name)))
                {
                    matched.dimensions.add(&metric.name);
                    matched.kinds |= DIMENSION;
                }
            }
        }
        if asked.has(O::LABELS)
            && let Ok(labels) = instance.labels()
        {
            counters.labels += labels.len() as u64;
            if labels.search(q, &mut matched.labels) > 0 {
                matched.kinds |= LABEL;
            }
        }
    }
    (matched.kinds != 0).then_some(matched)
}

pub(super) fn write(json: &mut JsonWriter, asked: &Asked, found: &Found, watch: &Watch<'_>) {
    let total = found.contexts.len();
    let shown = if asked.limit > 0 {
        total.min(asked.limit)
    } else {
        total
    };
    let per_context = if asked.limit > 0 && shown > 0 {
        (asked.limit / shown).max(3)
    } else {
        3
    };
    let mcp = asked.has(O::MCP);
    json.member_add_object("contexts");
    for (id, title, family, units, matched) in found.contexts.matched().take(shown) {
        if !watch.more(json.as_bytes().len()) {
            break;
        }
        json.member_add_object(&**id);
        for (kind, key, text) in [
            (TITLE, "title", title),
            (FAMILY, "family", family),
            (UNITS, "units", units),
        ] {
            if matched.kinds & kind != 0 {
                json.member_add_string(key, &**text);
            }
        }
        // without a text to search for, every context is listed with nothing to say
        if !mcp {
            json.member_add_array("matched");
            for (_, name) in KINDS.iter().filter(|(kind, _)| matched.kinds & kind != 0) {
                json.add_array_item_string(name);
            }
            json.array_close();
        }
        if !matched.instances.is_empty() {
            matched.instances.write(json, "instances", per_context);
        }
        if !matched.dimensions.is_empty() {
            matched.dimensions.write(json, "dimensions", per_context);
        }
        if !matched.labels.is_empty() {
            matched.labels.write_json(json, "labels", per_context);
        }
        json.object_close();
    }
    if shown < total {
        write_truncated(json, total, shown);
    }
    json.object_close();
    if shown < total && mcp {
        json.member_add_string(
            "info",
            "Cardinality limit reached. Use cardinality_limit parameter to see more results.",
        );
    }
    let counters = &found.searches;
    json.member_add_object("searches");
    json.member_add_uint64("strings", counters.strings);
    json.member_add_uint64("char", counters.labels);
    json.member_add_uint64("total", counters.strings + counters.labels);
    json.object_close();
}
