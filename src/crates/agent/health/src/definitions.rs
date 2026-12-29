// SPDX-License-Identifier: GPL-3.0-or-later
//! The definitions of the rules in the database, by hash. Who reads the history of an alert, and Netdata Cloud, look there for what
//! the rule said then, so a definition stays when its rule goes.
//!
//! Netdata Cloud gets an event, and the next start reads it, only with its definition. So who saves an event, or sends a definition
//! to Cloud, saves the definitions that wait first. An event does not wait for a definition that the database refuses.

use std::sync::Mutex;

use indexmap::IndexMap;
use netdata_health_engine::configuration::Identified;
use netdata_health_engine::expression::Expression;

use crate::busy::{Access, Db};
use crate::health::lock;
use crate::sql::{Id, Refused, Value, run};

/// The table has more columns, which older Agents wrote.
const STORE: &str = "INSERT OR REPLACE INTO alert_hash (hash_id, date_updated, alarm, template, on_key, class, component, \
    type, every, units, calc, warn, crit, exec, to_key, info, delay, options, repeat, host_labels, p_db_lookup_dimensions, \
    p_db_lookup_method, p_db_lookup_options, p_db_lookup_after, p_db_lookup_before, p_update_every, source, chart_labels, \
    summary, time_group_condition, time_group_value, time_group_options, dims_group, data_source) \
    VALUES (@hash_id,@now,@alarm,@template,@on_key,@class,@component,@type,@every,@units,\
    @calc,@warn,@crit,@exec,@to_key,@info,@delay,@options,@repeat,@host_labels,@p_db_lookup_dimensions,@p_db_lookup_method,\
    @p_db_lookup_options,@p_db_lookup_after,@p_db_lookup_before,@p_update_every,@source,@chart_labels,@summary,\
    @time_group_condition,@time_group_value,@time_group_options,@dims_group,@data_source)";

/// Those that the database refused wait so many seconds, or until there is a new one.
const RETRY: u64 = 60;
/// After so many refusals in a row, as on a full disk, the others are not tried.
const MOST_REFUSED: usize = 3;

/// Those that the database does not have yet, the oldest first. They wait until it takes them, or the daemon ends: then the next
/// start has them again. Many edits while the disk is full are no more than the different rules that people made.
#[derive(Default)]
struct Waiting {
    rules: IndexMap<Id, Identified>,
    refused_at: Option<i64>,
}

#[derive(Default)]
pub(crate) struct Definitions(Mutex<Waiting>);

impl Definitions {
    /// `rule` is as it was written: what `netdata.conf` adds to it can change without another hash.
    pub(crate) fn add(&self, rule: Identified) {
        let mut waiting = lock(&self.0);
        // a copy of a rule has its hash: the last one says where the rule is
        waiting.rules.shift_remove(&rule.hash);
        waiting.rules.insert(rule.hash, rule);
        waiting.refused_at = None;
    }

    pub(crate) fn save(&self, conn: Db<'_>, now: i64) {
        let mut rules = {
            let mut waiting = lock(&self.0);
            if conn.rests(Access::Write) {
                return;
            }
            // the clock can go back
            let is_too_soon = |at: i64| now.abs_diff(at) < RETRY;
            if waiting.rules.is_empty() || waiting.refused_at.is_some_and(is_too_soon) {
                return;
            }
            waiting.refused_at = None;
            std::mem::take(&mut waiting.rules).into_iter()
        };
        let (mut stored, mut refused) = (Vec::new(), Vec::new());
        // One transaction: a start has hundreds of them.
        let done = conn.transaction(|conn| {
            let mut in_a_row = 0;
            while in_a_row < MOST_REFUSED
                && let Some((hash, rule)) = rules.next()
            {
                if store(conn, &rule, now).is_ok() {
                    in_a_row = 0;
                    stored.push((hash, rule));
                } else {
                    in_a_row += 1;
                    refused.push((hash, rule));
                }
            }
            Ok(())
        });
        if done.is_err() {
            refused.append(&mut stored);
        }
        if refused.is_empty() {
            return;
        }
        let mut waiting = lock(&self.0);
        let newer = std::mem::take(&mut waiting.rules);
        waiting.rules = rules.chain(newer).collect();
        // behind those that were not tried, which may be fine
        for (hash, rule) in refused {
            waiting.rules.entry(hash).or_insert(rule);
        }
        waiting.refused_at = Some(now);
    }
}

fn store(conn: Db<'_>, rule: &Identified, now: i64) -> Result<usize, Refused> {
    let Identified {
        definition,
        hash,
        place,
        author: _,
    } = rule;
    let (rule, lookup) = (&definition.rule, &definition.lookup);
    let [alarm, template] = [!rule.template, rule.template].map(|is_so| only_if(is_so, &rule.name));
    let [calculation, warning, critical] = [&rule.calculation, &rule.warning, &rule.critical]
        .map(|expression| expression.as_ref().map_or(&b""[..], Expression::source));
    let delay = rule.delay.text();
    let options = only_if(rule.no_clear_notification, b"no-clear-notification");
    let repeat = rule.repeat.text();
    let repeat = only_if(definition.custom_repeat, repeat.as_bytes());

    let is_query = rule.after != 0;
    let number_of_query = |number: i32| {
        if is_query {
            Value::number(number)
        } else {
            Value::Null
        }
    };
    // the highest ones, which only the configuration page takes, were never in the table
    let query_options = lookup.options.without_overlapping().0 as i32;

    let values = [
        Value::Id(hash),
        Value::number(now),
        Value::text(alarm),
        Value::text(template),
        Value::text(&rule.on),
        Value::text(&definition.class),
        Value::text(&definition.component),
        Value::text(&definition.kind),
        Value::number(rule.every),
        Value::text(&definition.units),
        Value::text(calculation),
        Value::text(warning),
        Value::text(critical),
        Value::text(&definition.exec),
        Value::text(&definition.recipient),
        Value::text(&rule.info),
        Value::Text(delay.as_bytes()),
        Value::text(options),
        Value::text(repeat),
        Value::text(&rule.host_labels),
        Value::text(only_if(is_query, &lookup.dimensions)),
        Value::text(only_if(is_query, lookup.group.name().as_bytes())),
        number_of_query(query_options),
        number_of_query(rule.after),
        number_of_query(rule.before),
        Value::number(rule.every),
        Value::text(place),
        Value::text(&rule.chart_labels),
        Value::text(&rule.summary),
        Value::number(lookup.comparison.number()),
        Value::Real(lookup.operand),
        Value::text(&lookup.condition),
        Value::number(lookup.dimension_group.number()),
        Value::number(lookup.source.number()),
    ];
    run(conn, STORE, &values)
}

/// Else nothing, which is NULL in the table.
fn only_if(is_so: bool, text: &[u8]) -> &[u8] {
    if is_so { text } else { b"" }
}
