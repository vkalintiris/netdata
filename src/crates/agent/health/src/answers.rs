// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of the API about alerts: what they say is read here, and written by `netdata_health_engine::answers`.
//!
//! No lock is held while a [`Sink`] takes a part of an answer: who asks may be slow.

use std::sync::Arc;

use nd_model::Host;
use netdata_health_engine::answers::Sink;
use netdata_health_engine::answers::v1::{Alarms, Alert, Entry, Head, Log, Node, Value};
use netdata_health_engine::engine::{Flags, Status};

use crate::Health;
use crate::log::{not_of_alerts_d, problem};
use crate::node::in_words;
use crate::sql::{self, Refused, Row, each};

mod charts;
mod history;
mod list;

pub use charts::{NodeCounts, ShownAlert};
pub use history::{AlertOfTransition, HistoryQuestion};
pub use list::List;

/// The database did not answer. The log of the daemon has why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoAnswer;

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the metadata database did not answer")
    }
}

impl std::error::Error for NoAnswer {}

impl From<Refused> for NoAnswer {
    fn from(_: Refused) -> Self {
        Self
    }
}

/// Which alerts `/api/v1/alarm_count` counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counted {
    Raised,
    With(Status),
}

/// The entries of a node from the database, the newest first, also those of rules that are not known any more.
macro_rules! entries {
    ($condition:literal) => {
        concat!(
            "SELECT hld.unique_id, hld.alarm_id, hld.alarm_event_id, hl.config_hash_id, hld.updated_by_id, hld.updates_id, \
             hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, \
             hld.delay_up_to_timestamp, hl.name, hl.chart, hl.exec, hl.recipient, ah.source, \
             hl.units, hld.info, hld.exec_code, hld.new_status, hld.old_status, hld.delay, hld.new_value, hld.old_value, \
             hld.last_repeat, ah.class, ah.component, ah.type, hl.chart_context, hld.transition_id, hld.summary \
             FROM health_log hl, health_log_detail hld LEFT JOIN alert_hash ah ON ah.hash_id = hl.config_hash_id WHERE \
             hl.health_log_id = hld.health_log_id AND hl.host_id = @host_id AND hld.unique_id > @after ",
            not_of_alerts_d!("hl"),
            $condition,
            " ORDER BY hld.unique_id DESC LIMIT @limit"
        )
    };
}

const ENTRIES: &str = entries!("");
const ENTRIES_OF_CHART: &str = entries!("AND hl.chart = @chart");

impl Health {
    /// `/api/v1/alarms`, or `/api/v1/alarms_values`: the raised alerts of a node, or all.
    pub fn alarms<'a>(
        &self,
        host: &Host,
        is_all: bool,
        has_only_values: bool,
        sink: &'a mut Sink<'a>,
    ) {
        let of = self.of_host(host);
        let info = host.info().clone();
        let head = Head {
            last_entry: of.log.last_number(),
            name: info.hostname.as_bytes(),
            is_on: of.life.is_on(),
            now: self.clock(),
        };
        let mut alarms = Alarms::begin(&head, has_only_values, sink);
        for alert in of.alerts.list() {
            let now = alert.now();
            let state = now.state;
            if !is_all && !matches!(state.status, Status::Warning | Status::Critical) {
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
                status: state.status as i32,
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
            alarms.add(&shown, || in_words(state.value, shown.units));
        }
        alarms.end();
    }

    /// `/api/v1/alarm_count`. `contexts` are words: only alerts whose charts have one of these contexts count. Without any text,
    /// all do.
    #[must_use]
    pub fn count_alarms(&self, host: &Host, counted: Counted, contexts: &[u8]) -> usize {
        let words = contexts.split(|byte| b", |".contains(byte));
        let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
        let alerts = self.of_host(host).alerts.list();
        let is_counted = |alert: &&Arc<crate::shown::Picture>| {
            let status = alert.state().status;
            let is_wanted = match counted {
                Counted::Raised => status >= Status::Warning,
                Counted::With(wanted) => status == wanted,
            };
            is_wanted && (contexts.is_empty() || alert.chart.has_one_of(&words))
        };
        alerts.iter().filter(is_counted).count()
    }

    /// `/api/v1/alarm_log`: the entries of a node after this number, the last ones, those of one chart if there is one.
    pub fn alarm_log<'a>(
        &self,
        host: &Host,
        after: i64,
        chart: &[u8],
        sink: &'a mut Sink<'a>,
    ) -> Result<(), NoAnswer> {
        let info = host.info().clone();
        let own_registry_name = self.own_registry_name();
        // also those of a node whose alerts do not run, as they do not while it is not connected
        let settings = &self.settings;
        let head = Node {
            name: info.hostname.as_bytes(),
            timezone: info.abbreviated_timezone.as_bytes(),
            utc_offset: info.utc_offset,
            script: &settings.script,
            recipient: &settings.recipient,
            user_directory: &settings.user_directory,
            registry_hostname: &own_registry_name,
        };
        let mut log = Log::begin(&head, sink);
        let mut visit = |row: Row<'_>| match entry_of(row) {
            Ok(entry) => log.add(&entry),
            Err(what) => problem(&info.hostname, what),
        };
        let host = sql::Value::Id(host.machine_guid.as_bytes());
        let after = sql::Value::number(after);
        let limit = sql::Value::number(settings.log_entries);
        let answered = self.with_reader(|conn| {
            if chart.is_empty() {
                each(conn, ENTRIES, &[host, after, limit], &mut visit)
            } else {
                let chart = sql::Value::text(chart);
                each(
                    conn,
                    ENTRIES_OF_CHART,
                    &[host, after, chart, limit],
                    &mut visit,
                )
            }
        });
        log.end();
        Ok(answered?)
    }
}

/// `Err` says what is wrong with the row.
fn entry_of(row: Row<'_>) -> Result<Entry<'_>, &'static str> {
    const UNITS: usize = 17;

    // as SQLite does it for C
    let number = |column| row.number(column) as i32;
    let value = |column| {
        (!row.is_null(column)).then(|| {
            let number = row.real(column);
            let text = in_words(number, row.text(UNITS));
            Value { number, text }
        })
    };
    let transition = row.id(30);
    if transition.is_none() && !row.is_null(30) {
        return Err("invalid transition id while exporting health log");
    }
    Ok(Entry {
        number: row.number(0),
        alert: row.number(1),
        event: row.number(2),
        hash: row.id(3),
        transition,
        name: row.text(12),
        chart: row.text(13),
        context: row.text(29),
        class: row.known_text(26),
        component: row.known_text(27),
        kind: row.known_text(28),
        flags: row.number(9) as u32,
        sent_at: row.number(10),
        exit_code: number(19),
        exec: row.known_text(14),
        recipient: row.known_text(15),
        source: row.known_text(16),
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
