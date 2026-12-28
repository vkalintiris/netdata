// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the log of transitions for the API, with a connection of its own: a run of the rules goes on meanwhile.
use crate::{
    cloud::info_of_transition,
    db::{Db, Mode, Value},
    definition::{Definition, text_of},
    interface::DbResult,
    readers,
    store::is_readable,
    transition::Transition,
};
use netdata_alert_rules::settings::Level;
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

const COLUMNS: &str = "SELECT record, sent_ms, exit_code FROM transition";

impl OtherAlerts for Log {
    /// Without the beginnings, unless it is one that is named.
    fn transitions(&self, which: &Which<'_>, visit: &mut dyn FnMut(history::Transition<'_>)) {
        match which {
            Which::Of {
                nodes,
                after,
                before,
                context,
                alert,
            } => {
                let us = |seconds: i64| seconds.wrapping_mul(1000).saturating_mul(1000);
                let ids = [*after, *before].map(|seconds| Value::Number(us(seconds)));
                let sql = format!("{COLUMNS} WHERE id BETWEEN ? AND ? ORDER BY id DESC");
                let is_text =
                    |text: &str, wanted: &[u8]| wanted.is_empty() || text.as_bytes() == wanted;
                read(&sql, ids.into(), |transition, node, sent| {
                    if !transition.is_beginning()
                        && nodes.contains(node)
                        && is_text(&transition.place.context, context)
                        && is_text(name_of(transition), alert)
                    {
                        visit(shown(transition, *node, sent));
                    }
                });
            }
            Which::One(id) => {
                let sql = format!("{COLUMNS} WHERE uuid = ?");
                let id = Value::Text(Uuid::from_bytes(*id).to_string());
                read(&sql, vec![id], |transition, node, sent| {
                    visit(shown(transition, *node, sent));
                });
            }
        }
    }

    fn definition(&self, id: [u8; 16]) -> Option<definition::Definition> {
        let mut found = None;
        let visit = |[record]: [Value; 1]| {
            if let Value::Text(record) = record
                && let Ok(definition) = serde_json::from_str::<Definition>(&record)
            {
                found = Some(shown_definition(&definition, id));
            }
        };
        let values = vec![Value::Text(Uuid::from_bytes(id).to_string())];
        let _: Result<(), DbResult> = open()?.each(
            "SELECT record FROM definition WHERE uuid = ?",
            values,
            visit,
        );
        found
    }

    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&list::Alert<'_>)) {
        readers::alerts(node, visit);
    }

    fn sums(&self, node: &[u8; 16]) -> Sums {
        readers::sums(node)
    }
}

/// None when there is no database yet, and so no alert.
fn open() -> Option<Db> {
    // C has logged what is wrong.
    is_readable().then(|| Db::open(Mode::Read).ok()).flatten()
}

/// When the script that sent the message ended, or 0, and its exit code.
type Sent = (i64, i32);

/// Gives each transition with its node to `visit`.
fn read(sql: &str, values: Vec<Value>, mut visit: impl FnMut(&Transition, &[u8; 16], Sent)) {
    let _: Option<Result<(), DbResult>> = open().map(|db| {
        db.each(sql, values, |[record, sent_ms, exit_code]| {
            let (Value::Text(record), Value::Number(sent_ms), Value::Number(exit_code)) =
                (record, sent_ms, exit_code)
            else {
                return;
            };
            let Ok(transition) = serde_json::from_str::<Transition>(&record) else {
                return;
            };
            let Ok(node) = Uuid::parse_str(&transition.place.node) else {
                return;
            };
            let sent = (sent_ms, exit_code.try_into().unwrap_or(i32::MAX));
            visit(&transition, node.as_bytes(), sent);
        })
    });
}

fn name_of(transition: &Transition) -> &str {
    text_of(&transition.message.labels, "alertname")
}

pub(crate) fn status_of(level: Level) -> i32 {
    let status = match level {
        Level::Clear => Status::Clear,
        Level::Warning => Status::Warning,
        Level::Critical => Status::Critical,
    };
    status as i32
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
        info: Cow::Owned(info_of_transition(transition).into_bytes()),
        exec: Cow::default(),
        recipient: text(message.notify.as_deref().unwrap_or_default()),
        when,
        duration: transition.duration_ms / 1000,
        raised_for: transition.raised_for_ms / 1000,
        status: status_of(message.to),
        old_status: status_of(message.from),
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
        context: some(&definition.context),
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
