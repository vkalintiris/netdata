// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the log of transitions for the API. A run of the rules goes on meanwhile.
use crate::{
    definition::{Definition, text_of},
    entry, readers,
    store::database,
    transition::Transition,
};
use netdata_alert_rules::settings::Level;
use netdata_database::alerts::Logged;
use netdata_health::others::{OtherAlerts, Sums, Which};
use netdata_health_engine::{
    answers::{definition, history, list},
    engine::Status,
    log::flags,
};
use std::borrow::Cow;
use uuid::Uuid;

/// The answers of the API are written by the crate of `health.d`, and this gives it what it does not have.
pub(crate) struct Log;

impl OtherAlerts for Log {
    /// Without the beginnings, unless it is one that is named.
    fn transitions(
        &self,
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
                // The Agent's log has what went wrong, here and below.
                let _ = database().transitions(us(*after)..=us(*before), |logged| {
                    read(&logged, |transition, node, sent| {
                        if !transition.is_beginning() && nodes.contains(node) {
                            visit(shown(transition, *node, sent));
                        }
                    });
                    goes_on()
                });
            }
            Which::One(id) => {
                let _ = database().transition(Uuid::from_bytes(*id), |logged| {
                    read(&logged, |transition, node, sent| {
                        visit(shown(transition, *node, sent));
                    });
                });
            }
        }
    }

    fn definition(&self, id: [u8; 16]) -> Option<definition::Definition> {
        let record = database().definition(Uuid::from_bytes(id)).ok()??;
        let definition: Definition = serde_json::from_str(&record).ok()?;
        Some(shown_definition(&definition, id))
    }

    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&list::Alert<'_>)) {
        readers::alerts(node, visit);
    }

    fn sums(&self, node: &[u8; 16]) -> Sums {
        readers::sums(node)
    }

    #[cfg(feature = "agent-tests")]
    fn tick(&self) {
        // SAFETY: the player of the scenario stops the runs before the hosts go, and holds no lock.
        unsafe { entry::tick() }
    }

    fn pause(&self) {
        entry::pause();
    }

    fn stop(&self) {
        entry::stop();
    }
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
