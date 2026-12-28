// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of the API about alerts: what they say is read here, and written by `netdata_health_engine::answers`.
//!
//! No lock is held while C takes a part of an answer: who asks may be slow.

use netdata_health_engine::answers::Sink;
use netdata_health_engine::answers::v1::{Alarms, Alert, Entry, Head, Log, Node, Value};
use netdata_health_engine::engine::{Flags, Status};

use crate::cloud::Known;
use crate::entry::{self, Pinned};
use crate::log::{not_of_alerts_d, problem};
use crate::messages::{Sender, value_text};
use crate::settings;
use crate::shown::Alerts;
use crate::sql::{self, Row, Statement};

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
        if !is_wanted || !alert.chart.is_active(b"") {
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
        alarms.add(&shown, || value_text(state.value, shown.units));
    }
    alarms.end();
}

/// `/api/v1/alarm_count`: how many alerts have a status. `contexts` are words: an alert is counted once for each that is the
/// context of its chart. Without any text, all contexts count.
pub(crate) fn count_alarms(alerts: &Alerts, status: i32, contexts: &[u8]) -> usize {
    const RAISED: i32 = 2;

    let count = |context: &[u8]| {
        let mut alerts = alerts.list();
        alerts.retain(|alert| {
            let own = alert.now().state.status;
            let is_wanted = if status == RAISED {
                own >= WARNING
            } else {
                own == status
            };
            is_wanted && alert.chart.is_active(context)
        });
        alerts.len()
    };
    if contexts.is_empty() {
        return count(b"");
    }
    let words = contexts.split(|byte| b", |".contains(byte));
    words.filter(|word| !word.is_empty()).map(count).sum()
}

/// The entries of a node from the database, the newest first.
macro_rules! entries {
    ($condition:literal) => {
        concat!(
            "SELECT hld.unique_id, hld.alarm_id, hld.alarm_event_id, hl.config_hash_id, hld.updated_by_id, hld.updates_id, \
             hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, \
             hld.delay_up_to_timestamp, hl.name, hl.chart, hl.exec, hl.recipient, ah.source, \
             hl.units, hld.info, hld.exec_code, hld.new_status, hld.old_status, hld.delay, hld.new_value, hld.old_value, \
             hld.last_repeat, ah.class, ah.component, ah.type, hl.chart_context, hld.transition_id, hld.summary \
             FROM health_log hl, alert_hash ah, health_log_detail hld WHERE hl.config_hash_id = ah.hash_id AND \
             hl.health_log_id = hld.health_log_id AND hl.host_id = @host_id AND hld.unique_id > @after ",
            not_of_alerts_d!("hl"),
            $condition,
            " ORDER BY hld.unique_id DESC LIMIT @limit"
        )
    };
}

const ENTRIES: Statement = Statement::new(entries!(""));
const ENTRIES_OF_CHART: Statement = Statement::new(entries!("AND hl.chart = @chart"));

/// `/api/v1/alarm_log`: the last entries of a node, those of one chart if there is one. Nothing if the database does not answer.
pub(crate) fn alarm_log<'a>(node: Pinned<'_>, after: i64, chart: &[u8], sink: &'a mut Sink<'a>) {
    let known = Known::of(node);
    let Some(sender) = Sender::of_host(node) else {
        return;
    };
    let settings = settings::of(node.of.life.has_settings());
    // SAFETY: nobody changes or frees the texts of the settings.
    let (script, recipient) = unsafe { (settings.script.get(), settings.recipient.get()) };
    let head = Node {
        name: &known.name,
        timezone: &known.timezone,
        utc_offset: known.utc_offset,
        script,
        recipient,
        user_directory: &sender.user_directory,
        registry_hostname: &sender.own_registry_hostname,
    };
    let mut log = Log::begin(&head, sink);
    let mut is_any = false;
    let visit = |row: &Row<'_>| {
        is_any = true;
        match entry_of(row) {
            Ok(entry) => log.add(&entry),
            Err(what) => problem(&known.name, what),
        }
    };
    let host = sql::Value::uuid(node.id());
    let after = sql::Value::number(after);
    let limit = sql::Value::number(settings.log_entries);
    let is_complete = if chart.is_empty() {
        ENTRIES.run(&[host, after, limit], visit)
    } else {
        ENTRIES_OF_CHART.run(&[host, after, sql::Value::text(chart), limit], visit)
    };
    if is_complete || is_any {
        log.end();
    }
}

/// `Err` says what is wrong with the row.
fn entry_of<'a>(row: &'a Row<'_>) -> Result<Entry<'a>, &'static str> {
    const UNITS: usize = 17;

    let text = |column| (!row.is_null(column)).then(|| row.text(column));
    // as SQLite does it for C
    let number = |column| row.number(column) as i32;
    let value = |column| {
        (!row.is_null(column)).then(|| {
            let number = row.real(column);
            let text = value_text(number, row.text(UNITS));
            Value { number, text }
        })
    };
    let hash = row.uuid(3);
    let hash = hash.ok_or("invalid config hash id while exporting health log")?;
    let transition = row.uuid(30);
    if transition.is_none() && !row.is_null(30) {
        return Err("invalid transition id while exporting health log");
    }
    Ok(Entry {
        number: row.number(0),
        alert: row.number(1),
        event: row.number(2),
        hash,
        transition,
        name: row.text(12),
        chart: row.text(13),
        context: row.text(29),
        class: text(26),
        component: text(27),
        kind: text(28),
        flags: row.number(9) as u32,
        sent_at: row.number(10),
        exit_code: number(19),
        exec: text(14),
        recipient: text(15),
        source: text(16),
        units: row.text(UNITS),
        when: row.number(6),
        duration: row.number(7),
        raised_for: row.number(8),
        status: number(20),
        old_status: number(21),
        delay: number(22),
        delay_until: row.number(11),
        replaced_by: number(4) as u32,
        replaces: number(5) as u32,
        value: value(23),
        old_value: value(24),
        last_repeat: row.number(25),
        summary: row.text(31),
        info: row.text(18),
    })
}
