// SPDX-License-Identifier: GPL-3.0-or-later
//! The copy of the alerts for Netdata Cloud, in the tables that the alerts of `health.d` have in the database of the Agent. The
//! Agent sends both kinds from there, and Cloud compares one sum for all alerts of a node.
//!
//! The copy is not a log. After each run it is compared with the alerts, and what differs is written and sent. So a crash, a node
//! that Cloud gets to know later and the time that an older Agent ran all end in the right state.
//!
//! For Cloud, an alert is a name and a chart on a node. A row stands for that, and not for one alert: a new alert with the same
//! ones goes on in the row, or the end of the old one would end the new one too.
use crate::{
    db::{Db, Mode, Value},
    definition::text_of,
    entry::for_c,
    interface::{self as c, CloudStatus as Status, DbResult},
    log::no_tag,
    nodes::Nodes,
    place::Place,
    published::{One, Published},
    readers,
    store::Store,
    transition::{Origin, Transition},
};
use netdata_alert_rules::{query::Labels, settings::Level};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
};
use uuid::Uuid;

/// How long the rest of an end waits before the queues are looked at again.
const WAIT_MS: i64 = 10_000;
/// How long an end waits for the first status of an alert of `health.d` that goes on in its place. One without data has none.
const HEIR_WAIT_S: i64 = 60;
/// `RRDCALC_STATUS_UNINITIALIZED`, which no entry of ours has.
const UNINITIALIZED: i64 = 0;
/// The longest context that Cloud takes, in letters.
const LONGEST_CONTEXT: usize = 255;

#[derive(Default)]
pub(crate) struct Cloud {
    /// The nodes that Cloud knew at the last comparison.
    nodes: HashSet<Uuid>,
    /// None before they are read.
    rows: Option<HashMap<Key, Row>>,
    /// Something is left to do, even if no alert changes.
    is_busy: bool,
}

/// Who an alert is for Cloud.
#[derive(Clone, Eq, Hash, PartialEq)]
struct Key {
    node: Uuid,
    name: String,
    chart: String,
}

impl Key {
    fn of(place: &Place, labels: &Labels) -> Self {
        Self {
            node: Uuid::parse_str(&place.node).unwrap_or_default(),
            name: text_of(labels, "alertname").into(),
            chart: place.chart.clone(),
        }
    }
}

/// The last entry of an alert in the tables.
struct Row {
    /// `health_log_id`.
    id: i64,
    /// `alarm_id`: the number of the row for older Agents and for Cloud, not that of the alert.
    alarm: i64,
    /// `unique_id`, which grows with each entry of the row.
    number: i64,
    uuid: Uuid,
    status: Status,
    when_s: i64,
    definition: Uuid,
    /// Since when there is no data, or 0. Only for raised alerts.
    no_data_s: i64,
    /// People want to hear of the end.
    notifies_clear: bool,
}

/// An entry to write.
struct Entry {
    uuid: Uuid,
    status: Status,
    when_s: i64,
    duration_s: i64,
    raised_for_s: i64,
    value: f64,
    old_value: f64,
    summary: String,
    info: String,
    no_data_s: i64,
}

impl Status {
    fn of(level: Level) -> Self {
        match level {
            Level::Clear => Self::Clear,
            Level::Warning => Self::Warning,
            Level::Critical => Self::Critical,
        }
    }

    fn read(number: i64) -> Self {
        let all = [Self::Clear, Self::Warning, Self::Critical];
        let status = all.into_iter().find(|status| status.number() == number);
        status.unwrap_or(Self::Removed)
    }

    fn number(self) -> i64 {
        self as i64
    }

    fn is_raised(self) -> bool {
        matches!(self, Self::Warning | Self::Critical)
    }
}

fn blob(uuid: Uuid) -> Value {
    Value::Bytes(uuid.into_bytes().into())
}

fn text(text: &str) -> Value {
    Value::Text(text.into())
}

fn seconds(ms: i64) -> i64 {
    ms.div_euclid(1000)
}

/// What C writes with `write`.
fn text_of_c(write: impl FnOnce(c::TextVisitor, *mut c_void)) -> String {
    unsafe extern "C" fn take(context: *mut c_void, text: c::Bytes) {
        // SAFETY: the context is `answer` below, and the text is valid for the call.
        unsafe { *context.cast::<String>() = text.text() }
    }
    let mut answer = String::new();
    write(take, (&raw mut answer).cast());
    answer
}

pub(crate) fn info_of_transition(transition: &Transition) -> String {
    // SAFETY: the texts are valid for the call, and `text_of_c` fits its context.
    text_of_c(|write, context| unsafe {
        c::nd_alerts_info_of_transition(&for_c(transition), write, context);
    })
}

fn info_of_alert(one: &One) -> String {
    // SAFETY: as above.
    text_of_c(|write, context| unsafe {
        c::nd_alerts_info_of_alert(&readers::for_c(one), write, context);
    })
}

/// What `transition` says, which made the alert what it is now.
fn entry_of(transition: &Transition, status: Status) -> Entry {
    let message = &transition.message;
    Entry {
        uuid: transition.uuid,
        status,
        when_s: seconds(message.time_ms),
        duration_s: seconds(transition.duration_ms),
        raised_for_s: seconds(transition.raised_for_ms),
        value: transition.shown_value().unwrap_or(f64::NAN),
        old_value: transition.old_value.unwrap_or(f64::NAN),
        summary: text_of(&message.annotations, "summary").into(),
        info: info_of_transition(transition),
        no_data_s: 0,
    }
}

/// The alert as it is now. `transition`: its last one, when that is of this run.
fn entry_of_alert(one: &One, transition: Option<&Transition>) -> Entry {
    let One { alert, shown, .. } = one;
    let status = Status::of(alert.told);
    let mut entry = transition.map_or_else(
        || Entry {
            uuid: shown.transition_uuid,
            status,
            when_s: seconds(shown.changed_ms.unwrap_or_default()),
            duration_s: 0,
            raised_for_s: 0,
            value: shown.value.unwrap_or(f64::NAN),
            old_value: f64::NAN,
            summary: text_of(&alert.annotations, "summary").into(),
            info: info_of_alert(one),
            no_data_s: 0,
        },
        |transition| entry_of(transition, status),
    );
    entry.no_data_s = no_data_s(one);
    if entry.no_data_s != 0 {
        entry.info = info_of_alert(one);
    }
    entry
}

/// A raised alert whose data is missing says so.
fn no_data_s(one: &One) -> i64 {
    let since = one.alert.no_data_since_ms;
    let since = since.filter(|_| one.alert.told > Level::Clear);
    since.map_or(0, seconds)
}

impl Cloud {
    pub(crate) fn is_busy(&self) -> bool {
        self.is_busy
    }

    /// When it has to be called again, if no rule runs before.
    pub(crate) fn next_ms(&self, time_ms: i64) -> Option<i64> {
        self.is_busy.then_some(time_ms + WAIT_MS)
    }

    /// Makes the copy equal to the alerts of now. `transitions`: those of this run. None when no rule ran, and then an alert that
    /// is gone is left to the next one, which knows why.
    pub(crate) fn update(
        &mut self,
        time_ms: i64,
        nodes: &Nodes,
        published: &Published,
        transitions: Option<&[Transition]>,
        store: &Store,
    ) {
        let nodes: HashSet<_> = nodes.in_cloud().collect();
        // The rows of a node can have changed while it was away.
        if !nodes.is_subset(&self.nodes) {
            self.rows = None;
        }
        self.nodes = nodes;
        self.is_busy = false;
        if self.nodes.is_empty() {
            return;
        }
        let result = Db::open(Mode::Agent)
            .and_then(|db| self.compare(&db, time_ms, published, transitions, store));
        // C has told what is wrong.
        if result.is_err() {
            self.rows = None;
            self.is_busy = true;
        }
    }

    fn compare(
        &mut self,
        db: &Db,
        time_ms: i64,
        published: &Published,
        transitions: Option<&[Transition]>,
        store: &Store,
    ) -> Result<(), DbResult> {
        if self.rows.is_none() {
            self.rows = Some(read(db, &self.nodes)?);
        }
        let rows = self.rows.get_or_insert_default();
        let made = transitions.unwrap_or_default().iter();
        let made: HashMap<u32, &Transition> = made.map(|one| (one.message.alert, one)).collect();
        let mut alive = HashSet::new();
        for one in published.alerts().filter(|one| one.is_on_dashboard()) {
            let status = Status::of(one.alert.told);
            let place = &one.shown.place;
            let node = Uuid::parse_str(&place.node).unwrap_or_default();
            // Cloud tells everybody of an end that it knows as one.
            if !self.nodes.contains(&node) || (!status.is_raised() && !one.notifies_clear) {
                continue;
            }
            let key = Key::of(place, &one.alert.labels);
            let last = rows.get_mut(&key);
            let is_same = last
                .as_ref()
                .is_some_and(|row| (row.uuid, row.status) == (one.shown.transition_uuid, status));
            match last {
                Some(row) if is_same => {
                    let now = (one.shown.origin.definition, no_data_s(one));
                    if status.is_raised() && (row.definition, row.no_data_s) != now {
                        define(db, &one.shown.origin, store)?;
                        repeat(db, &key, row, one)?;
                    }
                }
                last => {
                    let made = made.get(&one.alert.id).copied();
                    let made = made.filter(|made| made.uuid == one.shown.transition_uuid);
                    let entry = entry_of_alert(one, made);
                    define(db, &one.shown.origin, store)?;
                    let row = match last {
                        Some(row) => {
                            row.definition = one.shown.origin.definition;
                            row.notifies_clear = one.notifies_clear;
                            row
                        }
                        None => rows.entry(key.clone()).or_insert(create(db, &key, one)?),
                    };
                    describe(db, row, one)?;
                    add(db, &key, row, entry)?;
                }
            }
            alive.insert(key);
        }

        let is_gone = |key: &Key| self.nodes.contains(&key.node) && !alive.contains(key);
        let gone: Vec<_> = rows.keys().filter(|key| is_gone(key)).cloned().collect();
        if gone.is_empty() {
            return Ok(());
        }
        let made: HashMap<Key, &Transition> = transitions
            .unwrap_or_default()
            .iter()
            .map(|one| (Key::of(&one.place, &one.message.labels), one))
            .collect();
        let mut waiting = HashSet::new();
        db.each(
            "SELECT health_log_id FROM alert_queue UNION SELECT health_log_id FROM aclk_queue",
            Vec::new(),
            |[id]| waiting.extend(number(&id)),
        )?;
        for key in gone {
            let Some(row) = rows.get_mut(&key) else {
                continue;
            };
            match heir(db, &key)? {
                Some(Heir::Ready { id, number }) => {
                    delete(db, row.id)?;
                    rows.remove(&key);
                    // Cloud has the status of ours, and the Agent leaves out what is as the last one that this row sent.
                    send_row(&key, id, number);
                    continue;
                }
                Some(Heir::Starts { when_s })
                    if (0..HEIR_WAIT_S).contains(&(seconds(time_ms) - when_s)) =>
                {
                    self.is_busy = true;
                    continue;
                }
                _ => {}
            }
            if row.status.is_raised() {
                if transitions.is_none() {
                    continue;
                }
                let status = match row.notifies_clear {
                    true => Status::Clear,
                    false => Status::Removed,
                };
                match made.get(&key) {
                    Some(made) => add(db, &key, row, entry_of(made, status))?,
                    None => end(db, &key, row, status, seconds(time_ms))?,
                }
            } else if !waiting.contains(&row.id) && is_listening(&key) {
                // Cloud tells nobody of an alert that is removed, so the end of it goes first.
                if row.status == Status::Removed {
                    delete(db, row.id)?;
                    rows.remove(&key);
                    continue;
                }
                end(db, &key, row, Status::Removed, seconds(time_ms))?;
            }
            self.is_busy = true;
        }
        Ok(())
    }
}

fn number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => Some(*number),
        _ => None,
    }
}

fn read(db: &Db, nodes: &HashSet<Uuid>) -> Result<HashMap<Key, Row>, DbResult> {
    // The Agent ended before the first entry was written.
    db.run(
        "DELETE FROM health_log WHERE kind = 1 AND NOT EXISTS (SELECT 1 FROM health_log_detail d \
         WHERE d.health_log_id = health_log.health_log_id AND d.transition_id = health_log.last_transition_id)",
        &[],
    )?;
    let mut rows = HashMap::new();
    let mut unsent = Vec::new();
    db.each(
        "SELECT l.host_id, l.name, l.chart, l.health_log_id, l.alarm_id, d.unique_id, d.transition_id, d.new_status, d.when_key, \
         l.config_hash_id, d.updates_id, h.options IS NULL, v.status FROM health_log l \
         JOIN health_log_detail d ON d.health_log_id = l.health_log_id AND d.transition_id = l.last_transition_id \
         LEFT JOIN alert_hash h ON h.hash_id = l.config_hash_id LEFT JOIN alert_version v ON v.health_log_id = l.health_log_id \
         WHERE l.kind = 1",
        Vec::new(),
        |cells: [Value; 13]| {
            let uuid = |cell: &Value| match cell {
                Value::Bytes(bytes) => Uuid::from_slice(bytes).unwrap_or_default(),
                _ => Uuid::nil(),
            };
            let text = |cell: &Value| match cell {
                Value::Text(text) => text.clone(),
                _ => String::new(),
            };
            let number = |cell: &Value| number(cell).unwrap_or_default();
            let key = Key {
                node: uuid(&cells[0]),
                name: text(&cells[1]),
                chart: text(&cells[2]),
            };
            let row = Row {
                id: number(&cells[3]),
                alarm: number(&cells[4]),
                number: number(&cells[5]),
                uuid: uuid(&cells[6]),
                status: Status::read(number(&cells[7])),
                when_s: number(&cells[8]),
                definition: uuid(&cells[9]),
                no_data_s: number(&cells[10]),
                notifies_clear: number(&cells[11]) != 0,
            };
            if nodes.contains(&key.node) && number(&cells[12]) != row.status.number() {
                unsent.push(key.clone());
            }
            rows.insert(key, row);
        },
    )?;
    // The Agent ended between the entry and the queue. When Cloud has it, the queue knows.
    for key in unsent {
        send(&key, &rows[&key], Status::Clear, false);
    }
    Ok(rows)
}

/// Stores what the rule says, which Cloud asks for by the UUID.
fn define(db: &Db, origin: &Origin, store: &Store) -> Result<(), DbResult> {
    let Some(definition) = store.definition(origin.definition) else {
        return Ok(());
    };
    let label = |name: &str| match text_of(&definition.labels, name) {
        "" => text("Other"),
        label => text(label),
    };
    let level = |level: &Option<String>| match level {
        Some(level) => text(&no_tag(level)),
        // NULL
        None => Value::Real(f64::NAN),
    };
    let every_s = (definition.every_ms / 1000).max(1);
    let values = vec![
        blob(origin.definition),
        text(&definition.name),
        text(&definition.context),
        label("class"),
        label("component"),
        label("type"),
        Value::Text(every_s.to_string()),
        Value::Number(every_s),
        text(&definition.unit),
        text(&no_tag(&definition.expr)),
        level(&definition.levels[0]),
        level(&definition.levels[1]),
        text(&definition.notify),
        text(text_of(&definition.annotations, "summary")),
        text(text_of(&definition.annotations, "description")),
        match definition.notify_clear {
            true => Value::Real(f64::NAN),
            false => text("no-clear-notification"),
        },
        text(&origin.source()),
    ];
    db.run(
        "INSERT INTO alert_hash (hash_id, template, on_key, class, component, type, every, p_update_every, units, calc, warn, crit, \
         to_key, summary, info, options, source, date_updated, kind) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, unixepoch(), 1) \
         ON CONFLICT (hash_id) DO UPDATE SET source = excluded.source, date_updated = excluded.date_updated",
        &[values],
    )
}

/// A row without an entry.
fn create(db: &Db, key: &Key, one: &One) -> Result<Row, DbResult> {
    let (mut id, mut alarm) = (0, 0);
    // An older Agent took these alerts for its own and gave the next numbers to alerts of `health.d`.
    db.each(
        "INSERT INTO health_log (host_id, alarm_id, name, chart, kind) \
         SELECT ?1, 1 + max(?2, ifnull(max(alarm_id), 0)), ?3, ?4, 1 FROM health_log WHERE host_id = ?1 \
         RETURNING health_log_id, alarm_id",
        vec![
            blob(key.node),
            Value::Number(c::FIRST_ALARM.into()),
            text(&key.name),
            text(&key.chart),
        ],
        |[new, number_of_new]| {
            id = number(&new).unwrap_or_default();
            alarm = number(&number_of_new).unwrap_or_default();
        },
    )?;
    Ok(Row {
        id,
        alarm,
        number: 0,
        uuid: Uuid::nil(),
        status: Status::Removed,
        when_s: 0,
        definition: one.shown.origin.definition,
        no_data_s: 0,
        notifies_clear: one.notifies_clear,
    })
}

/// Stores what does not depend on the entry.
fn describe(db: &Db, row: &Row, one: &One) -> Result<(), DbResult> {
    let place = &one.shown.place;
    let context: String = place.context.chars().take(LONGEST_CONTEXT).collect();
    db.run(
        "UPDATE health_log SET config_hash_id = ?, recipient = ?, units = ?, chart_context = ?, chart_name = ? \
         WHERE health_log_id = ?",
        &[vec![
            blob(one.shown.origin.definition),
            text(&one.recipient),
            text(&one.alert.unit),
            Value::Text(context),
            text(&place.chart_name),
            Value::Number(row.id),
        ]],
    )
}

/// Writes the entry and sends it.
fn add(db: &Db, key: &Key, row: &mut Row, entry: Entry) -> Result<(), DbResult> {
    let from = row.status;
    let old = match (from, entry.status.is_raised()) {
        (Status::Removed, true) => Status::Clear,
        _ => from,
    };
    row.number += 1;
    // Cloud ignores what is older than what it has.
    row.when_s = entry.when_s.max(row.when_s + 1);
    row.uuid = entry.uuid;
    row.status = entry.status;
    row.no_data_s = entry.no_data_s;
    let numbers = [
        row.id,
        row.number,
        row.alarm,
        row.number,
        row.when_s,
        entry.duration_s,
        entry.raised_for_s,
        row.when_s,
        entry.status.number(),
        old.number(),
        // Not used for a transition of this kind, and not sent.
        entry.no_data_s,
    ];
    let mut values: Vec<_> = numbers.map(Value::Number).into();
    values.extend([
        Value::Real(entry.value),
        Value::Real(entry.old_value),
        blob(entry.uuid),
        Value::Text(entry.summary),
        Value::Text(entry.info),
    ]);
    // What an Agent wrote that ended before it was the last one.
    db.run(
        "DELETE FROM health_log_detail WHERE health_log_id = ? AND unique_id >= ?",
        &[vec![Value::Number(row.id), Value::Number(row.number)]],
    )?;
    db.run(
        "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, when_key, duration, non_clear_duration, \
         delay_up_to_timestamp, new_status, old_status, updates_id, new_value, old_value, transition_id, summary, info, \
         updated_by_id, flags, exec_run_timestamp, exec_code, delay, last_repeat, global_id) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, 0, 0, 0, 0, 0)",
        &[values],
    )?;
    finish(db, key, row, old)
}

/// Ends an alert of which only the row is known. The entry has the texts of the last one.
fn end(db: &Db, key: &Key, row: &mut Row, status: Status, time_s: i64) -> Result<(), DbResult> {
    let (from, last) = (row.status, row.number);
    // The reason was lost with the Agent that knew it. An entry that follows CLEAR says nothing new.
    let why = match from.is_raised() {
        true => "The alert ended. ",
        false => "",
    };
    row.number += 1;
    row.when_s = time_s.max(row.when_s + 1);
    row.uuid = Uuid::new_v4();
    row.status = status;
    row.no_data_s = 0;
    db.run(
        "INSERT INTO health_log_detail (health_log_id, unique_id, alarm_id, alarm_event_id, when_key, duration, non_clear_duration, \
         delay_up_to_timestamp, new_status, old_status, updates_id, new_value, old_value, transition_id, summary, info, \
         updated_by_id, flags, exec_run_timestamp, exec_code, delay, last_repeat, global_id) \
         SELECT health_log_id, ?1, alarm_id, ?1, ?2, ?2 - when_key, 0, ?2, ?3, new_status, 0, new_value, new_value, ?4, summary, \
         ?5 || info, 0, 0, 0, 0, 0, 0, 0 FROM health_log_detail WHERE health_log_id = ?6 AND unique_id = ?7",
        &[vec![
            Value::Number(row.number),
            Value::Number(row.when_s),
            Value::Number(status.number()),
            blob(row.uuid),
            text(why),
            Value::Number(row.id),
            Value::Number(last),
        ]],
    )?;
    finish(db, key, row, from)
}

/// Makes the new entry the last one, and sends it.
fn finish(db: &Db, key: &Key, row: &Row, from: Status) -> Result<(), DbResult> {
    db.run(
        "UPDATE health_log SET last_transition_id = ? WHERE health_log_id = ?",
        &[vec![blob(row.uuid), Value::Number(row.id)]],
    )?;
    send(key, row, from, false);
    // One that Cloud did not get yet stays until then, or people would not hear of an alert that was short.
    db.run(
        "DELETE FROM health_log_detail WHERE health_log_id = ?1 AND unique_id < ?2 \
         AND unique_id NOT IN (SELECT unique_id FROM aclk_queue WHERE health_log_id = ?1)",
        &[vec![Value::Number(row.id), Value::Number(row.number)]],
    )
}

/// Sends the last entry again with the texts of now. Cloud takes one with the same time and tells nobody. It gets another number,
/// so that one that is just being sent does not take it off the queue.
fn repeat(db: &Db, key: &Key, row: &mut Row, one: &One) -> Result<(), DbResult> {
    let last = row.number;
    row.number += 1;
    row.definition = one.shown.origin.definition;
    row.no_data_s = no_data_s(one);
    row.notifies_clear = one.notifies_clear;
    describe(db, row, one)?;
    db.run(
        "UPDATE health_log_detail SET unique_id = ?, updates_id = ?, summary = ?, info = ? WHERE health_log_id = ? AND unique_id = ?",
        &[vec![
            Value::Number(row.number),
            Value::Number(row.no_data_s),
            text(text_of(&one.alert.annotations, "summary")),
            Value::Text(info_of_alert(one)),
            Value::Number(row.id),
            Value::Number(last),
        ]],
    )?;
    db.run(
        "UPDATE alert_queue SET unique_id = ? WHERE health_log_id = ?",
        &[vec![Value::Number(row.number), Value::Number(row.id)]],
    )?;
    send(key, row, row.status, true);
    Ok(())
}

fn delete(db: &Db, id: i64) -> Result<(), DbResult> {
    [
        "DELETE FROM health_log WHERE health_log_id = ?",
        "DELETE FROM health_log_detail WHERE health_log_id = ?",
        "DELETE FROM alert_version WHERE health_log_id = ?",
        "DELETE FROM alert_queue WHERE health_log_id = ?",
        "DELETE FROM aclk_queue WHERE health_log_id = ?",
    ]
    .iter()
    .try_for_each(|sql| db.run(sql, &[vec![Value::Number(id)]]))
}

/// An alert of `health.d` with the name and the chart of one of ours that is gone. Cloud takes both for one, so the end of ours
/// would end it.
enum Heir {
    Starts {
        when_s: i64,
    },
    /// Its last entry has a status for Cloud.
    Ready {
        id: i64,
        number: i64,
    },
}

fn heir(db: &Db, key: &Key) -> Result<Option<Heir>, DbResult> {
    let mut found = None;
    db.each(
        "SELECT l.health_log_id, d.unique_id, d.new_status, d.when_key FROM health_log l \
         JOIN health_log_detail d ON d.health_log_id = l.health_log_id AND d.transition_id = l.last_transition_id \
         WHERE l.host_id = ? AND l.name = ? AND l.chart = ? AND l.kind IS NOT 1 ORDER BY d.unique_id",
        vec![blob(key.node), text(&key.name), text(&key.chart)],
        |[id, unique_id, status, when_s]| {
            let number = |value| number(value).unwrap_or_default();
            found = match number(&status) {
                UNINITIALIZED => Some(Heir::Starts {
                    when_s: number(&when_s),
                }),
                // Not the ones that are removed, and those without a condition, of which Cloud hears nothing.
                status if Status::read(status) != Status::Removed => Some(Heir::Ready {
                    id: number(&id),
                    number: number(&unique_id),
                }),
                _ => return,
            };
        },
    )?;
    Ok(found)
}

fn is_listening(key: &Key) -> bool {
    let node = key.node.to_string();
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_alerts_is_cloud_listening(c::Bytes::of(&node)) }
}

/// Sends the last entry of a row of `health.d`, whatever that row sent before.
fn send_row(key: &Key, id: i64, number: i64) {
    let node = key.node.to_string();
    let entry = c::CloudEntry {
        node: c::Bytes::of(&node),
        row: id,
        number,
        uuid: [0; 16],
        from: Status::Clear,
        to: Status::Clear,
        is_again: true,
    };
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_alerts_tell_cloud(&entry) }
}

fn send(key: &Key, row: &Row, from: Status, is_again: bool) {
    let node = key.node.to_string();
    let entry = c::CloudEntry {
        node: c::Bytes::of(&node),
        row: row.id,
        number: row.number,
        uuid: row.uuid.into_bytes(),
        from,
        to: row.status,
        is_again,
    };
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_alerts_tell_cloud(&entry) }
}
