// SPDX-License-Identifier: GPL-3.0-or-later
//! The definitions of the rules in the database, by hash. Who reads the history of an alert, and Netdata Cloud, look there for what
//! the rule said then, so a definition stays when its rule goes.
//!
//! Netdata Cloud gets an event, and the next start reads it, only with its definition. So who saves an event saves the definitions
//! that wait first, whether that is METASYNC or the health thread. So does who sends a definition to Cloud. An event does not wait
//! for a definition that the database refuses.

use std::sync::{LazyLock, Mutex, MutexGuard};

use indexmap::IndexMap;
use netdata_database::{
    health::{Query, Rule},
    meta,
};
use netdata_health_engine::configuration::Identified;
use netdata_health_engine::expression::Expression;

use crate::entry::{clock, lock};
use crate::log::some_text;

/// Those that the database refused wait so many seconds, or until there is a new one.
const RETRY: u64 = 60;
/// After so many refusals in a row, as on a full disk, the others are not tried.
const MOST_REFUSED: usize = 3;

/// Those that the database does not have yet, the oldest first. They wait until it takes them, or the Agent ends: then the next start
/// has them again. Many edits while the disk is full are no more than the different rules that people made.
#[derive(Default)]
struct Waiting {
    rules: IndexMap<[u8; 16], Identified>,
    refused_at: Option<i64>,
}

static WAITING: LazyLock<Mutex<Waiting>> = LazyLock::new(Mutex::default);

/// `rule` is as it was written: what `netdata.conf` adds to it can change without another hash.
pub(crate) fn add(rule: Identified) {
    let mut waiting = lock(&WAITING);
    // a copy of a rule has its hash: the last one says where the rule is
    waiting.rules.shift_remove(&rule.hash);
    waiting.rules.insert(rule.hash, rule);
    waiting.refused_at = None;
}

/// The caller holds the lock for all who save.
pub(crate) fn save(_saving: &MutexGuard<'_, ()>) {
    let mut rules = {
        let mut waiting = lock(&WAITING);
        // the clock can go back
        let is_too_soon = |at: i64| clock().abs_diff(at) < RETRY;
        if waiting.rules.is_empty() || waiting.refused_at.is_some_and(is_too_soon) {
            return;
        }
        waiting.refused_at = None;
        std::mem::take(&mut waiting.rules).into_iter()
    };
    let (mut refused, mut in_a_row) = (Vec::new(), 0);
    while in_a_row < MOST_REFUSED
        && let Some((hash, rule)) = rules.next()
    {
        if store(&rule) {
            in_a_row = 0;
        } else {
            in_a_row += 1;
            refused.push((hash, rule));
        }
    }
    if refused.is_empty() {
        return;
    }
    let mut waiting = lock(&WAITING);
    let newer = std::mem::take(&mut waiting.rules);
    waiting.rules = rules.chain(newer).collect();
    // behind those that were not tried, which may be fine
    for (hash, rule) in refused {
        waiting.rules.entry(hash).or_insert(rule);
    }
    waiting.refused_at = Some(clock());
}

fn store(rule: &Identified) -> bool {
    let Identified {
        definition,
        hash,
        place,
        author: _,
    } = rule;
    let (rule, lookup) = (&definition.rule, &definition.lookup);
    let [alarm, template] = [!rule.template, rule.template].map(|is_so| only_if(is_so, &rule.name));
    let [calculation, warning, critical] = [&rule.calculation, &rule.warning, &rule.critical]
        .map(|expression| some_text(expression.as_ref().map_or(&b""[..], Expression::source)));
    let (delay, repeat) = (rule.delay.text(), rule.repeat.text());
    // the highest ones, which only the configuration page takes, were never in the table
    let options = lookup.options.without_overlapping().0 as i32;

    let stored = Rule {
        id: (*hash).into(),
        alarm,
        template,
        on: some_text(&rule.on),
        class: some_text(&definition.class),
        component: some_text(&definition.component),
        kind: some_text(&definition.kind),
        update_every: rule.every.into(),
        units: some_text(&definition.units),
        calculation,
        warning,
        critical,
        exec: some_text(&definition.exec),
        recipient: some_text(&definition.recipient),
        info: some_text(&rule.info),
        delay: Some(delay.as_bytes()),
        options: only_if(rule.no_clear_notification, b"no-clear-notification"),
        repeat: only_if(definition.custom_repeat, repeat.as_bytes()),
        host_labels: some_text(&rule.host_labels),
        has_query: rule.after != 0,
        query: Query {
            after: rule.after.into(),
            before: rule.before.into(),
            options: options.into(),
            method: some_text(lookup.group.name().as_bytes()),
            dimensions: some_text(&lookup.dimensions),
        },
        source: some_text(place),
        chart_labels: some_text(&rule.chart_labels),
        summary: some_text(&rule.summary),
        comparison: lookup.comparison.number().into(),
        operand: Some(lookup.operand),
        condition: some_text(&lookup.condition),
        dimension_group: lookup.dimension_group.number().into(),
        data_source: lookup.source.number().into(),
        ..Rule::default()
    };
    let is_stored = meta::of_agent().and_then(|it| it.store_rule(&stored, clock()));
    is_stored.is_ok()
}

/// Else nothing.
fn only_if(is_so: bool, text: &[u8]) -> Option<&[u8]> {
    some_text(text).filter(|_| is_so)
}
