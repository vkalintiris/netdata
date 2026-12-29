// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs of the nodes in the database: `health_log` has a row for each alert, `health_log_detail` one for each event.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use netdata_agent::log::Priority;
use netdata_agent::services;
use netdata_database::health::{self as tables, Id};
use netdata_database::meta;
use netdata_health_engine::definition::uuid;
use netdata_health_engine::engine::Status;
use netdata_health_engine::log::{
    Added, Entry, Event, FIRST_OF_ALERTS_D, Last, Log, Numbers, State, Texts, Who, flags,
};
use uuid::Uuid;

use crate::cloud;
use crate::definitions;
use crate::entry::{self, Pinned, clock, clock_us, is_running, lock};
use crate::round;

#[cfg(feature = "agent-tests")]
mod agent_tests;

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
/// could insert it, or one an event while the other still has its definition. Only one of them can write at a time anyway, so this
/// costs nothing.
static SAVING: Mutex<()> = Mutex::new(());

pub(crate) fn problem(host_name: &[u8], what: &str) {
    let parts = [
        b"HEALTH [",
        host_name,
        b"]: Got ",
        what.as_bytes(),
        b". Ignoring it.",
    ];
    entry::log(Priority::Error, &parts);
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
        // the log has what does not work
        let database = meta::of_agent();
        let _ = database.as_ref().map(|database| {
            database.last_events_with_rule(&self.node, |event| {
                match loaded(event) {
                    Ok(entry) => entries.push(entry),
                    Err(what) => {
                        errors += 1;
                        problem(name, what);
                    }
                }
                is_running()
            })
        });
        let priority = if errors == 0 {
            Priority::Debug
        } else {
            Priority::Warning
        };
        let last = database.and_then(|it| it.last_numbers(&self.node, FIRST_OF_ALERTS_D.into()));
        let last = last.unwrap_or_default();
        let last = Last {
            alert: last.alert as u32,
            entry: last.event as u32,
        };
        let count = entries.len();
        let text = format!(
            "]: Table health_log, loaded {count} alarm entries, errors in {errors} entries."
        );
        entry::log(priority, &[b"[", name, text.as_bytes()]);
        let clock = clock();
        let mut log = lock(&self.log);
        let undecided = log.load(entries, last, clock);
        log.forget_old(clock, retention.into());
        undecided
    }

    fn end_alerts(&self, node: Pinned<'_>, name: &[u8]) {
        let Ok(database) = meta::of_agent() else {
            return;
        };
        let mut alerts = Vec::new();
        let _ = database.last_events(&self.node, |last| {
            if last.transition.known().is_none() {
                problem(name, "invalid transition id while checking removed alerts");
            } else if last.status != Status::Removed as i64 {
                alerts.push(last);
            }
            is_running()
        });
        if alerts.is_empty() {
            return;
        }
        let number = database.last_event_number(&self.node).unwrap_or_default();
        for (last, number) in alerts.iter().zip(number + 1..) {
            if last.alert == 0 || last.of_alert == 0 || last.number == 0 {
                continue;
            }
            let status = Status::Removed;
            cloud::store(node, last.status as i32, status as i32, clock(), |due_s| {
                let end = tables::End {
                    number,
                    transition: Uuid::new_v4().into_bytes(),
                    status: status as i64,
                    flag: flags::UPDATED.into(),
                    now_us: clock_us() as i64,
                    due_s,
                };
                database.end_alert(&self.node, last, &end)
            });
        }
    }

    pub(crate) fn find(&self, who: &Who<'_>) -> Found {
        if lock(&self.log).find(who).is_some() {
            return Found::InMemory;
        }
        let known = meta::of_agent().and_then(|it| it.alert(&self.node, who.chart, who.name));
        let Some(known) = known.ok().flatten().filter(|known| known.alert != 0) else {
            return Found::Nowhere;
        };
        // as in C, the number of the alert if there is no event of it
        let next_event = known.last_event.map_or(known.alert, |last| last + 1);
        Found::InDatabase(Numbers {
            alert: known.alert as u32,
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
        let (alert, number) = (entry.event.alert.into(), entry.event.number.into());
        let flag = flags::EXEC_RUN.into();
        let status = meta::of_agent()
            .and_then(|it| it.status_of_event_with(&self.node, alert, flag, number));
        status.map(|it| it.map(status_of)).map_err(|_| ())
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
        let Ok(database) = meta::of_agent() else {
            return false;
        };
        let (event, state) = (&entry.event, entry.now());
        if state.flags & flags::SAVED != 0 {
            let changed = database.change_event(&tables::Change {
                number: event.number.into(),
                alert: event.alert.into(),
                transition: event.transition,
                replaced_by: state.updated_by.into(),
                flags: state.flags.into(),
                sent_s: state.sent_at,
                exit_code: state.exit_code.into(),
            });
            return changed.is_ok();
        }
        let Some(texts) = &state.texts else {
            return true;
        };
        let stored = stored(event, &state, texts);
        let store = |due_s| database.store_event(&self.node, &stored, due_s);
        let is_saved = match node {
            Some(node) => {
                let (old_status, status) = (event.old_status as i32, event.status as i32);
                cloud::store(node, old_status, status, event.when, store)
            }
            None => store(None).is_ok(),
        };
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

/// The row of an entry.
fn stored<'a>(event: &'a Event, state: &State, texts: &'a Texts) -> tables::Event<'a> {
    let text = some_text;
    let definition = &texts.rule.definition;
    tables::Event {
        alert: event.alert.into(),
        rule: event.hash.into(),
        name: text(&event.name),
        chart: text(&event.chart),
        chart_name: text(&texts.chart_name),
        context: text(&texts.context),
        exec: text(&definition.exec),
        recipient: text(&definition.recipient),
        units: text(&texts.units),
        number: event.number.into(),
        of_alert: event.event.into(),
        replaced_by: state.updated_by.into(),
        replaces: event.replaces.into(),
        when_s: event.when,
        duration_s: event.duration,
        raised_for_s: event.raised_for,
        flags: state.flags.into(),
        sent_s: state.sent_at,
        due_s: event.due,
        info: text(&texts.info),
        exit_code: state.exit_code.into(),
        status: event.status as i64,
        old_status: event.old_status as i64,
        delay_s: event.delay.into(),
        value: Some(event.value),
        old_value: Some(event.old_value),
        last_repeat_s: event.last_repeat,
        transition: event.transition.into(),
        global: event.global_id as i64,
        summary: text(&texts.summary),
        ..tables::Event::default()
    }
}

/// An empty text is none in the tables.
pub(crate) fn some_text(text: &[u8]) -> Option<&[u8]> {
    (!text.is_empty()).then_some(text)
}

/// An entry from the tables, or what is wrong with it.
fn loaded(stored: &tables::Event<'_>) -> Result<Entry, &'static str> {
    let id = |id, what| match id {
        Id::Is(id) => Ok(id),
        Id::None => Ok([0; 16]),
        Id::Bad => Err(what),
    };
    if stored.number as u32 == 0 {
        return Err("invalid unique id");
    }
    if stored.alert as u32 == 0 {
        return Err("invalid alarm id");
    }
    let name = stored.name.ok_or("null name field")?;
    let chart = stored.chart.ok_or("null chart field")?;
    let event = Event {
        number: stored.number as u32,
        alert: stored.alert as u32,
        event: stored.of_alert as u32,
        hash: id(stored.rule, "invalid config hash id")?,
        replaces: stored.replaces as u32,
        when: stored.when_s,
        duration: stored.duration_s,
        raised_for: stored.raised_for_s,
        due: stored.due_s,
        name: name.into(),
        chart: chart.into(),
        status: status_of(stored.status),
        old_status: status_of(stored.old_status),
        delay: stored.delay_s as i32,
        value: stored.value.unwrap_or_default(),
        old_value: stored.old_value.unwrap_or_default(),
        last_repeat: stored.last_repeat_s,
        transition: id(stored.transition, "invalid transition id")?,
        global_id: stored.global as u64,
    };
    // the script of a message does not survive a restart, and nobody else would clear the flag
    let flags = stored.flags as u32 & !flags::EXEC_IN_PROGRESS | flags::SAVED;
    let state = State {
        flags,
        updated_by: stored.replaced_by as u32,
        sent_at: stored.sent_s,
        exit_code: stored.exit_code as i32,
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
    entry::log(Priority::Info, &[b"Alert cleanup running ..."]);
    let mut nodes = Vec::new();
    let database = meta::of_agent();
    let is_read = database.as_ref().is_ok_and(|database| {
        let read = database.nodes(|node, name| {
            nodes.push((node, name.unwrap_or(b"unknown").to_vec()));
        });
        read.is_ok()
    });
    for (node, name) in nodes {
        let Some(node) = node.known() else {
            let text = b"Alert cleanup: skipping host with invalid host_id";
            entry::log(Priority::Error, &[text]);
            continue;
        };
        let guid = uuid(node);
        let line = [b"Checking host ", guid.as_bytes(), b" (", &name, b")"];
        entry::log(Priority::Info, &line);
        // the log has what does not work
        let _ = database
            .as_ref()
            .map(|database| database.delete_alerts_without_chart(&node));
    }
    let (priority, end): (_, &[u8]) = if is_read {
        (Priority::Info, b"Alert cleanup done")
    } else {
        (Priority::Error, b"Failed to check host alerts")
    };
    entry::log(priority, &[end]);
}

/// Deletes the entries of a node that are older than the history that the user wants, or none when that is 0, not known yet.
pub(crate) fn clean(node: &[u8; 16], log: &NodeLog, retention: u32) {
    if retention == 0 {
        return;
    }
    let now = clock();
    let _ = meta::of_agent().and_then(|it| it.clean_events(node, now - i64::from(retention)));
    lock(&log.log).forget_old(now, retention.into());
}
