// SPDX-License-Identifier: GPL-3.0-or-later
//! What the versions 2 and 3 of the API say of the past: the changes of the statuses, and the rules as they were.

use std::cell::{Cell, RefCell};

use netdata_database::health::{Event, Rule, history};
use netdata_database::{Failure, meta};
use netdata_health_engine::answers::definition::{self, Definition, Lookup};
use netdata_health_engine::answers::history::{Cursor, Filters, History, Node, Transition};
use netdata_health_engine::answers::{Form, Place, Sink};
use netdata_health_engine::cloud::read_id;
use netdata_health_engine::pattern::Pattern;

use crate::entry;
use crate::interface::Found;
use crate::others::{self, Which};
use netdata_agent::log::Priority;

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
    let history = RefCell::new(History::new(
        filters, script, recipient, anchor, cursor, most,
    ));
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
        let is_shown = |id: u64, uuid| history.borrow().has_place_for(id, uuid);
        every_transition(which, name, context, &is_over, is_shown, |transition| {
            if is_wanted(transition) {
                history.borrow_mut().add(transition);
            }
        });
        if !has_ended.get()
            && let Some(others) = others::get()
        {
            others.transitions(which, &goes_on, &mut |transition| {
                if is_wanted(&transition) {
                    history.borrow_mut().add(&transition);
                }
            });
        }
        if has_ended.get() {
            return false;
        }
    }
    let mut history = history.into_inner();
    let definitions = if form.has_definitions {
        definitions(&history.definitions())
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

/// Those that `is_shown` does not want have only what is counted.
fn every_transition(
    which: &Which,
    name: Option<&[u8]>,
    context: Option<&[u8]>,
    is_over: &dyn Fn() -> bool,
    is_shown: impl Fn(u64, [u8; 16]) -> bool,
    mut visit: impl FnMut(&Transition<'_>),
) {
    let (mut nodes, mut transitions) = (0, 0);
    let visit = |found: &history::Found<'_, '_>| {
        let (transition, global) = found.place();
        let is_shown = transition
            .known()
            .is_some_and(|uuid| is_shown(global as u64, uuid));
        let event = if is_shown {
            found.whole()
        } else {
            found.counted()
        };
        match (event.node.known(), transition.known()) {
            (None, _) => nodes += 1,
            (_, None) => transitions += 1,
            (Some(node), Some(uuid)) => visit(&transition_of(&event, node, uuid)),
        }
    };
    // as in C, also for a time that is far away
    let global = |seconds: &i64| seconds.wrapping_mul(1_000_000);
    let which = match which {
        Which::Of {
            nodes,
            after,
            before,
        } => history::Which::Of {
            nodes,
            after: global(after),
            before: global(before),
            name,
            context,
        },
        Which::One(id) => history::Which::One(id),
    };
    // what went wrong is in the log, and what was found before that is shown
    let _ = meta::of_agent().and_then(|it| it.history(which, is_over, visit));
    if nodes + transitions > 0 {
        let text = format!(
            "HEALTH: Ignored invalid alert transition rows (host_id={nodes}, transition_id={transitions})."
        );
        entry::log(Priority::Error, &[text.as_bytes()]);
    }
}

fn transition_of<'a>(event: &Event<'a>, node: [u8; 16], uuid: [u8; 16]) -> Transition<'a> {
    let text = |text: Option<&'a [u8]>| text.unwrap_or_default().into();
    // no null in the answer: the dashboard shows it as 0
    let value = |value: Option<f64>| value.filter(|value| value.is_finite());
    Transition {
        id: event.global as u64,
        uuid,
        node,
        definition: event.rule.known().unwrap_or_default(),
        alert: event.alert,
        name: text(event.name),
        chart: text(event.chart),
        chart_name: event.chart_name.map(Into::into),
        context: text(event.context),
        class: text(event.class),
        component: text(event.component),
        kind: text(event.kind),
        units: text(event.units),
        summary: text(event.summary),
        info: text(event.info),
        exec: text(event.exec),
        recipient: text(event.recipient),
        when: event.when_s,
        duration: event.duration_s,
        raised_for: event.raised_for_s,
        status: event.status as i32,
        old_status: event.old_status as i32,
        value: value(event.value),
        old_value: value(event.old_value),
        flags: event.flags as u32,
        sent_at: event.sent_s,
        exit_code: event.exit_code as i32,
        delay: event.delay_s as i32,
        delay_until: event.due_s,
    }
}

/// Those of `health.d`, then those of `alerts.d`.
fn definitions(ids: &[[u8; 16]]) -> Vec<Definition> {
    let mut found = Vec::new();
    for id in ids {
        let stored = stored_definition(id);
        found.extend(stored.ok().flatten());
    }
    if let Some(others) = others::get() {
        found.extend(ids.iter().filter_map(|id| others.definition(*id)));
    }
    found
}

/// Of `health.d`.
fn stored_definition(id: &[u8; 16]) -> Result<Option<Definition>, Failure> {
    let found = meta::of_agent()?.rule(id, false, definition_of)?;
    Ok(found.flatten())
}

fn definition_of(rule: &Rule<'_>) -> Option<Definition> {
    let text = |text: Option<&[u8]>| text.map(<[u8]>::to_vec);
    let template = text(rule.template).filter(|name| !name.is_empty());
    let query = &rule.query;
    Some(Definition {
        id: rule.id.known()?,
        is_template: template.is_some(),
        // that of a template is in a column of its own
        name: text(rule.alarm).or(template),
        on: text(rule.on),
        class: text(rule.class),
        component: text(rule.component),
        kind: text(rule.kind),
        units: text(rule.units),
        calculation: text(rule.calculation),
        families: text(rule.families),
        green: text(rule.green),
        red: text(rule.red),
        warning: text(rule.warning),
        critical: text(rule.critical),
        exec: text(rule.exec),
        recipient: text(rule.recipient),
        info: text(rule.info),
        delay: text(rule.delay),
        options: text(rule.options),
        repeat: text(rule.repeat),
        host_labels: text(rule.host_labels),
        lookup: Lookup {
            dimensions: text(query.dimensions),
            method: text(query.method),
            options: query.options as i32 as u32,
            after: query.after as i32,
            before: query.before as i32,
            comparison: rule.comparison as u8,
            // the condition is about something else than a number
            operand: rule.operand.unwrap_or(f64::NAN),
            condition: text(rule.condition),
            dimension_group: rule.dimension_group as u8,
            data_source: rule.data_source as u8,
        },
        every: rule.update_every as i32,
        chart_labels: text(rule.chart_labels),
        summary: text(rule.summary),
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
    let stored = stored_definition(&id);
    let answered = stored.is_ok();
    let found = stored.ok().flatten();
    match found.or_else(|| others::get()?.definition(id)) {
        Some(found) => {
            definition::write(&found, recipient, place, sink);
            Found::Yes
        }
        None if answered => Found::No,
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
    let alerts = meta::of_agent().and_then(|it| it.alert_of_event(&id));
    for alert in alerts.unwrap_or_default() {
        let Some(node) = alert.node.known() else {
            let text =
                b"HEALTH: Got invalid machine guid while looking up alert transition. Ignoring it.";
            entry::log(Priority::Error, &[text]);
            continue;
        };
        found(node, &alert.context, i64::from(alert.alert as i32));
        is_found = true;
    }
    if !is_found && let Some(others) = others::get() {
        others.transitions(&Which::One(id), &|| true, &mut |transition| {
            found(transition.node, &transition.context, transition.alert);
            is_found = true;
        });
    }
    is_found
}
