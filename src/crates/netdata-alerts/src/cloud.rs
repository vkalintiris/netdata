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
    definition::text_of,
    log::no_tag,
    nodes::Nodes,
    place::Place,
    published::{One, Published},
    readers,
    store::Store,
    transition::{Origin, Transition},
};
use netdata_agent::clock;
use netdata_alert_rules::{query::Labels, settings::Level};
use netdata_database::{
    Failure,
    health::{
        Rule,
        copies::{self, Again, Copy, Description, EndOfCopy, NewEvent},
    },
    meta::{self, Meta},
};
use netdata_health::cloud as health;
use netdata_health_engine::log::FIRST_OF_ALERTS_D;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// How long the rest of an end waits before the queues are looked at again.
const WAIT_MS: i64 = 10_000;
/// How long an end waits for the first status of an alert of `health.d` that goes on in its place. One without data has none.
const HEIR_WAIT_S: i64 = 60;
/// The status of an alert that was not evaluated yet, which no entry of ours has.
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

/// Those that the tables have, with the numbers of `health.d`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Status {
    Removed = -2,
    Clear = 1,
    Warning = 3,
    Critical = 4,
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

impl Row {
    fn of(copy: &Copy) -> Self {
        Self {
            id: copy.row,
            alarm: copy.alert,
            number: copy.number,
            uuid: Uuid::from_bytes(copy.transition),
            status: Status::read(copy.status),
            when_s: copy.when_s,
            definition: Uuid::from_bytes(copy.rule),
            no_data_s: copy.no_data_s,
            notifies_clear: copy.notifies_clear,
        }
    }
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

fn seconds(ms: i64) -> i64 {
    ms.div_euclid(1000)
}

fn info_of_alert(one: &One) -> String {
    String::from_utf8_lossy(&readers::info(one)).into()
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
        info: transition.info(),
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
        // a snapshot for Cloud has all of the change or nothing
        let _held = health::hold();
        let result = self.compare(time_ms, published, transitions, store);
        // the log has what is wrong
        if result.is_err() {
            self.rows = None;
            self.is_busy = true;
        }
    }

    fn compare(
        &mut self,
        time_ms: i64,
        published: &Published,
        transitions: Option<&[Transition]>,
        store: &Store,
    ) -> Result<(), Failure> {
        let tables = meta::of_agent()?;
        let tables = &*tables;
        if self.rows.is_none() {
            self.rows = Some(read(tables, &self.nodes)?);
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
                        define(tables, &one.shown.origin, store)?;
                        repeat(tables, &key, row, one)?;
                    }
                }
                last => {
                    let made = made.get(&one.alert.id).copied();
                    let made = made.filter(|made| made.uuid == one.shown.transition_uuid);
                    let entry = entry_of_alert(one, made);
                    define(tables, &one.shown.origin, store)?;
                    let row = match last {
                        Some(row) => {
                            row.definition = one.shown.origin.definition;
                            row.notifies_clear = one.notifies_clear;
                            row
                        }
                        None => rows
                            .entry(key.clone())
                            .or_insert(create(tables, &key, one)?),
                    };
                    tables.describe_copy(row.id, &description(one, &context_of(one)))?;
                    add(tables, &key, row, &entry)?;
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
        let waiting = tables.rows_with_waiting_events()?;
        for key in gone {
            let Some(row) = rows.get_mut(&key) else {
                continue;
            };
            match heir(tables, &key)? {
                Some(Heir::Ready { id, number }) => {
                    tables.delete_copy(row.id)?;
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
                    Some(made) => add(tables, &key, row, &entry_of(made, status))?,
                    None => end(tables, &key, row, status, seconds(time_ms))?,
                }
            } else if !waiting.contains(&row.id) && is_listening(&key) {
                // Cloud tells nobody of an alert that is removed, so the end of it goes first.
                if row.status == Status::Removed {
                    tables.delete_copy(row.id)?;
                    rows.remove(&key);
                    continue;
                }
                end(tables, &key, row, Status::Removed, seconds(time_ms))?;
            }
            self.is_busy = true;
        }
        Ok(())
    }
}

fn read(tables: &Meta, nodes: &HashSet<Uuid>) -> Result<HashMap<Key, Row>, Failure> {
    let mut rows = HashMap::new();
    let mut unsent = Vec::new();
    for copy in tables.copies()? {
        let row = Row::of(&copy);
        let key = Key {
            node: Uuid::from_bytes(copy.node),
            name: copy.name,
            chart: copy.chart,
        };
        if nodes.contains(&key.node) && copy.in_cloud != row.status.number() {
            unsent.push(key.clone());
        }
        rows.insert(key, row);
    }
    // The Agent ended between the event and the queue. When Cloud has it, the queue knows.
    for key in unsent {
        send(&key, &rows[&key], Status::Clear);
    }
    Ok(rows)
}

/// Nothing for an empty text.
fn some(text: &str) -> Option<&[u8]> {
    (!text.is_empty()).then_some(text.as_bytes())
}

/// Stores what the rule says, which Cloud asks for by the UUID.
fn define(tables: &Meta, origin: &Origin, store: &Store) -> Result<(), Failure> {
    let Some(definition) = store.definition(origin.definition) else {
        return Ok(());
    };
    let label = |name: &str| Some(some(text_of(&definition.labels, name)).unwrap_or(b"Other"));
    let levels = definition.levels.each_ref();
    let levels = levels.map(|level| level.as_deref().map(no_tag));
    let [warning, critical] = levels
        .each_ref()
        .map(|level| level.as_deref().map(str::as_bytes));
    let every_s = (definition.every_ms / 1000).max(1);
    let (every_text, expr, source) = (
        every_s.to_string(),
        no_tag(&definition.expr),
        origin.source(),
    );
    let rule = Rule {
        id: origin.definition.into_bytes().into(),
        template: Some(definition.name.as_bytes()),
        on: Some(definition.context.as_bytes()),
        class: label("class"),
        component: label("component"),
        kind: label("type"),
        every: Some(every_text.as_bytes()),
        update_every: every_s,
        units: Some(definition.unit.as_bytes()),
        calculation: Some(expr.as_bytes()),
        warning,
        critical,
        recipient: Some(definition.notify.as_bytes()),
        summary: Some(text_of(&definition.annotations, "summary").as_bytes()),
        info: Some(text_of(&definition.annotations, "description").as_bytes()),
        options: (!definition.notify_clear).then_some(b"no-clear-notification"),
        source: Some(source.as_bytes()),
        ..Rule::default()
    };
    tables.store_rule_of_copies(&rule, now_s())
}

fn now_s() -> i64 {
    (clock::time_of_day_us() / 1_000_000).cast_signed()
}

/// A row without an event.
fn create(tables: &Meta, key: &Key, one: &One) -> Result<Row, Failure> {
    let first = i64::from(FIRST_OF_ALERTS_D) + 1;
    let (id, alarm) = tables.create_copy(key.node.as_bytes(), &key.name, &key.chart, first)?;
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

fn context_of(one: &One) -> String {
    let context = one.shown.place.context.chars();
    context.take(LONGEST_CONTEXT).collect()
}

/// What does not depend on the event.
fn description<'a>(one: &'a One, context: &'a str) -> Description<'a> {
    Description {
        rule: one.shown.origin.definition.as_bytes(),
        recipient: &one.recipient,
        units: &one.alert.unit,
        context,
        chart_name: &one.shown.place.chart_name,
    }
}

/// Writes the entry and sends it.
fn add(tables: &Meta, key: &Key, row: &mut Row, entry: &Entry) -> Result<(), Failure> {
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
    tables.store_event_of_copy(&NewEvent {
        row: row.id,
        alert: row.alarm,
        number: row.number,
        when_s: row.when_s,
        duration_s: entry.duration_s,
        raised_for_s: entry.raised_for_s,
        status: entry.status.number(),
        old_status: old.number(),
        // Not used for a transition of this kind, and not sent.
        no_data_s: entry.no_data_s,
        value: entry.value,
        old_value: entry.old_value,
        transition: entry.uuid.as_bytes(),
        summary: &entry.summary,
        info: &entry.info,
    })?;
    finish(tables, key, row, old)
}

/// Ends an alert of which only the row is known. The entry has the texts of the last one.
fn end(
    tables: &Meta,
    key: &Key,
    row: &mut Row,
    status: Status,
    time_s: i64,
) -> Result<(), Failure> {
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
    tables.end_copy(&EndOfCopy {
        row: row.id,
        last,
        number: row.number,
        when_s: row.when_s,
        status: status.number(),
        transition: row.uuid.as_bytes(),
        why,
    })?;
    finish(tables, key, row, from)
}

/// Sends the last entry.
fn finish(tables: &Meta, key: &Key, row: &Row, from: Status) -> Result<(), Failure> {
    send(key, row, from);
    tables.forget_events_of_copy(row.id, row.number)
}

/// Sends the last entry again with the texts of now. Cloud takes one with the same time and tells nobody. It gets another number,
/// so that one that is just being sent does not take it off the queue.
fn repeat(tables: &Meta, key: &Key, row: &mut Row, one: &One) -> Result<(), Failure> {
    let last = row.number;
    row.number += 1;
    row.definition = one.shown.origin.definition;
    row.no_data_s = no_data_s(one);
    row.notifies_clear = one.notifies_clear;
    let again = Again {
        row: row.id,
        last,
        number: row.number,
        no_data_s: row.no_data_s,
        summary: text_of(&one.alert.annotations, "summary"),
        info: &info_of_alert(one),
    };
    tables.repeat_event_of_copy(&again, &description(one, &context_of(one)))?;
    send_row(key, row.id, row.number);
    Ok(())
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

fn heir(tables: &Meta, key: &Key) -> Result<Option<Heir>, Failure> {
    let heirs = tables.heirs(key.node.as_bytes(), &key.name, &key.chart)?;
    let heir = |last: &copies::Heir| match last.status {
        UNINITIALIZED => Some(Heir::Starts {
            when_s: last.when_s,
        }),
        // Not the ones that are removed, and those without a condition, of which Cloud hears nothing.
        status if Status::read(status) != Status::Removed => Some(Heir::Ready {
            id: last.row,
            number: last.number,
        }),
        _ => None,
    };
    Ok(heirs.iter().filter_map(heir).next_back())
}

fn is_listening(key: &Key) -> bool {
    health::is_listening(key.node.as_bytes())
}

/// Sends the last entry of a row, of both kinds, whatever that row sent before.
fn send_row(key: &Key, id: i64, number: i64) {
    health::send_again(key.node.as_bytes(), id, number);
}

fn send(key: &Key, row: &Row, from: Status) {
    let change = health::Change {
        row: row.id,
        entry: row.number,
        transition: row.uuid.into_bytes(),
        old_status: from as i32,
        status: row.status as i32,
    };
    health::queue_change(key.node.as_bytes(), &change);
}
