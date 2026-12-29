// SPDX-License-Identifier: GPL-3.0-or-later
//! The log of the alerts of a node, as far as it is in memory: the last event of each alert, and what happened to its message.
//! An alert that is made again gets its number from here.

use std::collections::HashMap;
use std::hash::{BuildHasher, BuildHasherDefault};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use twox_hash::XxHash64;

use crate::configuration::Identified;
use crate::engine::Status;

/// What happened to an entry. The bits are in the database.
pub mod flags {
    /// It is decided whether there is a message.
    pub const PROCESSED: u32 = 0x1;
    /// The alert has a later event.
    pub const UPDATED: u32 = 0x2;
    /// The script was started, or should have been.
    pub const EXEC_RUN: u32 = 0x4;
    pub const EXEC_FAILED: u32 = 0x8;
    pub const SILENCED: u32 = 0x10;
    pub const EXEC_IN_PROGRESS: u32 = 0x40;
    /// The alert has a `repeat`.
    pub const IS_REPEATING: u32 = 0x80;
    /// The database has the entry.
    pub const SAVED: u32 = 0x1000_0000;
    pub const NO_CLEAR_NOTIFICATION: u32 = 0x8000_0000;
}

/// The alerts of `alerts.d` have numbers from here on, in the same tables.
pub const FIRST_OF_ALERTS_D: u32 = 0x8000_0000;

/// An entry whose alert is gone leaves memory after a day.
const REMOVED_STAYS: i64 = 86_400;

/// The bytes of all entries.
static MEMORY: AtomicUsize = AtomicUsize::new(0);

pub fn memory() -> usize {
    MEMORY.load(Ordering::Relaxed)
}

/// An alert, as it is recognized when it is made again.
#[derive(Debug, Clone, Copy)]
pub struct Who<'a> {
    pub name: &'a [u8],
    /// The id of its chart.
    pub chart: &'a [u8],
    /// The identity of its rule.
    pub hash: [u8; 16],
}

impl Who<'_> {
    fn key(&self) -> u64 {
        // the length of each text is a part of it
        BuildHasherDefault::<XxHash64>::default().hash_one((self.hash, self.chart, self.name))
    }
}

/// The numbers of an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Numbers {
    pub alert: u32,
    pub next_event: u32,
}

/// What the messages of an event need, and the database. A text that is not known is empty.
#[derive(Debug)]
pub struct Texts {
    pub rule: Arc<Identified>,
    pub chart_name: Box<[u8]>,
    pub context: Box<[u8]>,
    pub units: Box<[u8]>,
    pub summary: Box<[u8]>,
    pub info: Box<[u8]>,
}

impl Texts {
    fn size(&self) -> usize {
        let texts = [
            &self.chart_name,
            &self.context,
            &self.units,
            &self.summary,
            &self.info,
        ];
        size_of::<Self>() + texts.iter().map(|text| text.len()).sum::<usize>()
    }
}

/// An event. Times are in seconds since 1970, 0 for never.
#[derive(Debug, Clone)]
pub struct Event {
    /// Given by the log.
    pub number: u32,
    pub alert: u32,
    /// Counts the events of the alert.
    pub event: u32,
    /// Microseconds since 1970.
    pub global_id: u64,
    pub transition: [u8; 16],
    pub name: Box<[u8]>,
    pub chart: Box<[u8]>,
    pub hash: [u8; 16],
    pub when: i64,
    pub old_status: Status,
    pub status: Status,
    pub old_value: f64,
    pub value: f64,
    /// Seconds with the old status.
    pub duration: i64,
    /// Seconds since the alert was raised. Given by the log.
    pub raised_for: i64,
    /// Seconds that the message waits, and the time when it is due.
    pub delay: i32,
    pub due: i64,
    /// The time of a repetition, for one.
    pub last_repeat: i64,
    /// The entry before of the same alert, 0 if there is none. Given by the log.
    pub replaces: u32,
}

impl Event {
    /// How long the alert had been raised at the event, as far as the event knows.
    fn raised_before(&self) -> i64 {
        if self.old_status.is_raised() {
            self.duration
        } else {
            0
        }
    }
}

/// What changes after the event.
#[derive(Debug, Clone, Default)]
pub struct State {
    pub flags: u32,
    /// The entry that replaces this one, 0 for none.
    pub updated_by: u32,
    /// When the script was started, and how it ended.
    pub sent_at: i64,
    pub exit_code: i32,
    /// They go as soon as nobody needs them. An entry of the database has none.
    pub texts: Option<Arc<Texts>>,
}

/// An event with what happened to it.
#[derive(Debug)]
pub struct Entry {
    pub event: Event,
    state: Mutex<State>,
}

impl Entry {
    pub fn new(event: Event, state: State) -> Self {
        let entry = Self {
            event,
            state: Mutex::new(state),
        };
        let texts = entry.state().texts.as_ref().map_or(0, |texts| texts.size());
        MEMORY.fetch_add(entry.size() + texts, Ordering::Relaxed);
        entry
    }

    fn size(&self) -> usize {
        size_of::<Self>() + self.event.name.len() + self.event.chart.len()
    }

    fn who(&self) -> Who<'_> {
        Who {
            name: &self.event.name,
            chart: &self.event.chart,
            hash: self.event.hash,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How it is now.
    pub fn now(&self) -> State {
        self.state().clone()
    }

    pub fn flags(&self) -> u32 {
        self.state().flags
    }

    pub fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        change(&mut state);
        let is_done = flags::SAVED | flags::PROCESSED;
        if state.flags & is_done == is_done
            && let Some(texts) = state.texts.take()
        {
            MEMORY.fetch_sub(texts.size(), Ordering::Relaxed);
        }
    }

    pub fn set(&self, flags: u32) {
        self.change(|state| state.flags |= flags);
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        let texts = self.state().texts.as_ref().map_or(0, |texts| texts.size());
        MEMORY.fetch_sub(self.size() + texts, Ordering::Relaxed);
    }
}

#[derive(Debug)]
struct Line {
    /// Of the entry, at hand for a search.
    alert: u32,
    key: u64,
    entry: Arc<Entry>,
}

impl Line {
    fn new(entry: Arc<Entry>) -> Self {
        Self {
            alert: entry.event.alert,
            key: entry.who().key(),
            entry,
        }
    }
}

/// An event that is in the log now. Both entries have to be saved, `before` first.
#[derive(Debug, Clone)]
pub struct Added {
    /// The entry that it replaces, which has changed.
    pub before: Option<Arc<Entry>>,
    pub entry: Arc<Entry>,
}

/// The highest numbers that the database has of a node, 0 for none.
#[derive(Debug, Clone, Copy, Default)]
pub struct Last {
    pub alert: u32,
    pub entry: u32,
}

/// The last message of an alert.
#[derive(Clone, Copy, Debug)]
struct Sent {
    entry: u32,
    status: Status,
    when: i64,
}

/// The log of a node.
#[derive(Debug)]
pub struct Log {
    next_entry: u32,
    next_alert: u32,
    /// By alert, what its last message said. Only of messages since the start.
    sent: HashMap<u32, Sent>,
    /// The oldest first.
    lines: Vec<Line>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            next_entry: 1,
            next_alert: 1,
            sent: HashMap::new(),
            lines: Vec::new(),
        }
    }
}

impl Log {
    /// Goes on with the entries of the database, in their order, and after its `last` numbers: some of them can have no entry
    /// here, since their rule is not known any more. Numbers begin at the `clock`, in seconds, when there are none.
    /// Returns the entries whose alert is gone and whose message is not decided.
    pub fn load(&mut self, entries: Vec<Entry>, last: Last, clock: i64) -> Vec<Arc<Entry>> {
        let next = |known: u32, last: u32| {
            let next = known.max(last.wrapping_add(1));
            if next == 1 {
                (clock as u32).wrapping_add(1)
            } else {
                next
            }
        };
        self.next_entry = next(self.next_entry, last.entry);
        self.next_alert = next(self.next_alert, last.alert);

        let entries: Vec<Arc<Entry>> = entries.into_iter().map(Arc::new).collect();
        self.lines.extend(entries.iter().cloned().map(Line::new));
        let is_undecided = |entry: &Arc<Entry>| {
            entry.event.status == Status::Removed
                && entry.flags() & (flags::PROCESSED | flags::UPDATED) == 0
        };
        entries.into_iter().filter(is_undecided).collect()
    }

    fn give(&mut self) -> u32 {
        let number = self.next_entry;
        self.next_entry = number.wrapping_add(1);
        number
    }

    /// An entry that is no line of the log: one more message for an alert that stays raised.
    pub fn repeat(&mut self, mut event: Event, state: State) -> Arc<Entry> {
        event.number = self.give();
        event.raised_for = event.raised_before();
        Arc::new(Entry::new(event, state))
    }

    /// The message of an entry was sent.
    pub fn note_sent(&mut self, event: &Event) {
        let sent = Sent {
            entry: event.number,
            status: event.status,
            when: event.when,
        };
        let last = self.sent.entry(event.alert).or_insert(sent);
        if last.entry <= sent.entry {
            *last = sent;
        }
    }

    /// What the last message of the alert said, but for that of `entry` itself. `None` if no other was sent since the start, or
    /// if that is so long ago that only the database can tell.
    pub fn last_sent(&self, alert: u32, entry: u32) -> Option<Status> {
        let last = self.sent.get(&alert)?;
        (last.entry != entry).then_some(last.status)
    }

    /// The last number that was given, 0 for none.
    pub fn last_number(&self) -> u32 {
        self.next_entry.wrapping_sub(1)
    }

    pub fn add(&mut self, mut event: Event, state: State) -> Added {
        event.number = self.give();
        let mut of_alert = self.lines.iter().rev();
        let before = of_alert.find(|line| line.alert == event.alert);
        let before = before.map(|line| line.entry.clone()).filter(|before| {
            let mut is_replaced = false;
            before.change(|state| {
                is_replaced = state.flags & flags::UPDATED == 0 && state.updated_by == 0;
                if is_replaced {
                    state.updated_by = event.number;
                    state.flags |= flags::UPDATED;
                }
            });
            is_replaced
        });
        event.replaces = before.as_ref().map_or(0, |before| before.event.number);
        event.raised_for = event.raised_before();
        if let Some(Event {
            old_status,
            status,
            raised_for,
            ..
        }) = before.as_deref().map(|entry| &entry.event)
            && old_status.is_raised()
            && status.is_raised()
        {
            event.raised_for = event.raised_for.saturating_add(*raised_for);
        }
        let entry = Arc::new(Entry::new(event, state));
        self.lines.push(Line::new(entry.clone()));
        Added { before, entry }
    }

    /// The numbers with which an alert goes on, if it is in the log.
    pub fn find(&self, who: &Who<'_>) -> Option<Numbers> {
        let key = who.key();
        let is_it = |line: &&Line| {
            let has = line.entry.who();
            line.key == key
                && has.hash == who.hash
                && has.chart == who.chart
                && has.name == who.name
        };
        let line = self.lines.iter().rev().find(is_it)?;
        Some(Numbers {
            alert: line.alert,
            next_event: line.entry.event.event.wrapping_add(1),
        })
    }

    /// The numbers of an alert that was never there.
    pub fn numbers_of_new(&self) -> Numbers {
        Numbers {
            alert: self.next_alert,
            next_event: 1,
        }
    }

    /// An alert is made with the number of a new one.
    pub fn take_number(&mut self) {
        self.next_alert = self.next_alert.wrapping_add(1);
    }

    /// The entries with these numbers.
    pub fn with_numbers(&self, numbers: &[u32]) -> Vec<Arc<Entry>> {
        // most passes: the log can be long
        if numbers.is_empty() {
            return Vec::new();
        }
        let mut numbers = numbers.to_vec();
        numbers.sort_unstable();
        // after a load they are not in the order of their numbers
        let entries = self.lines.iter().map(|line| &line.entry);
        let wanted = entries.filter(|entry| numbers.binary_search(&entry.event.number).is_ok());
        wanted.cloned().collect()
    }

    /// The oldest first.
    pub fn entries(&self) -> impl DoubleEndedIterator<Item = &Arc<Entry>> {
        self.lines.iter().map(|line| &line.entry)
    }

    /// All alerts are made anew: only entries of alerts that are gone get a later one.
    pub fn supersede(&self) {
        let entries = self.entries();
        entries
            .filter(|entry| entry.event.status != Status::Removed)
            .for_each(|entry| entry.set(flags::UPDATED));
    }

    /// Drops the entries that nothing needs any more. The database keeps them.
    pub fn forget_finished(&mut self, now: i64) {
        self.lines.retain(|line| {
            let (event, is) = (&line.entry.event, line.entry.flags());
            let has = |flag: u32| is & flag != 0;
            let is_replaced =
                has(flags::UPDATED) && !has(flags::IS_REPEATING) && !has(flags::EXEC_IN_PROGRESS);
            let is_gone =
                event.status == Status::Removed && event.when.saturating_add(REMOVED_STAYS) < now;
            !(has(flags::SAVED) && (is_replaced || is_gone))
        });
        // there are many at the start and after a reload
        if self.lines.capacity() / 2 > self.lines.len() {
            self.lines
                .shrink_to(self.lines.len() + self.lines.len() / 4);
        }
    }

    /// Drops the entries that are older than the history that the user wants, but for those that somebody saves or sends now.
    /// What was sent goes with that history too, or an alert that is raised again after years would count as told.
    pub fn forget_old(&mut self, now: i64, retention: i64) {
        let is_old = |when: i64| now.saturating_sub(retention) > when;
        self.lines.retain(|line| {
            let is = line.entry.flags() & (flags::UPDATED | flags::EXEC_IN_PROGRESS);
            let is_in_use = Arc::strong_count(&line.entry) > 1;
            !(is_old(line.entry.event.when) && is == flags::UPDATED && !is_in_use)
        });
        self.sent.retain(|_, last| !is_old(last.when));
    }

    /// Drops all entries. The numbers go on.
    pub fn clear(&mut self) {
        self.lines = Vec::new();
        self.sent = HashMap::new();
    }

    /// For a test: numbers that are not one of the `count` from `first` on begin there.
    #[cfg(any(test, feature = "fixtures"))]
    pub fn set_numbers(&mut self, first: u32, count: u32) {
        for number in [&mut self.next_alert, &mut self.next_entry] {
            if number.wrapping_sub(first) >= count {
                *number = first;
            }
        }
    }
}

#[cfg(test)]
mod tests;
