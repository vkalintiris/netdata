// SPDX-License-Identifier: GPL-3.0-or-later
//! What the versions 2 and 3 of the API say of the past: the changes of the statuses, and the rules as they were.

use std::cell::Cell;

use netdata_agent::sql::{Reader, Row, Statement, Value};
use netdata_health_engine::answers::definition::{self, Definition, Lookup};
use netdata_health_engine::answers::history::{Cursor, Filters, History, Node, Transition};
use netdata_health_engine::answers::{Form, Place, Sink};
use netdata_health_engine::cloud::read_id;
use netdata_health_engine::definition::uuid;
use netdata_health_engine::pattern::Pattern;

use crate::entry;
use crate::interface::Found;
use crate::log::not_of_alerts_d;
use crate::others::{self, Which};
use netdata_agent::log::Priority;

/// The transitions of `health.d`, also those of rules that are not known any more.
macro_rules! transitions {
    ($condition:literal) => {
        concat!(
            "SELECT h.host_id, h.alarm_id, h.config_hash_id, h.name, h.chart, h.chart_name, h.recipient, h.units, h.exec, \
             h.chart_context, d.when_key, d.duration, d.non_clear_duration, d.flags, d.delay_up_to_timestamp, d.info, \
             d.exec_code, d.new_status, d.old_status, d.delay, d.new_value, d.old_value, d.transition_id, d.global_id, \
             ah.class, ah.type, ah.component, d.exec_run_timestamp, d.summary \
             FROM health_log h, health_log_detail d LEFT JOIN alert_hash ah ON ah.hash_id = h.config_hash_id \
             WHERE h.health_log_id = d.health_log_id",
            not_of_alerts_d!("h"),
            $condition
        )
    };
}

/// Those that are not between statuses that say nothing, as when an alert begins and is well. The `+` keeps SQLite from reading all
/// that these nodes ever had, to sort them by time. A name and a context are here only for speed: patterns are looked at later.
const OF_A_TIME: Statement = Statement::new(transitions!(
    "AND (d.new_status > 2 OR d.old_status > 2) AND d.global_id BETWEEN @after AND @before \
     AND +h.host_id IN (SELECT unhex(value, '-') FROM json_each(@nodes)) \
     AND (@name IS NULL OR h.name = @name) AND (@context IS NULL OR h.chart_context = @context) \
     ORDER BY d.global_id DESC"
));

const ONE: Statement = Statement::new(transitions!("AND d.transition_id = @transition"));

/// Also one whose rule is not known any more.
const ALERT_OF_TRANSITION: Statement = Statement::new(concat!(
    "SELECT hld.alarm_id, hl.host_id, hl.chart_context FROM health_log_detail hld, health_log hl \
     WHERE hld.transition_id = @transition_id AND hld.health_log_id = hl.health_log_id",
    not_of_alerts_d!("hl")
));

static DEFINITION: Statement = Statement::new(concat!(
    "SELECT hash_id, alarm, template, on_key, class, component, type, units, calc, families, green, red, warn, crit, exec, \
     to_key, info, delay, options, repeat, host_labels, p_db_lookup_dimensions, p_db_lookup_method, p_db_lookup_options, \
     p_db_lookup_after, p_db_lookup_before, p_update_every, chart_labels, summary, time_group_condition, time_group_value, \
     time_group_options, dims_group, data_source \
     FROM alert_hash ah WHERE ah.hash_id = @hash_id",
    not_of_alerts_d!("ah")
));

/// What `/api/v3/alert_transitions` is asked.
pub(crate) struct Question<'a> {
    /// `None` finds nothing.
    pub(crate) which: Option<Which>,
    /// Of all transitions of a time only those with a context that is in both lists, and with one of these names. The others are
    /// not even counted.
    pub(crate) contexts: [Pattern; 2],
    pub(crate) alerts: Pattern,
    pub(crate) filters: Filters<'a>,
    pub(crate) anchor: u64,
    pub(crate) cursor: Option<Cursor>,
    pub(crate) most: u32,
    /// For the transitions and rules that name none.
    pub(crate) script: &'a [u8],
    pub(crate) recipient: &'a [u8],
    pub(crate) form: Form,
}

/// Writes the members of the answer. No lock is held meanwhile, but SQLite has its own ones. `is_over` says whether nobody waits for
/// the answer any more: then nothing is written, and it returns `false`.
pub(crate) fn history<'a>(
    question: Question<'_>,
    is_over: impl Fn() -> bool,
    node_of: impl Fn(&[u8]) -> Option<Node>,
    place: Place,
    sink: &'a mut Sink<'a>,
) -> bool {
    /// For `alerts.d`. It is not asked for each row: that looks at the clock and at the connection of the client.
    const ROWS: usize = 256;

    let Question {
        mut which,
        contexts,
        alerts,
        filters,
        anchor,
        cursor,
        most,
        script,
        recipient,
        form,
    } = question;
    if let (Some(Which::Of { after, .. }), Some(cursor)) = (&mut which, &cursor) {
        *after = cursor.after;
    }
    let mut history = History::new(filters, script, recipient, anchor, cursor, most);
    let reader = Reader::of_agent();
    // without a node there is none, and the time asked for can be long
    let is_empty = |which: &Which| matches!(which, Which::Of { nodes, .. } if nodes.is_empty());
    if let Some(which) = which.as_ref().filter(|which| !is_empty(which)) {
        let is_wanted = |transition: &Transition<'_>| {
            let has_context = |contexts: &Pattern| contexts.accepts(&transition.context);
            matches!(which, Which::One(_))
                || contexts.iter().all(has_context) && alerts.accepts(&transition.name)
        };
        let (rows, has_ended) = (Cell::new(0), Cell::new(false));
        let is_over = || {
            has_ended.set(is_over());
            has_ended.get()
        };
        let goes_on = || {
            rows.set(rows.get() + 1);
            rows.get() % ROWS != 0 || !is_over()
        };
        let context = contexts.iter().find_map(Pattern::only_name);
        let name = alerts.only_name();
        every_transition(&reader, which, name, context, &is_over, |transition| {
            if is_wanted(transition) {
                history.add(transition);
            }
        });
        if !has_ended.get()
            && let Some(others) = others::get()
        {
            others.transitions(which, &goes_on, &mut |transition| {
                if is_wanted(&transition) {
                    history.add(&transition);
                }
            });
        }
        if has_ended.get() {
            return false;
        }
    }
    let definitions = if form.has_definitions {
        definitions(&reader, &history.definitions())
    } else {
        Vec::new()
    };
    let after = match which {
        Some(Which::Of { after, .. }) => after,
        _ => 0,
    };
    history.write(&definitions, node_of, after, form, place, sink);
    true
}

fn every_transition(
    reader: &Reader,
    which: &Which,
    name: Option<&[u8]>,
    context: Option<&[u8]>,
    is_over: &dyn Fn() -> bool,
    mut visit: impl FnMut(&Transition<'_>),
) {
    let (mut nodes, mut transitions) = (0, 0);
    let visit = |row: &Row<'_>| {
        let Some(node) = row.uuid(0) else {
            nodes += 1;
            return;
        };
        let Some(uuid) = row.uuid(22) else {
            transitions += 1;
            return;
        };
        visit(&transition_of(row, node, uuid));
    };
    // what went wrong is in the log, and what was found before that is shown
    let _ = match which {
        Which::Of {
            nodes,
            after,
            before,
        } => {
            // as in C, also for a time that is far away
            let id = |seconds: &i64| Value::number(seconds.wrapping_mul(1_000_000));
            let nodes: Vec<_> = nodes
                .iter()
                .map(|node| format!("\"{}\"", uuid(*node)))
                .collect();
            let nodes = format!("[{}]", nodes.join(","));
            let nodes = Value::text(nodes.as_bytes());
            let [name, context] = [name, context].map(|text| Value::text(text.unwrap_or_default()));
            let values = [id(after), id(before), nodes, name, context];
            reader
                .prepare(&OF_A_TIME)
                .run_until(&values, is_over, visit)
        }
        Which::One(id) => {
            let one = reader.prepare(&ONE);
            one.run_until(&[Value::uuid(id)], is_over, visit)
        }
    };
    if nodes + transitions > 0 {
        let text = format!(
            "HEALTH: Ignored invalid alert transition rows (host_id={nodes}, transition_id={transitions})."
        );
        entry::log(Priority::Error, &[text.as_bytes()]);
    }
}

fn transition_of<'a>(row: &'a Row<'_>, node: [u8; 16], uuid: [u8; 16]) -> Transition<'a> {
    let text = |column| row.text(column).into();
    let number = |column| row.number(column) as i32;
    // no null in the answer: the dashboard shows it as 0
    let value = |column| {
        let value = (!row.is_null(column)).then(|| row.real(column));
        value.filter(|value| value.is_finite())
    };
    Transition {
        id: row.number(23) as u64,
        uuid,
        node,
        definition: row.uuid(2).unwrap_or_default(),
        alert: row.number(1),
        name: text(3),
        chart: text(4),
        chart_name: (!row.is_null(5)).then(|| text(5)),
        context: text(9),
        class: text(24),
        component: text(26),
        kind: text(25),
        units: text(7),
        summary: text(28),
        info: text(15),
        exec: text(8),
        recipient: text(6),
        when: row.number(10),
        duration: row.number(11),
        raised_for: row.number(12),
        status: number(17),
        old_status: number(18),
        value: value(20),
        old_value: value(21),
        flags: row.number(13) as u32,
        sent_at: row.number(27),
        exit_code: number(16),
        delay: number(19),
        delay_until: row.number(14),
    }
}

/// Those of `health.d`, then those of `alerts.d`.
fn definitions(reader: &Reader, ids: &[[u8; 16]]) -> Vec<Definition> {
    let statement = reader.prepare(&DEFINITION);
    let mut found = Vec::new();
    for id in ids {
        let _ = statement.run(&[Value::uuid(id)], |row| {
            found.extend(definition_of(row));
        });
    }
    if let Some(others) = others::get() {
        found.extend(ids.iter().filter_map(|id| others.definition(*id)));
    }
    found
}

fn definition_of(row: &Row<'_>) -> Option<Definition> {
    let text = |column| (!row.is_null(column)).then(|| row.text(column).to_vec());
    let number = |column| row.number(column) as i32;
    let template = text(2).filter(|name| !name.is_empty());
    Some(Definition {
        id: row.uuid(0)?,
        is_template: template.is_some(),
        // that of a template is in a column of its own
        name: text(1).or(template),
        on: text(3),
        class: text(4),
        component: text(5),
        kind: text(6),
        units: text(7),
        calculation: text(8),
        families: text(9),
        green: text(10),
        red: text(11),
        warning: text(12),
        critical: text(13),
        exec: text(14),
        recipient: text(15),
        info: text(16),
        delay: text(17),
        options: text(18),
        repeat: text(19),
        host_labels: text(20),
        lookup: Lookup {
            dimensions: text(21),
            method: text(22),
            options: number(23) as u32,
            after: number(24),
            before: number(25),
            comparison: row.number(29) as u8,
            // NULL is not 0 here: the condition is about something else than a number
            operand: if row.is_null(30) {
                f64::NAN
            } else {
                row.real(30)
            },
            condition: text(31),
            dimension_group: row.number(32) as u8,
            data_source: row.number(33) as u8,
        },
        every: number(26),
        chart_labels: text(27),
        summary: text(28),
    })
}

/// Writes the members of the answer of `/api/v3/alert_config`, if there is a rule with this id. `recipient` is for one that names
/// none.
pub(crate) fn definition<'a>(
    id: &[u8],
    recipient: &[u8],
    place: Place,
    sink: &'a mut Sink<'a>,
) -> Found {
    let Some(id) = read_id(id) else {
        return Found::No;
    };
    let mut found = None;
    let answered = DEFINITION.run(&[Value::uuid(&id)], |row| found = definition_of(row));
    let found = found.or_else(|| others::get()?.definition(id));
    match found {
        Some(found) => {
            definition::write(&found, recipient, place, sink);
            Found::Yes
        }
        None if answered.is_ok() => Found::No,
        None => Found::Failed,
    }
}

/// Gives the node, the context and the number of the alert that a transition is about to `found`. Those of `alerts.d` are only
/// looked at when there is none of `health.d`.
pub(crate) fn alert_of_transition(
    id: [u8; 16],
    mut found: impl FnMut([u8; 16], &[u8], i64),
) -> bool {
    let mut is_found = false;
    let _ = ALERT_OF_TRANSITION.run(&[Value::uuid(&id)], |row| match row.uuid(1) {
        Some(node) => {
            found(node, row.text(2), i64::from(row.number(0) as i32));
            is_found = true;
        }
        None => entry::log(
            Priority::Error,
            &[b"HEALTH: Got invalid machine guid while looking up alert transition. Ignoring it."],
        ),
    });
    if !is_found && let Some(others) = others::get() {
        others.transitions(&Which::One(id), &|| true, &mut |transition| {
            found(transition.node, &transition.context, transition.alert);
            is_found = true;
        });
    }
    is_found
}
