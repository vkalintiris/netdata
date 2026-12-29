// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/log.rs at 5e09cda807. Changed: the trait that health calls is [`OtherAlerts`] of this crate,
// and the database is given.
//! Reads the log of transitions for the API. A run of the rules goes on meanwhile.
use crate::{
    database::{Alerts as Database, Logged},
    definition::{Definition, text_of},
    transition::Transition,
};
use netdata_alert_rules::settings::Level;
use netdata_health_engine::{
    answers::{definition, history, list},
    engine::Status,
    log::flags,
};
use std::{borrow::Cow, collections::HashSet};
use uuid::Uuid;

/// The transitions that a question is about.
pub enum Which {
    /// All of some nodes and of a time in seconds, both ends included, the newest first.
    Of {
        nodes: HashSet<[u8; 16]>,
        after: i64,
        before: i64,
    },
    /// The one with this id.
    One([u8; 16]),
}

/// The alerts of a node in short.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Sums {
    pub clear: u32,
    pub warning: u32,
    pub critical: u32,
    /// Another number when there are other alerts, or their rules say something else.
    pub alerts: u32,
    /// Another number after each transition.
    pub transitions: u32,
}

/// What the alerts of `health.d`, their API and Cloud need of those of `alerts.d`. But for [`stop`](Self::stop), it is
/// called while the caller may hold any lock, and it does not wait for a run of the rules.
pub trait OtherAlerts {
    /// Without a recipient if the rule names none. `goes_on` is asked after each row of the log, and ends it with `false`.
    fn transitions(
        &self,
        which: &Which,
        goes_on: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(history::Transition<'_>),
    );

    fn definition(&self, id: [u8; 16]) -> Option<definition::Definition>;

    /// The alerts of a node as they are now.
    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&list::Alert<'_>));

    /// How many of them there are, and numbers that change with them.
    fn sums(&self, node: &[u8; 16]) -> Sums;

    /// The computer slept: for some time there is no run, and it does not count.
    fn pause(&self);

    /// Stores the state. No run comes after it. It waits for the one that goes on.
    fn stop(&self);
}

pub(crate) fn transitions(
    database: &Database,
    which: &Which,
    goes_on: &dyn Fn() -> bool,
    visit: &mut dyn FnMut(history::Transition<'_>),
) {
    match which {
        Which::Of {
            nodes,
            after,
            before,
        } => {
            let us = |seconds: i64| seconds.wrapping_mul(1000).saturating_mul(1000);
            // The log has what went wrong, here and below.
            let _ = database.transitions(us(*after)..=us(*before), |logged| {
                read(&logged, |transition, node, sent| {
                    if !transition.is_beginning() && nodes.contains(node) {
                        visit(shown(transition, *node, sent));
                    }
                });
                goes_on()
            });
        }
        Which::One(id) => {
            let _ = database.transition(Uuid::from_bytes(*id), |logged| {
                read(&logged, |transition, node, sent| {
                    visit(shown(transition, *node, sent));
                });
            });
        }
    }
}

pub(crate) fn definition(database: &Database, id: [u8; 16]) -> Option<definition::Definition> {
    let record = database.definition(Uuid::from_bytes(id)).ok()??;
    let definition: Definition = serde_json::from_str(&record).ok()?;
    Some(shown_definition(&definition, id))
}

/// When the script that sent the message ended, or 0, and its exit code.
type Sent = (i64, i32);

/// Gives the transition with its node to `visit`, unless it cannot be read.
fn read(logged: &Logged, visit: impl FnOnce(&Transition, &[u8; 16], Sent)) {
    let Ok(transition) = serde_json::from_str::<Transition>(&logged.record) else {
        return;
    };
    let Ok(node) = Uuid::parse_str(&transition.place.node) else {
        return;
    };
    let exit_code = logged.exit_code.try_into().unwrap_or(i32::MAX);
    visit(&transition, node.as_bytes(), (logged.sent_ms, exit_code));
}

fn name_of(transition: &Transition) -> &str {
    text_of(&transition.message.labels, "alertname")
}

pub(crate) fn status_of(level: Level) -> Status {
    match level {
        Level::Clear => Status::Clear,
        Level::Warning => Status::Warning,
        Level::Critical => Status::Critical,
    }
}

/// A rule has labels for the class, the component and the type when its author wants it. The dashboard groups alerts by them.
pub(crate) fn or_other(text: &str) -> &str {
    if text.is_empty() { "Other" } else { text }
}

fn shown<'a>(
    transition: &'a Transition,
    node: [u8; 16],
    (sent_ms, exit_code): Sent,
) -> history::Transition<'a> {
    let Transition { place, message, .. } = transition;
    let text = |text: &'a str| Cow::Borrowed(text.as_bytes());
    let label = |name| text(or_other(text_of(&message.labels, name)));
    // the dashboard shows null as 0
    let number = |value: Option<f64>| value.filter(|value| value.is_finite());
    let when = message.time_ms / 1000;
    let mut is_set = flags::PROCESSED;
    if sent_ms != 0 {
        is_set |= flags::EXEC_RUN;
    }
    if exit_code != 0 {
        is_set |= flags::EXEC_FAILED;
    }
    history::Transition {
        id: transition.id as u64,
        uuid: transition.uuid.into_bytes(),
        node,
        definition: transition.origin.definition.into_bytes(),
        alert: message.alert.into(),
        name: text(name_of(transition)),
        chart: text(&place.chart),
        chart_name: Some(text(&place.chart_name)),
        context: text(&place.context),
        class: label("class"),
        component: label("component"),
        kind: label("type"),
        units: text(&message.unit),
        summary: text(text_of(&message.annotations, "summary")),
        info: Cow::Owned(transition.info().into_bytes()),
        exec: Cow::default(),
        recipient: text(message.notify.as_deref().unwrap_or_default()),
        when,
        duration: transition.duration_ms / 1000,
        raised_for: transition.raised_for_ms / 1000,
        status: status_of(message.to) as i32,
        old_status: status_of(message.from) as i32,
        value: number(transition.shown_value()),
        old_value: number(transition.old_value),
        flags: is_set,
        sent_at: sent_ms / 1000,
        exit_code,
        delay: 0,
        delay_until: when,
    }
}

fn shown_definition(definition: &Definition, id: [u8; 16]) -> definition::Definition {
    let some = |text: &str| Some(text.as_bytes().to_vec());
    let level = |text: &Option<String>| {
        let text = text.as_deref().filter(|text| !text.is_empty());
        text.map(|text| no_tag(text).into_bytes())
    };
    let label = |name| some(or_other(text_of(&definition.labels, name)));
    let annotation = |name| some(text_of(&definition.annotations, name));
    let [warning, critical] = &definition.levels;
    definition::Definition {
        id,
        name: some(&definition.name),
        is_template: true,
        on: some(&definition.context),
        units: some(&definition.unit),
        every: (definition.every_ms / 1000) as i32,
        calculation: some(&no_tag(&definition.expr)),
        warning: level(warning),
        critical: level(critical),
        recipient: some(&definition.notify),
        class: label("class"),
        component: label("component"),
        kind: label("type"),
        info: annotation("description"),
        summary: annotation("summary"),
        ..definition::Definition::default()
    }
}

/// The dashboard shows an expression as HTML, where `a <b` begins a tag.
pub(crate) fn no_tag(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut before = ' ';
    for letter in text.chars() {
        if before == '<' && letter.is_ascii_alphabetic() {
            shown.push(' ');
        }
        shown.push(letter);
        before = letter;
    }
    shown
}
