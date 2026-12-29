// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of the API about alerts: what they say is read here, and written by `netdata_health_engine::answers`.
//!
//! No lock is held while C takes a part of an answer: who asks may be slow.

use netdata_database::health::{Event, Id};
use netdata_database::meta;
use netdata_health_engine::answers::Sink;
use netdata_health_engine::answers::v1::{Alarms, Alert, Entry, Head, Log, Node, Value};
use netdata_health_engine::engine::{Flags, Status};

use crate::cloud::Known;
use crate::entry::{self, Pinned};
use crate::log::problem;
use crate::messages::Sender;
use crate::settings;
use crate::shown::Alerts;
use netdata_agent::value_in_words;

pub(crate) mod charts;
pub(crate) mod history;
pub(crate) mod list;

const WARNING: i32 = Status::Warning as i32;
const CRITICAL: i32 = Status::Critical as i32;

/// `/api/v1/alarms`, or `/api/v1/alarms_values`: the raised alerts of a node, or all.
pub(crate) fn alarms<'a>(
    node: Pinned<'_>,
    is_all: bool,
    has_only_values: bool,
    sink: &'a mut Sink<'a>,
) {
    let head = Head {
        last_entry: node.of.log.last_number(),
        name: &node.name(),
        is_on: node.of.life.is_on(),
        now: entry::clock(),
    };
    let mut alarms = Alarms::begin(&head, has_only_values, sink);
    for alert in node.of.alerts.list() {
        let now = alert.now();
        let state = now.state;
        let is_wanted = is_all || matches!(state.status, WARNING | CRITICAL);
        if !is_wanted {
            continue;
        }
        let shown = Alert {
            number: alert.number,
            rule: &alert.config.rule,
            printed: &alert.config.printed,
            chart: &alert.chart.id,
            units: alert.units(),
            summary: alert.summary(&now),
            info: alert.info(&now),
            status: state.status,
            flags: Flags(state.flags),
            value: state.value,
            changed: state.changed,
            updated: state.updated,
            next: state.next,
            after: state.after,
            before: state.before,
            delay: state.last_delay,
            delay_until: state.delay_until,
            last_repeat: state.last_repeat,
            repeats: state.repeats,
        };
        alarms.add(&shown, || value_in_words(state.value, shown.units));
    }
    alarms.end();
}

/// `/api/v1/alarm_count`: how many alerts have a status. `contexts` are words: only alerts whose charts have one of these contexts
/// count. Without any text, all do.
pub(crate) fn count_alarms(alerts: &Alerts, status: i32, contexts: &[u8]) -> usize {
    const RAISED: i32 = 2;

    let words = contexts.split(|byte| b", |".contains(byte));
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let mut alerts = alerts.list();
    alerts.retain(|alert| {
        let own = alert.state().status;
        let is_wanted = if status == RAISED {
            own >= WARNING
        } else {
            own == status
        };
        is_wanted && (contexts.is_empty() || alert.chart.has_one_of(&words))
    });
    alerts.len()
}

/// `/api/v1/alarm_log`: the last entries of a node, those of one chart if there is one. `false` if the database does not answer.
pub(crate) fn alarm_log<'a>(
    node: Pinned<'_>,
    after: i64,
    chart: &[u8],
    sink: &'a mut Sink<'a>,
) -> bool {
    let known = Known::of(node.host());
    let sender = Sender::of(node.host());
    // also those of a node whose alerts do not run, as they do not while it is not connected
    let settings = settings::get();
    // SAFETY: nobody changes or frees the texts of the settings.
    let (script, recipient) = unsafe { (settings.script.get(), settings.recipient.get()) };
    let head = Node {
        name: &known.name,
        timezone: &known.timezone,
        utc_offset: known.utc_offset,
        script,
        recipient,
        user_directory: sender.user_directory,
        registry_hostname: &sender.own_registry_hostname,
    };
    let mut log = Log::begin(&head, sink);
    let chart = (!chart.is_empty()).then_some(chart);
    let answered = meta::of_agent().and_then(|it| {
        it.events(
            node.id(),
            after,
            chart,
            settings.log_entries,
            |event| match entry_of(event) {
                Ok(entry) => log.add(&entry),
                Err(what) => problem(&known.name, what),
            },
        )
    });
    log.end();
    answered.is_ok()
}

/// `Err` says what is wrong with the event.
fn entry_of<'a>(event: &Event<'a>) -> Result<Entry<'a>, &'static str> {
    if event.transition == Id::Bad {
        return Err("invalid transition id while exporting health log");
    }
    let text = Option::unwrap_or_default;
    let units = text(event.units);
    let value = |value: Option<f64>| {
        value.map(|number| {
            let text = value_in_words(number, units);
            Value { number, text }
        })
    };
    Ok(Entry {
        number: event.number,
        alert: event.alert,
        event: event.of_alert,
        hash: event.rule.known(),
        transition: event.transition.known(),
        name: text(event.name),
        chart: text(event.chart),
        context: text(event.context),
        class: event.class,
        component: event.component,
        kind: event.kind,
        flags: event.flags as u32,
        sent_at: event.sent_s,
        exit_code: event.exit_code as i32,
        exec: event.exec,
        recipient: event.recipient,
        source: event.source,
        units,
        when: event.when_s,
        duration: event.duration_s,
        raised_for: event.raised_for_s,
        status: event.status as i32,
        old_status: event.old_status as i32,
        delay: event.delay_s as i32,
        delay_until: event.due_s,
        replaced_by: event.replaced_by as u32,
        replaces: event.replaces as u32,
        value: value(event.value),
        old_value: value(event.old_value),
        last_repeat: event.last_repeat_s,
        summary: text(event.summary),
        info: text(event.info),
    })
}
