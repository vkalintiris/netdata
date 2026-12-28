// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs of the nodes in the database: `health_log` has a row for each alert, `health_log_detail` one for each event.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use netdata_agent::services;
use netdata_agent::sql::{Prepared, Row, Statement, Value};
use netdata_health_engine::definition::uuid;
use netdata_health_engine::engine::Status;
use netdata_health_engine::log::{
    Added, Entry, Event, FIRST_OF_ALERTS_D, Last, Log, Numbers, State, Who, flags,
};
use uuid::Uuid;

use crate::cloud;
use crate::definitions;
use crate::entry::{self, Pinned, clock, is_running, lock};
use crate::interface::{self as c, Severity};
use crate::round;

#[cfg(feature = "agent-tests")]
mod agent_tests;

/// The tables also have a copy of the alerts of `alerts.d`, for Netdata Cloud. Nothing here cares for them, but a build without
/// them ends them as its own.
#[cfg(feature = "promql")]
macro_rules! not_of_alerts_d {
    ($table:literal) => {
        concat!(" AND ", $table, ".kind IS NOT 1 ")
    };
}
#[cfg(not(feature = "promql"))]
macro_rules! not_of_alerts_d {
    ($table:literal) => {
        " "
    };
}

pub(crate) use not_of_alerts_d;

const UPDATE: Statement = Statement::often(
    "UPDATE health_log_detail SET updated_by_id = @updated_by, flags = @flags, exec_run_timestamp = @exec_time, \
     exec_code = @exec_code WHERE unique_id = @unique_id AND alarm_id = @alarm_id AND transition_id = @transaction",
);

/// A new alert starts without a latest transition: `SET_LATEST` names it once its detail is saved.
const INSERT: Statement = Statement::often(
    "INSERT INTO health_log (host_id, alarm_id, \
     config_hash_id, name, chart, exec, recipient, units, chart_context, chart_name) \
     VALUES (@host_id,@alarm_id, @config_hash_id,@name,@chart,@exec,@recipient,@units,@chart_context,\
     @chart_name) ON CONFLICT (host_id, alarm_id) DO UPDATE \
     SET alarm_id = excluded.alarm_id RETURNING health_log_id",
);

const INSERT_DETAIL: Statement = Statement::often(
    "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, \
     updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, \
     info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, summary) \
     VALUES (@health_log_id,@unique_id,@alarm_id,@alarm_event_id,@updated_by_id,@updates_id,@when_key,@duration,\
     @non_clear_duration,@flags,@exec_run_timestamp,@delay_up_to_timestamp, @info,@exec_code,@new_status,@old_status,\
     @delay,@new_value,@old_value,@last_repeat,@transition_id,@global_id,@summary)",
);

/// The latest transition of an alert only moves forward. Its transitions can be saved out of order, since METASYNC saves those
/// of made and removed alerts and the health thread its own: an older one that comes later leaves it alone. It is set only
/// once the row of the transition exists, so the number that is compared is always there; a pointer to a row that was cleaned
/// up gives way. The numbers begin at the clock and have 32 bits, so this holds until about 2106.
const SET_LATEST: Statement = Statement::often(
    "UPDATE health_log SET last_transition_id = @transition_id, chart_name = @chart_name, \
     config_hash_id = @config_hash_id WHERE health_log_id = @health_log_id \
     AND IFNULL((SELECT hld.unique_id FROM health_log_detail hld \
     WHERE hld.transition_id = health_log.last_transition_id), 0) <= @unique_id",
);

const LAST_SENT: Statement = Statement::often(
    "SELECT hld.new_status FROM health_log hl, health_log_detail hld \
     WHERE hl.host_id = @host_id AND hl.alarm_id = @alarm_id AND hld.unique_id != @unique_id AND hld.flags & @flags \
     AND hl.health_log_id = hld.health_log_id ORDER BY hld.unique_id DESC LIMIT 1",
);

/// The latest transitions stay, however old they are. An alert whose first transition is not saved yet has none, and a NULL
/// in a `NOT IN` list would make it match nothing. No later transition updates a reminder, which has a `last_repeat`: only the
/// latest one is kept.
const CLEAN: Statement = Statement::new(
    "DELETE FROM health_log_detail WHERE health_log_id IN \
     (SELECT health_log_id FROM health_log WHERE host_id = @host_id) AND when_key < UNIXEPOCH() - @history \
     AND (updated_by_id <> 0 OR last_repeat <> 0) AND transition_id NOT IN \
     (SELECT last_transition_id FROM health_log hl WHERE hl.host_id = @host_id AND hl.last_transition_id IS NOT NULL)",
);

const NODES: Statement = Statement::new("SELECT host_id, hostname FROM host");

/// A chart without a name leaves all alerts of its node: `NOT IN` a list with a NULL is never true.
static END_CHARTS: Statement = Statement::new(concat!(
    "DELETE FROM health_log WHERE host_id = @host_id AND chart NOT IN \
     (SELECT type||'.'||id FROM chart WHERE host_id = @host_id)",
    not_of_alerts_d!("health_log")
));

const LAST_STATUSES: Statement = Statement::new(concat!(
    "SELECT hld.new_status, hld.unique_id, hld.alarm_id, hld.alarm_event_id, hld.transition_id FROM health_log hl, ",
    "health_log_detail hld WHERE hl.host_id = @host_id AND hl.last_transition_id = hld.transition_id",
    not_of_alerts_d!("hl"),
));

const LAST_NUMBER: Statement = Statement::new(
    "SELECT MAX(hld.unique_id) FROM health_log_detail hld, health_log hl \
     WHERE hl.host_id = @host_id AND hl.health_log_id = hld.health_log_id",
);

const REMOVE: Statement = Statement::new(
    "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, \
     duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, \
     delay, new_value, old_value, last_repeat, transition_id, global_id, summary) \
     SELECT health_log_id, @max_unique_id, @alarm_id, @alarm_event_id, 0, @unique_id, UNIXEPOCH(), 0, 0, flags, \
     exec_run_timestamp, UNIXEPOCH(), info, exec_code, -2, \
     new_status, delay, NULL, new_value, 0, @transition_id, NOW_USEC(0), summary FROM health_log_detail \
     WHERE unique_id = @unique_id AND transition_id = @last_transition_id RETURNING health_log_id, old_status",
);

const REPLACE_REMOVED: Statement = Statement::new(
    "UPDATE health_log_detail SET flags = flags | @flag, updated_by_id = @updated_by WHERE \
     unique_id = @unique_id AND transition_id = @transition_id",
);

const SET_REMOVED: Statement = Statement::new(
    "UPDATE health_log SET last_transition_id = @transition WHERE alarm_id = @alarm_id AND \
     last_transition_id = @prev_trans AND host_id = @host_id",
);

/// Only alerts whose rule is known. The order of the rows is that of the log in memory.
const LOAD: Statement = Statement::new(concat!(
    "SELECT hld.unique_id, hld.alarm_id, hld.alarm_event_id, hl.config_hash_id, hld.updated_by_id, ",
    "hld.updates_id, hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, ",
    "hld.delay_up_to_timestamp, hl.name, hl.chart, hld.exec_code, hld.new_status, hld.old_status, hld.delay, ",
    "hld.new_value, hld.old_value, hld.last_repeat, hld.transition_id, hld.global_id ",
    "FROM health_log hl, alert_hash ah, health_log_detail hld ",
    "WHERE hl.config_hash_id = ah.hash_id and hl.host_id = @host_id and hl.last_transition_id = hld.transition_id",
    not_of_alerts_d!("hl"),
));

/// The highest numbers of an alert and of an event, whether or not `LOAD` finds them. An Agent that did not know the alerts of
/// `alerts.d` went on with their numbers, which begin at `@first`.
const LAST_NUMBERS: Statement = Statement::new(concat!(
    "SELECT (SELECT MAX(alarm_id) FROM health_log WHERE host_id = @host_id AND alarm_id < @first",
    not_of_alerts_d!("health_log"),
    "), (SELECT MAX(hld.unique_id) FROM health_log hl, health_log_detail hld WHERE hl.host_id = @host_id ",
    "AND hl.health_log_id = hld.health_log_id",
    not_of_alerts_d!("hl"),
    ")",
));

const FIND: Statement = Statement::new(concat!(
    "SELECT alarm_id, health_log_id FROM health_log WHERE host_id = @host_id AND chart = @chart AND name = @name",
    not_of_alerts_d!("health_log"),
));

const NEXT_EVENT: Statement = Statement::new(
    "SELECT MAX(alarm_event_id)+1 FROM health_log_detail WHERE health_log_id = @health_log_id AND alarm_id = @alarm_id",
);

/// The log of a node.
#[derive(Default)]
pub(crate) struct NodeLog {
    pub(crate) node: [u8; 16],
    log: Mutex<Log>,
    /// Events that METASYNC has to save. Until then the tables are behind the log.
    waiting: AtomicUsize,
    /// Entries whose row the database refused, by number.
    refused: Mutex<BTreeMap<u32, Arc<Entry>>>,
}

/// So many entries that the database refused are kept for a node. When there are more, the oldest never get a row.
const MOST_REFUSED: usize = 10_000;

/// What the log knew about an alert when it was asked.
#[derive(Clone, Copy)]
pub(crate) enum Found {
    /// It is in memory: it can have more events by now, or be gone.
    InMemory,
    InDatabase(Numbers),
    Nowhere,
}

struct Waiting {
    log: Arc<NodeLog>,
    added: Added,
}

/// Events from outside a pass, of all nodes, for METASYNC.
static WAITING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());

/// Two threads can save an entry at once: METASYNC, and the health thread when it has decided its message. Without this, both
/// could insert it, or one an event while the other still has its definition. There is one connection, which runs one statement
/// at a time, so this costs nothing.
static SAVING: Mutex<()> = Mutex::new(());

pub(crate) fn problem(host_name: &[u8], what: &str) {
    let parts = [
        b"HEALTH [",
        host_name,
        b"]: Got ",
        what.as_bytes(),
        b". Ignoring it.",
    ];
    entry::log(c::Severity::Error, &parts);
}

fn status_of(number: i64) -> Status {
    match number {
        -2 => Status::Removed,
        -1 => Status::Undefined,
        1 => Status::Clear,
        3 => Status::Warning,
        4 => Status::Critical,
        _ => Status::Uninitialized,
    }
}

impl NodeLog {
    pub(crate) fn new(node: [u8; 16]) -> Self {
        Self {
            node,
            ..Self::default()
        }
    }

    pub(crate) fn is_waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire) != 0
    }

    pub(crate) fn last_number(&self) -> u32 {
        lock(&self.log).last_number()
    }

    pub(crate) fn supersede(&self) {
        lock(&self.log).supersede();
    }

    /// Forgets all entries but those that the database refused: they get their row when the node is back. Those that somebody still
    /// sends or saves live until then.
    pub(crate) fn clear(&self) {
        lock(&self.log).clear();
    }

    pub(crate) fn note_sent(&self, event: &Event) {
        lock(&self.log).note_sent(event);
    }

    pub(crate) fn forget_finished(&self, now: i64) {
        lock(&self.log).forget_finished(now);
    }

    pub(crate) fn with_numbers(&self, numbers: &[u32]) -> Vec<Arc<Entry>> {
        lock(&self.log).with_numbers(numbers)
    }

    pub(crate) fn add(&self, event: Event, state: State) -> Added {
        lock(&self.log).add(event, state)
    }

    pub(crate) fn repeat(&self, event: Event, state: State) -> Arc<Entry> {
        lock(&self.log).repeat(event, state)
    }

    /// Reads the log of the time before the start. The alerts of then are gone: those that the database does not have as removed
    /// get such an event first. Returns the entries whose alert is gone and whose message is not decided.
    pub(crate) fn load(&self, node: Pinned<'_>, name: &[u8], retention: u32) -> Vec<Arc<Entry>> {
        // only an event with its definition is read
        save_definitions();
        self.end_alerts(node, name);
        let (mut entries, mut errors) = (Vec::new(), 0_usize);
        let _ = LOAD.run_while(&[Value::uuid(&self.node)], |row| {
            match loaded(row) {
                Ok(entry) => entries.push(entry),
                Err(what) => {
                    errors += 1;
                    problem(name, what);
                }
            }
            is_running()
        });
        let severity = if errors == 0 {
            c::Severity::Debug
        } else {
            c::Severity::Warning
        };
        let mut last = Last::default();
        let values = [Value::uuid(&self.node), Value::number(FIRST_OF_ALERTS_D)];
        let _ = LAST_NUMBERS.run(&values, |row| {
            last = Last {
                alert: row.number(0) as u32,
                entry: row.number(1) as u32,
            }
        });
        let count = entries.len();
        let text = format!(
            "]: Table health_log, loaded {count} alarm entries, errors in {errors} entries."
        );
        entry::log(severity, &[b"[", name, text.as_bytes()]);
        let clock = clock();
        let mut log = lock(&self.log);
        let undecided = log.load(entries, last, clock);
        log.forget_old(clock, retention.into());
        undecided
    }

    fn end_alerts(&self, node: Pinned<'_>, name: &[u8]) {
        struct Last {
            entry: i64,
            alert: i64,
            event: i64,
            transition: [u8; 16],
        }
        let mut alerts = Vec::new();
        let _ = LAST_STATUSES.run_while(&[Value::uuid(&self.node)], |row| {
            let Some(transition) = row.uuid(4) else {
                problem(name, "invalid transition id while checking removed alerts");
                return is_running();
            };
            if row.number(0) != Status::Removed as i64 {
                alerts.push(Last {
                    entry: row.number(1),
                    alert: row.number(2),
                    event: row.number(3),
                    transition,
                });
            }
            is_running()
        });
        if alerts.is_empty() {
            return;
        }
        let mut number = 0;
        let _ = LAST_NUMBER.run(&[Value::uuid(&self.node)], |row| number = row.number(0));
        for last in alerts {
            number += 1;
            if last.alert == 0 || last.event == 0 || last.entry == 0 {
                continue;
            }
            let transition = Uuid::new_v4().into_bytes();
            let now = clock();
            let values = [
                Value::number(number),
                Value::number(last.alert),
                Value::number(last.event + 1),
                Value::number(last.entry),
                Value::uuid(&transition),
                Value::uuid(&last.transition),
            ];
            let _ = REMOVE.run(&values, |row| {
                let _ = REPLACE_REMOVED.run_only(&[
                    Value::number(flags::UPDATED),
                    Value::number(number),
                    Value::number(last.entry),
                    Value::uuid(&last.transition),
                ]);
                let _ = SET_REMOVED.run_only(&[
                    Value::uuid(&transition),
                    Value::number(last.alert),
                    Value::uuid(&last.transition),
                    Value::uuid(&self.node),
                ]);
                let queued = cloud::Event {
                    row: row.number(0),
                    entry: number,
                    alert: last.alert as u32,
                    transition,
                    old_status: row.number(1) as i32,
                    status: Status::Removed as i32,
                    when: now,
                };
                cloud::queue(node, &queued);
            });
        }
    }

    pub(crate) fn find(&self, who: &Who<'_>) -> Found {
        if lock(&self.log).find(who).is_some() {
            return Found::InMemory;
        }
        let (mut alert, mut row) = (0, 0);
        let values = [
            Value::uuid(&self.node),
            Value::text(who.chart),
            Value::text(who.name),
        ];
        let _ = FIND.run(&values, |found| {
            (alert, row) = (found.number(0), found.number(1))
        });
        if alert == 0 {
            return Found::Nowhere;
        }
        // as in C, the number of the alert if there is no event of it
        let mut next_event = alert;
        let _ = NEXT_EVENT.run(&[Value::number(row), Value::number(alert)], |found| {
            if !found.is_null(0) {
                next_event = found.number(0);
            }
        });
        Found::InDatabase(Numbers {
            alert: alert as u32,
            next_event: next_event as u32,
        })
    }

    /// The numbers of an alert that is about to be made, and whether it is a new one. `found` may be from before.
    pub(crate) fn identify(&self, who: &Who<'_>, mut found: Found) -> (Numbers, bool) {
        loop {
            {
                let log = lock(&self.log);
                match (log.find(who), found) {
                    (Some(numbers), _) | (None, Found::InDatabase(numbers)) => {
                        return (numbers, false);
                    }
                    (None, Found::Nowhere) => return (log.numbers_of_new(), true),
                    (None, Found::InMemory) => {}
                }
            }
            // It is gone from memory since. The database can have newer events of the alert, from another rule with its name.
            found = self.find(who);
        }
    }

    /// An alert is made with the number of a new one.
    pub(crate) fn take_number(&self) {
        lock(&self.log).take_number();
    }

    /// The status in the last message that was sent before the entry. `Err` if the database did not say.
    pub(crate) fn last_sent(&self, entry: &Entry) -> Result<Option<Status>, ()> {
        // The tables can have it wrong: they can have refused the row, or the note that it was sent.
        let since_start = lock(&self.log).last_sent(entry.event.alert, entry.event.number);
        if since_start.is_some() {
            return Ok(since_start);
        }
        let mut status = None;
        let values = [
            Value::uuid(&self.node),
            Value::number(entry.event.alert),
            Value::number(entry.event.number),
            Value::number(flags::EXEC_RUN),
        ];
        let has_answered = LAST_SENT.run(&values, |row| status = Some(status_of(row.number(0))));
        has_answered.map(|()| status).map_err(|_| ())
    }

    /// Saves an entry, or what has changed of it. If the database refuses it, `save_refused` does it later. `node` has the log. Once
    /// it is gone, Netdata Cloud is not told.
    pub(crate) fn save(&self, node: Option<Pinned<'_>>, entry: &Arc<Entry>) {
        let is_saved = self.try_save(node, entry);
        let number = entry.event.number;
        // a reminder is not in the log: the history can do without its row
        if is_saved || entry.event.last_repeat != 0 {
            lock(&self.refused).remove(&number);
        } else {
            let mut refused = lock(&self.refused);
            refused.insert(number, entry.clone());
            if refused.len() > MOST_REFUSED {
                refused.pop_first();
            }
        }
    }

    /// Tries again what the database refused, the oldest first, until it refuses again.
    pub(crate) fn save_refused(&self, node: Pinned<'_>) {
        loop {
            let Some((_, entry)) = lock(&self.refused).pop_first() else {
                return;
            };
            self.save(Some(node), &entry);
            if lock(&self.refused).contains_key(&entry.event.number) {
                return;
            }
        }
    }

    fn try_save(&self, node: Option<Pinned<'_>>, entry: &Entry) -> bool {
        let saving = lock(&SAVING);
        definitions::save(&saving);
        let (event, state) = (&entry.event, entry.now());
        if state.flags & flags::SAVED != 0 {
            let is_done = UPDATE.run_only(&[
                Value::number(state.updated_by),
                Value::number(state.flags),
                Value::number(state.sent_at),
                Value::number(state.exit_code),
                Value::number(event.number),
                Value::number(event.alert),
                Value::uuid(&event.transition),
            ]);
            return is_done.is_ok();
        }
        let Some(texts) = &state.texts else {
            return true;
        };
        let definition = &texts.rule.definition;
        let values = [
            Value::uuid(&self.node),
            Value::number(event.alert),
            Value::uuid(&event.hash),
            Value::text(&event.name),
            Value::text(&event.chart),
            Value::text(&definition.exec),
            Value::text(&definition.recipient),
            Value::text(&texts.units),
            Value::text(&texts.context),
            Value::text(&texts.chart_name),
        ];
        let mut has_detail = false;
        let is_done = INSERT.run(&values, |row| {
            let row = row.number(0);
            has_detail = insert_detail(row, event, &state);
            if !has_detail {
                return;
            }
            let _ = SET_LATEST.run_only(&[
                Value::uuid(&event.transition),
                Value::text(&texts.chart_name),
                Value::uuid(&event.hash),
                Value::number(row),
                Value::number(event.number),
            ]);
            // in the same transaction: Cloud is told of what is in the tables, and of nothing else
            if let Some(node) = node {
                let queued = cloud::Event {
                    row,
                    entry: event.number.into(),
                    alert: event.alert,
                    transition: event.transition,
                    old_status: event.old_status as i32,
                    status: event.status as i32,
                    when: event.when,
                };
                cloud::queue(node, &queued);
            }
        });
        let is_saved = is_done.is_ok() && has_detail;
        if is_saved {
            entry.set(flags::SAVED);
        }
        is_saved
    }

    pub(crate) fn save_both(&self, node: Option<Pinned<'_>>, added: &Added) {
        for entry in added.before.iter().chain([&added.entry]) {
            self.save(node, entry);
        }
    }

    /// Has an event from outside a pass saved. Who makes or deletes a chart must not wait for the disk.
    pub(crate) fn save_later(self: &Arc<Self>, node: Pinned<'_>, added: Added) {
        if services::metasync_runs() {
            // before METASYNC can take it
            self.waiting.fetch_add(1, Ordering::Relaxed);
            let log = self.clone();
            lock(&WAITING).push(Waiting { log, added });
        } else if round::is_health_thread() && round::may_run() {
            self.save_both(Some(node), &added);
        }
        // else nobody does: health or the Agent stops
    }

    /// For a test: the newest first.
    #[cfg(feature = "agent-tests")]
    pub(crate) fn entries(&self) -> Vec<Arc<Entry>> {
        lock(&self.log).entries().rev().cloned().collect()
    }

    #[cfg(feature = "agent-tests")]
    pub(crate) fn set_numbers(&self, first: u32, count: u32) {
        lock(&self.log).set_numbers(first, count);
    }
}

fn insert_detail(row: i64, event: &Event, state: &State) -> bool {
    let no_text: &[u8] = &[];
    let (summary, info) = state
        .texts
        .as_ref()
        .map_or((no_text, no_text), |texts| (&texts.summary, &texts.info));
    INSERT_DETAIL
        .run_only(&[
            Value::number(row),
            Value::number(event.number),
            Value::number(event.alert),
            Value::number(event.event),
            Value::number(state.updated_by),
            Value::number(event.replaces),
            Value::number(event.when),
            Value::number(event.duration),
            Value::number(event.raised_for),
            Value::number(state.flags),
            Value::number(state.sent_at),
            Value::number(event.due),
            Value::text(info),
            Value::number(state.exit_code),
            Value::number(event.status as i32),
            Value::number(event.old_status as i32),
            Value::number(event.delay),
            Value::real(event.value),
            Value::real(event.old_value),
            Value::number(event.last_repeat),
            Value::uuid(&event.transition),
            Value::number(event.global_id as i64),
            Value::text(summary),
        ])
        .is_ok()
}

/// An entry from a row of `LOAD`, or what is wrong with it.
fn loaded(row: &Row<'_>) -> Result<Entry, &'static str> {
    let id = |column: usize, what: &'static str| match row.uuid(column) {
        Some(id) => Ok(id),
        None if row.is_null(column) => Ok([0; 16]),
        None => Err(what),
    };
    if row.number(0) as u32 == 0 {
        return Err("invalid unique id");
    }
    if row.number(1) as u32 == 0 {
        return Err("invalid alarm id");
    }
    if row.is_null(12) {
        return Err("null name field");
    }
    if row.is_null(13) {
        return Err("null chart field");
    }
    let event = Event {
        number: row.number(0) as u32,
        alert: row.number(1) as u32,
        event: row.number(2) as u32,
        hash: id(3, "invalid config hash id")?,
        replaces: row.number(5) as u32,
        when: row.number(6),
        duration: row.number(7),
        raised_for: row.number(8),
        due: row.number(11),
        name: row.text(12).into(),
        chart: row.text(13).into(),
        status: status_of(row.number(15)),
        old_status: status_of(row.number(16)),
        delay: row.number(17) as i32,
        value: row.real(18),
        old_value: row.real(19),
        last_repeat: row.number(20),
        transition: id(21, "invalid transition id")?,
        global_id: row.number(22) as u64,
    };
    // the script of a message does not survive a restart, and nobody else would clear the flag
    let flags = row.number(9) as u32 & !flags::EXEC_IN_PROGRESS | flags::SAVED;
    let state = State {
        flags,
        updated_by: row.number(4) as u32,
        sent_at: row.number(10),
        exit_code: row.number(14) as i32,
        texts: None,
    };
    Ok(Entry::new(event, state))
}

/// Saves the definitions that the database does not have yet.
pub(crate) fn save_definitions() {
    definitions::save(&lock(&SAVING));
}

/// Saves the definitions and the events from outside a pass, or drops them. Returns how many events there were.
pub(crate) fn save_waiting(is_dropped: bool) -> usize {
    if !is_dropped {
        // there may be no event
        save_definitions();
    }
    let waiting = std::mem::take(&mut *lock(&WAITING));
    for Waiting { log, added } in &waiting {
        if !is_dropped {
            // Before the lock of the save, since it takes others. The node may be gone.
            let host = entry::pin(&log.node);
            log.save_both(host.as_ref().map(Pinned::of_host), added);
        }
        log.waiting.fetch_sub(1, Ordering::Release);
    }
    waiting.len()
}

/// Deletes the alerts of the charts that the database does not have any more, for `netdata -W sqlite-alert-cleanup`.
pub(crate) fn end_deleted_charts() {
    entry::log(Severity::Info, &[b"Alert cleanup running ..."]);
    let end_charts = Prepared::new(&END_CHARTS);
    let is_read = NODES.run(&[], |row| {
        let Some(node) = row.uuid(0) else {
            let text = b"Alert cleanup: skipping host with invalid host_id";
            return entry::log(Severity::Error, &[text]);
        };
        let guid = uuid(node);
        let name = if row.is_null(1) {
            b"unknown"
        } else {
            row.text(1)
        };
        let line = [b"Checking host ", guid.as_bytes(), b" (", name, b")"];
        entry::log(Severity::Info, &line);
        let _ = end_charts.run_only(&[Value::uuid(&node)]);
    });
    let (severity, end): (_, &[u8]) = if is_read.is_ok() {
        (Severity::Info, b"Alert cleanup done")
    } else {
        (Severity::Error, b"Failed to check host alerts")
    };
    entry::log(severity, &[end]);
}

/// Deletes the entries of a node that are older than the history that the user wants, or none when that is 0, not known yet.
pub(crate) fn clean(node: &[u8; 16], log: &NodeLog, retention: u32) {
    if retention == 0 {
        return;
    }
    let _ = CLEAN.run_only(&[Value::uuid(node), Value::number(retention)]);
    let now = clock();
    lock(&log.log).forget_old(now, retention.into());
}
