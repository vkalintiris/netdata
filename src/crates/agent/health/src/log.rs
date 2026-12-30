// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs of the nodes in the database: `health_log` has a row for each alert, `health_log_detail` one for each event.
//!
//! Who saves holds the writing connection for all of it, so nobody inserts an event while another one still has its definition.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nd_model::Host;
use nd_sqlite::Conn;
use netdata_health_engine::definition::uuid;
use netdata_health_engine::engine::Status;
use netdata_health_engine::log::{
    Added, Entry, Event, FIRST_OF_ALERTS_D, Last, Log, Numbers, State, Who, flags,
};
use uuid::Uuid;

use crate::Health;
use crate::busy::Db;
use crate::cloud::{self, queues};
use crate::health::lock;
use crate::host::Pinned;
use crate::sql::{Id, Refused, Row, Value, each, each_while, number, run};

/// The tables also have a copy of the alerts of `alerts.d`, for Netdata Cloud. Nothing here cares for them.
macro_rules! not_of_alerts_d {
    ($table:literal) => {
        concat!(" AND ", $table, ".kind IS NOT 1 ")
    };
}
pub(crate) use not_of_alerts_d;

/// Nodes whose logs begin in the same second have the same numbers: the `+` has SQLite search by the transition instead.
const UPDATE: &str = "UPDATE health_log_detail SET updated_by_id = @updated_by, flags = @flags, exec_run_timestamp = @exec_time, \
     exec_code = @exec_code WHERE +unique_id = @unique_id AND alarm_id = @alarm_id AND transition_id = @transaction";

/// A new alert starts without a latest transition: `SET_LATEST` names it once its detail is saved.
const INSERT: &str = "INSERT INTO health_log (host_id, alarm_id, \
     config_hash_id, name, chart, exec, recipient, units, chart_context, chart_name) \
     VALUES (@host_id,@alarm_id, @config_hash_id,@name,@chart,@exec,@recipient,@units,@chart_context,\
     @chart_name) ON CONFLICT (host_id, alarm_id) DO UPDATE \
     SET alarm_id = excluded.alarm_id RETURNING health_log_id";

const INSERT_DETAIL: &str = "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, \
     updated_by_id, updates_id, when_key, duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, \
     info, exec_code, new_status, old_status, delay, new_value, old_value, last_repeat, transition_id, global_id, summary) \
     VALUES (@health_log_id,@unique_id,@alarm_id,@alarm_event_id,@updated_by_id,@updates_id,@when_key,@duration,\
     @non_clear_duration,@flags,@exec_run_timestamp,@delay_up_to_timestamp, @info,@exec_code,@new_status,@old_status,\
     @delay,@new_value,@old_value,@last_repeat,@transition_id,@global_id,@summary)";

/// The latest transition of an alert only moves forward. Its transitions can be saved out of order, when the database
/// refused one: an older one that comes later leaves it alone. It is set only once the row of the transition exists, so the
/// number that is compared is always there; a pointer to a row that was cleaned
/// up gives way. The numbers begin at the clock and have 32 bits, so this holds until about 2106.
const SET_LATEST: &str = "UPDATE health_log SET last_transition_id = @transition_id, chart_name = @chart_name, \
     config_hash_id = @config_hash_id WHERE health_log_id = @health_log_id \
     AND IFNULL((SELECT hld.unique_id FROM health_log_detail hld \
     WHERE hld.transition_id = health_log.last_transition_id), 0) <= @unique_id";

/// The exit code of a script that the end of the daemon cut off, once its row is loaded. A script that another signal ended has
/// it too: nobody knows either whether it told anyone.
const CUT_OFF: i32 = -1;

/// Whether a script had to tell people that an alert is over, and was cut off by the end of the daemon. Until the row is loaded it
/// has the flag of a script that runs. Nobody knows whether people were told, so they are told again, rather than never.
///
/// An event that a start wrote for an alert of before has the flags and the code of the event that it ended, and that one's status
/// as the old one.
macro_rules! is_end_cut_off {
    () => {
        " ((hld.flags & 0x40 OR hld.exec_code = -1) AND \
         CASE hld.new_status WHEN -2 THEN hld.old_status ELSE hld.new_status END = 1) "
    };
}

const LAST_SENT: &str = concat!(
    "SELECT hld.new_status, hld.old_status FROM health_log hl, health_log_detail hld \
     WHERE hl.host_id = @host_id AND hl.alarm_id = @alarm_id AND hld.unique_id != @unique_id AND hld.flags & 4 \
     AND (@is_raised OR NOT",
    is_end_cut_off!(),
    ") AND hl.health_log_id = hld.health_log_id ORDER BY hld.unique_id DESC LIMIT 1"
);

/// The latest transitions stay, however old they are. An alert whose first transition is not saved yet has none, and a NULL
/// in a `NOT IN` list would make it match nothing. No later transition updates a reminder, which has a `last_repeat`: only the
/// latest one is kept.
///
/// Of an alert that is still raised, or whose end is not decided, the row stays that says what people were told last: without it they
/// would not hear of the end. Once it is over the row goes with the others: else one that is raised again after years would count
/// as told, if nobody hears of its end (`no-clear-notification`).
const CLEAN: &str = concat!(
    "DELETE FROM health_log_detail WHERE health_log_id IN \
     (SELECT health_log_id FROM health_log WHERE host_id = @host_id) AND when_key < @oldest \
     AND (updated_by_id <> 0 OR last_repeat <> 0) AND transition_id NOT IN \
     (SELECT last_transition_id FROM health_log hl WHERE hl.host_id = @host_id AND hl.last_transition_id IS NOT NULL) \
     AND unique_id NOT IN (SELECT MAX(hld.unique_id) FROM health_log hl, health_log_detail hld, health_log_detail last \
     WHERE hl.host_id = @host_id AND last.transition_id = hl.last_transition_id \
     AND (last.new_status IN (3, 4) OR NOT last.flags & 1) \
     AND hld.health_log_id = hl.health_log_id AND hld.flags & 4 AND NOT",
    is_end_cut_off!(),
    "GROUP BY hld.health_log_id)"
);

const NODES: &str = "SELECT host_id, hostname FROM host";

/// A chart without a name leaves all alerts of its node: `NOT IN` a list with a NULL is never true.
const END_CHARTS: &str = concat!(
    "DELETE FROM health_log WHERE host_id = @host_id AND chart NOT IN \
     (SELECT type||'.'||id FROM chart WHERE host_id = @host_id)",
    not_of_alerts_d!("health_log")
);

const LAST_STATUSES: &str = concat!(
    "SELECT hld.new_status, hld.unique_id, hld.alarm_id, hld.alarm_event_id, hld.transition_id FROM health_log hl, ",
    "health_log_detail hld WHERE hl.host_id = @host_id AND hl.last_transition_id = hld.transition_id",
    not_of_alerts_d!("hl"),
);

const LAST_NUMBER: &str = "SELECT MAX(hld.unique_id) FROM health_log_detail hld, health_log hl \
     WHERE hl.host_id = @host_id AND hl.health_log_id = hld.health_log_id";

const REMOVE: &str = "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, updated_by_id, updates_id, when_key, \
     duration, non_clear_duration, flags, exec_run_timestamp, delay_up_to_timestamp, info, exec_code, new_status, old_status, \
     delay, new_value, old_value, last_repeat, transition_id, global_id, summary) \
     SELECT health_log_id, @max_unique_id, @alarm_id, @alarm_event_id, 0, @unique_id, @now, 0, 0, flags, \
     exec_run_timestamp, @now, info, exec_code, -2, \
     new_status, delay, NULL, new_value, 0, @transition_id, @now_us, summary FROM health_log_detail \
     WHERE unique_id = @unique_id AND transition_id = @last_transition_id RETURNING health_log_id, old_status";

const REPLACE_REMOVED: &str = "UPDATE health_log_detail SET flags = flags | @flag, updated_by_id = @updated_by WHERE \
     unique_id = @unique_id AND transition_id = @transition_id";

const SET_REMOVED: &str = "UPDATE health_log SET last_transition_id = @transition WHERE alarm_id = @alarm_id AND \
     last_transition_id = @prev_trans AND host_id = @host_id";

/// Only alerts whose rule is known. The order of the rows is that of the log in memory.
const LOAD: &str = concat!(
    "SELECT hld.unique_id, hld.alarm_id, hld.alarm_event_id, hl.config_hash_id, hld.updated_by_id, ",
    "hld.updates_id, hld.when_key, hld.duration, hld.non_clear_duration, hld.flags, hld.exec_run_timestamp, ",
    "hld.delay_up_to_timestamp, hl.name, hl.chart, hld.exec_code, hld.new_status, hld.old_status, hld.delay, ",
    "hld.new_value, hld.old_value, hld.last_repeat, hld.transition_id, hld.global_id ",
    "FROM health_log hl, alert_hash ah, health_log_detail hld ",
    "WHERE hl.config_hash_id = ah.hash_id and hl.host_id = @host_id and hl.last_transition_id = hld.transition_id",
    not_of_alerts_d!("hl"),
);

/// The highest numbers of an alert and of an event, whether or not `LOAD` finds them. An Agent that did not know the alerts of
/// `alerts.d` went on with their numbers, which begin at `@first`.
const LAST_NUMBERS: &str = concat!(
    "SELECT (SELECT MAX(alarm_id) FROM health_log WHERE host_id = @host_id AND alarm_id < @first",
    not_of_alerts_d!("health_log"),
    "), (SELECT MAX(hld.unique_id) FROM health_log hl, health_log_detail hld WHERE hl.host_id = @host_id ",
    "AND hl.health_log_id = hld.health_log_id",
    not_of_alerts_d!("hl"),
    ")",
);

const FIND: &str = concat!(
    "SELECT alarm_id, health_log_id FROM health_log WHERE host_id = @host_id AND chart = @chart AND name = @name",
    not_of_alerts_d!("health_log"),
);

const NEXT_EVENT: &str = "SELECT MAX(alarm_event_id)+1 FROM health_log_detail WHERE health_log_id = @health_log_id AND alarm_id = @alarm_id";

/// The log of a node.
#[derive(Default)]
pub(crate) struct NodeLog {
    pub(crate) node: Id,
    log: Mutex<Log>,
    /// Events that still have to be saved. Until then the tables are behind the log.
    waiting: AtomicUsize,
    /// Entries whose row the database refused, by number.
    refused: Mutex<BTreeMap<u32, Arc<Entry>>>,
}

/// So many entries that the database refused are kept for a node. When there are more, the oldest never get a row.
pub(crate) const MOST_REFUSED: usize = 10_000;

/// So many alerts of before are ended in one transaction, and so many entries saved.
const AT_ONCE: usize = 500;

/// An entry to save, its log, and the node that has the log, unless that is gone.
pub(crate) type Unsaved<'a> = (&'a NodeLog, Option<Pinned<'a>>, &'a Arc<Entry>);

/// The last event that the database has of an alert.
struct Before {
    entry: i64,
    alert: i64,
    event: i64,
    transition: Id,
}

/// What the log knew about an alert when it was asked.
#[derive(Clone, Copy)]
pub(crate) enum Found {
    /// It is in memory: it can have more events by now, or be gone.
    InMemory,
    InDatabase(Numbers),
    Nowhere,
}

/// An event from outside a pass, for the health thread to save.
pub(crate) struct Waiting {
    log: Arc<NodeLog>,
    added: Added,
}

pub(crate) fn problem(node: &str, what: &str) {
    tracing::error!("HEALTH [{node}]: Got {what}. Ignoring it.");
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
    pub(crate) fn new(node: Id) -> Self {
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
    /// get such an event first. Returns the entries whose alert is gone and whose message is not decided. `Err` if it is to be
    /// called again: the database is locked, and not for long yet.
    pub(crate) fn load(
        &self,
        node: Pinned<'_>,
        retention: u32,
    ) -> Result<Vec<Arc<Entry>>, Refused> {
        let health = node.health;
        let name = node.name();
        let (mut entries, mut errors) = (Vec::new(), 0_usize);
        let mut last = Last::default();
        let read = health.with_database(|conn| {
            // only an event with its definition is read
            health.definitions.save(conn, health.clock());
            Ok(())
        });
        let read = read.and_then(|()| self.end_alerts(node, &name));
        let read = read.and_then(|()| {
            health.with_reader(|conn| {
                each_while(conn, LOAD, &[Value::Id(&self.node)], |row| {
                    match loaded(row) {
                        Ok(entry) => entries.push(entry),
                        Err(what) => {
                            errors += 1;
                            problem(&name, what);
                        }
                    }
                    #[cfg(test)]
                    health.probe.load(health);
                    health.is_running()
                })?;
                let values = [Value::Id(&self.node), Value::number(FIRST_OF_ALERTS_D)];
                each(conn, LAST_NUMBERS, &values, |row| {
                    last = Last {
                        alert: row.number(0) as u32,
                        entry: row.number(1) as u32,
                    }
                })
            })
        });
        if read.is_err() && health.busy.is_for_now() {
            return Err(Refused);
        }
        let count = entries.len();
        if errors != 0 || read.is_err() {
            tracing::warn!(
                "[{name}]: Table health_log, loaded {count} alarm entries, errors in {errors} entries."
            );
        } else {
            tracing::debug!("[{name}]: Table health_log, loaded {count} alarm entries.");
        }
        let clock = health.clock();
        let mut log = lock(&self.log);
        let undecided = log.load(entries, last, clock);
        log.forget_old(clock, retention.into());
        Ok(undecided)
    }

    /// Gives each alert that the database does not have as removed such an event. Those of a part are written at once, and others
    /// get the writing connection between two parts.
    fn end_alerts(&self, node: Pinned<'_>, name: &str) -> Result<(), Refused> {
        let health = node.health;
        let mut alerts = Vec::new();
        health.with_reader(|conn| {
            each(conn, LAST_STATUSES, &[Value::Id(&self.node)], |row| {
                let Some(transition) = row.id(4) else {
                    return problem(name, "invalid transition id while checking removed alerts");
                };
                if row.number(0) != Status::Removed as i64 {
                    alerts.push(Before {
                        entry: row.number(1),
                        alert: row.number(2),
                        event: row.number(3),
                        transition,
                    });
                }
            })
        })?;
        for part in alerts.chunks(AT_ONCE) {
            health.with_database(|conn| {
                conn.transaction(|conn| {
                    let mut entry =
                        number(conn, LAST_NUMBER, &[Value::Id(&self.node)])?.unwrap_or(0);
                    for last in part {
                        entry = entry.saturating_add(1);
                        self.end_alert(conn, node, last, entry)?;
                    }
                    Ok(())
                })
            })?;
        }
        Ok(())
    }

    fn end_alert(
        &self,
        conn: Db<'_>,
        node: Pinned<'_>,
        last: &Before,
        entry: i64,
    ) -> Result<(), Refused> {
        if last.alert == 0 || last.event == 0 || last.entry == 0 {
            return Ok(());
        }
        let transition = Uuid::new_v4().into_bytes();
        let now_us = node.health.clock_us();
        let now = (now_us / 1_000_000) as i64;
        let values = [
            Value::number(entry),
            Value::number(last.alert),
            Value::number(last.event.saturating_add(1)),
            Value::number(last.entry),
            Value::number(now),
            Value::Id(&transition),
            Value::number(now_us as i64),
            Value::Id(&last.transition),
        ];
        let mut removed = None;
        each(conn, REMOVE, &values, |row| {
            removed = Some((row.number(0), row.number(1) as i32));
        })?;
        let Some((row, old_status)) = removed else {
            return Ok(());
        };
        let values = [
            Value::number(flags::UPDATED),
            Value::number(entry),
            Value::number(last.entry),
            Value::Id(&last.transition),
        ];
        run(conn, REPLACE_REMOVED, &values)?;
        let values = [
            Value::Id(&transition),
            Value::number(last.alert),
            Value::Id(&last.transition),
            Value::Id(&self.node),
        ];
        run(conn, SET_REMOVED, &values)?;
        let queued = cloud::Event {
            row,
            entry,
            alert: last.alert as u32,
            transition,
            old_status,
            status: Status::Removed as i32,
            when: now,
        };
        queues::queue(conn, node, &queued)
    }

    pub(crate) fn find(&self, health: &Health, who: &Who<'_>) -> Found {
        if lock(&self.log).find(who).is_some() {
            return Found::InMemory;
        }
        let (mut alert, mut next_event) = (0, 0);
        // The log of the daemon has why it failed; then the alert is taken for a new one.
        let _ = health.with_database(|conn| {
            let mut row = 0;
            let values = [
                Value::Id(&self.node),
                Value::text(who.chart),
                Value::text(who.name),
            ];
            each(conn, FIND, &values, |found| {
                (alert, row) = (found.number(0), found.number(1));
            })?;
            if alert != 0 {
                let values = [Value::number(row), Value::number(alert)];
                // as in C, the number of the alert if there is no event of it
                next_event = number(conn, NEXT_EVENT, &values)?.unwrap_or(alert);
            }
            Ok(())
        });
        let (mut alert, mut next_event) = (alert as u32, event_number(next_event));
        // the database does not have those that wait yet: two events would get one number
        if self.waiting.load(Ordering::Acquire) != 0 {
            let log = lock(&self.log);
            let is_it = |event: &Event| {
                *event.name == *who.name
                    && *event.chart == *who.chart
                    && (alert == 0 || event.alert == alert)
            };
            let mut events = log.entries().rev().map(|entry| &entry.event);
            if let Some(last) = events.find(|event| is_it(event)) {
                (alert, next_event) = (last.alert, next_event.max(last.event.wrapping_add(1)));
            }
        }
        if alert == 0 {
            return Found::Nowhere;
        }
        Found::InDatabase(Numbers { alert, next_event })
    }

    /// The numbers of an alert that is about to be made, and whether it is a new one. `found` may be from before.
    pub(crate) fn identify(
        &self,
        health: &Health,
        who: &Who<'_>,
        mut found: Found,
    ) -> (Numbers, bool) {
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
            found = self.find(health, who);
        }
    }

    /// An alert is made with the number of a new one.
    pub(crate) fn take_number(&self) {
        lock(&self.log).take_number();
    }

    /// The status in the last message that was sent before the entry. `Err` if the database did not say.
    ///
    /// An alert that was raised at the last stop, and is raised now, is told again: then this is `REMOVED`. But people do not
    /// have to hear again that an alert is over.
    pub(crate) fn last_sent(
        &self,
        health: &Health,
        entry: &Entry,
    ) -> Result<Option<Status>, Refused> {
        // The tables can have it wrong: they can have refused the row, or the note that it was sent.
        let since_start = lock(&self.log).last_sent(entry.event.alert, entry.event.number);
        if since_start.is_some() {
            return Ok(since_start);
        }
        let values = [
            Value::Id(&self.node),
            Value::number(entry.event.alert),
            Value::number(entry.event.number),
            // people may have heard that it was over
            Value::number(entry.event.status.is_raised()),
        ];
        let mut last = None;
        health.with_database(|conn| {
            each(conn, LAST_SENT, &values, |row| {
                last = Some((status_of(row.number(0)), status_of(row.number(1))));
            })
        })?;
        Ok(last.map(|(status, before)| {
            if status == Status::Removed && entry.event.status == Status::Clear {
                before
            } else {
                status
            }
        }))
    }

    /// Saves an entry, or what has changed of it. If the database refuses it, `save_refused` does it later. `node` has the log. Once
    /// it is gone, Netdata Cloud is not told.
    pub(crate) fn save(&self, health: &Health, node: Option<Pinned<'_>>, entry: &Arc<Entry>) {
        let saved = health.with_database(|conn| {
            health.definitions.save(conn, health.clock());
            self.try_save(conn, node, entry)
        });
        let number = entry.event.number;
        // a reminder is not in the log: the history can do without its row
        if saved.is_ok() || entry.event.last_repeat != 0 {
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
            self.save(node.health, Some(node), &entry);
            if lock(&self.refused).contains_key(&entry.event.number) {
                return;
            }
        }
    }

    fn try_save(
        &self,
        conn: Db<'_>,
        node: Option<Pinned<'_>>,
        entry: &Entry,
    ) -> Result<(), Refused> {
        let state = entry.now();
        if state.flags & flags::SAVED != 0 {
            return update(conn, &entry.event, &state);
        }
        if conn.transaction(|conn| self.insert(conn, node, &entry.event, &state))? {
            entry.set(flags::SAVED);
        }
        Ok(())
    }

    /// The rows of a new entry, in the transaction of the caller. `false` if it has no texts any more: then there is nothing to say.
    fn insert(
        &self,
        conn: Db<'_>,
        node: Option<Pinned<'_>>,
        event: &Event,
        state: &State,
    ) -> Result<bool, Refused> {
        let Some(texts) = &state.texts else {
            return Ok(false);
        };
        let definition = &texts.rule.definition;
        let values = [
            Value::Id(&self.node),
            Value::number(event.alert),
            Value::Id(&event.hash),
            Value::text(&event.name),
            Value::text(&event.chart),
            Value::text(&definition.exec),
            Value::text(&definition.recipient),
            Value::text(&texts.units),
            Value::text(&texts.context),
            Value::text(&texts.chart_name),
        ];
        let row = number(conn, INSERT, &values)?.ok_or(Refused)?;
        insert_detail(conn, row, event, state)?;
        let values = [
            Value::Id(&event.transition),
            Value::text(&texts.chart_name),
            Value::Id(&event.hash),
            Value::number(row),
            Value::number(event.number),
        ];
        run(conn, SET_LATEST, &values)?;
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
            queues::queue(conn, node, &queued)?;
        }
        Ok(true)
    }

    /// Has an event from outside a pass saved. Who makes or deletes a chart must not wait for the disk.
    pub(crate) fn save_later(self: &Arc<Self>, health: &Health, added: Added) {
        // before anybody can take it
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let log = self.clone();
        lock(&health.waiting).push(Waiting { log, added });
    }

    /// Deletes the entries that are older than the history that the user wants.
    pub(crate) fn clean(&self, health: &Health, retention: u32) {
        let now = health.clock();
        let oldest = now - i64::from(retention);
        let values = [Value::Id(&self.node), Value::number(oldest)];
        // the log of the daemon has what went wrong
        let _ = health.with_database(|conn| run(conn, CLEAN, &values));
        let mut log = lock(&self.log);
        // the same alerts as in `CLEAN`
        let open = log.entries().filter(|entry| {
            let is = entry.flags();
            is & flags::UPDATED == 0
                && (entry.event.status.is_raised() || is & flags::PROCESSED == 0)
        });
        let sent = |entry: &Arc<Entry>| {
            let Event { alert, number, .. } = entry.event;
            let (number, status) = match log.last_sent(alert, number) {
                // before the entry
                Some(status) => (number.wrapping_sub(1), status),
                // either the entry itself, or nothing
                None => (number, log.last_sent(alert, number.wrapping_sub(1))?),
            };
            Some(Event {
                number,
                status,
                when: now,
                ..entry.event.clone()
            })
        };
        let kept: Vec<Event> = open.filter_map(sent).collect();
        log.forget_old(now, retention.into());
        kept.iter().for_each(|event| log.note_sent(event));
    }
}

#[cfg(test)]
impl NodeLog {
    pub(crate) fn set_numbers(&self, first: u32, count: u32) {
        lock(&self.log).set_numbers(first, count);
    }

    /// The oldest first.
    pub(crate) fn entries(&self) -> Vec<Arc<Entry>> {
        lock(&self.log).entries().cloned().collect()
    }
}

/// What can have changed of an entry that has its rows.
fn update(conn: Db<'_>, event: &Event, state: &State) -> Result<(), Refused> {
    let values = [
        Value::number(state.updated_by),
        Value::number(state.flags | flags::SAVED),
        Value::number(state.sent_at),
        Value::number(state.exit_code),
        Value::number(event.number),
        Value::number(event.alert),
        Value::Id(&event.transition),
    ];
    run(conn, UPDATE, &values).map(|_| ())
}

/// The entries of an event: those that it has changed, and itself.
pub(crate) fn entries_of(added: &Added) -> impl Iterator<Item = &Arc<Entry>> {
    added.before.iter().chain([&added.entry])
}

fn insert_detail(conn: Db<'_>, row: i64, event: &Event, state: &State) -> Result<usize, Refused> {
    let no_text: &[u8] = &[];
    let (summary, info) = state
        .texts
        .as_ref()
        .map_or((no_text, no_text), |texts| (&texts.summary, &texts.info));
    let values = [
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
        Value::Real(event.value),
        Value::Real(event.old_value),
        Value::number(event.last_repeat),
        Value::Id(&event.transition),
        Value::number(event.global_id as i64),
        Value::text(summary),
    ];
    run(conn, INSERT_DETAIL, &values)
}

/// The engine counts on from the number of an event. A row of a damaged table must not bring it near the end of `u32`.
fn event_number(number: i64) -> u32 {
    number.clamp(0, i32::MAX.into()) as u32
}

/// An entry from a row of `LOAD`, or what is wrong with it.
fn loaded(row: Row<'_>) -> Result<Entry, &'static str> {
    let id = |column: usize, what: &'static str| match row.id(column) {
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
        event: event_number(row.number(2)),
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
    let mut flags = row.number(9) as u32 | flags::SAVED;
    let mut exit_code = row.number(14) as i32;
    // the script of a message does not survive a restart, and nobody else would clear the flag
    if flags & flags::EXEC_IN_PROGRESS != 0 {
        flags = flags & !flags::EXEC_IN_PROGRESS | flags::EXEC_FAILED;
        exit_code = CUT_OFF;
    }
    let state = State {
        flags,
        updated_by: row.number(4) as u32,
        sent_at: row.number(10),
        exit_code,
        texts: None,
    };
    Ok(Entry::new(event, state))
}

impl Health {
    /// Saves the definitions, and the events from outside a pass. The health thread does it in each round. Returns how many events
    /// there were.
    pub fn save_waiting(&self) -> usize {
        // there may be no event
        self.save_definitions();
        let waiting = std::mem::take(&mut *lock(&self.waiting));
        for part in waiting.chunks(AT_ONCE) {
            // before the database is taken: nobody pins a host under it
            let hosts = self.hosts();
            let mut nodes = HashMap::new();
            for Waiting { log, .. } in part {
                nodes.entry(log.node).or_insert_with(|| {
                    let id = Uuid::from_bytes(log.node);
                    let host = hosts.as_ref().and_then(|hosts| hosts.by_guid(&id));
                    let pin = host.as_ref().and_then(Host::pin)?;
                    let of = self.of_host(&pin);
                    Some((pin, of))
                });
            }
            let entries: Vec<Unsaved<'_>> = part
                .iter()
                .flat_map(|Waiting { log, added }| {
                    let node = nodes.get(&log.node).and_then(Option::as_ref);
                    let node = node.map(|(host, of)| Pinned {
                        health: self,
                        host,
                        of,
                    });
                    entries_of(added).map(move |entry| (&**log, node, entry))
                })
                .collect();
            self.save_together(&entries);
            for Waiting { log, .. } in part {
                log.waiting.fetch_sub(1, Ordering::Release);
            }
        }
        waiting.len()
    }

    /// Saves entries in their order, many in one transaction: a reload has tens of thousands, and a commit for each takes seconds.
    /// What a crash loses is still the latest of them.
    pub(crate) fn save_together(&self, entries: &[Unsaved<'_>]) {
        for part in entries.chunks(AT_ONCE) {
            if self.commit(part).is_err() {
                // one by one, so that only what the database does not take waits
                for (log, node, entry) in part {
                    log.save(self, *node, entry);
                }
            }
        }
    }

    fn commit(&self, entries: &[Unsaved<'_>]) -> Result<(), Refused> {
        self.with_database(|conn| {
            self.definitions.save(conn, self.clock());
            // by node and number: their rows are there for the rest of the transaction
            let mut inserted = HashMap::new();
            conn.transaction(|conn| {
                for (log, node, entry) in entries {
                    let key = (log.node, entry.event.number);
                    let state = entry.now();
                    if state.flags & flags::SAVED != 0 || inserted.contains_key(&key) {
                        update(conn, &entry.event, &state)?;
                    } else if log.insert(conn, *node, &entry.event, &state)? {
                        inserted.insert(key, *entry);
                    }
                }
                Ok(())
            })?;
            // while the connection is held, or another thread could insert one of them again
            inserted.values().for_each(|entry| entry.set(flags::SAVED));
            for (log, _, entry) in entries {
                lock(&log.refused).remove(&entry.event.number);
            }
            Ok(())
        })
    }

    /// The daemon ends: what the database refused gets a last try.
    pub(crate) fn save_refused(&self) {
        self.each_node(|node| node.of.log.save_refused(node));
    }

    pub(crate) fn save_definitions(&self) {
        // the log of the daemon has what went wrong
        let _ = self.with_database(|conn| {
            self.definitions.save(conn, self.clock());
            Ok(())
        });
    }
}

/// Deletes the alerts of the charts that the database does not have any more, for `netdata -W sqlite-alert-cleanup`. `false` if the
/// database refused to say which nodes there are.
pub fn end_deleted_charts(conn: &Conn) -> bool {
    let conn = Db::patient(conn);
    tracing::info!("Alert cleanup running ...");
    let mut nodes = Vec::new();
    let is_read = each(conn, NODES, &[], |row| match row.id(0) {
        Some(node) => {
            let name = row.known_text(1).unwrap_or(b"unknown");
            nodes.push((node, String::from_utf8_lossy(name).into_owned()));
        }
        None => tracing::error!("Alert cleanup: skipping host with invalid host_id"),
    })
    .is_ok();
    for (node, name) in &nodes {
        tracing::info!("Checking host {} ({name})", uuid(*node));
        // the log of the daemon has what went wrong
        let _ = run(conn, END_CHARTS, &[Value::Id(node)]);
    }
    if is_read {
        tracing::info!("Alert cleanup done");
    } else {
        tracing::error!("Failed to check host alerts");
    }
    is_read
}
