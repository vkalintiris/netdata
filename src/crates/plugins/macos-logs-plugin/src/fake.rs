// SPDX-License-Identifier: GPL-3.0-or-later
//! A log in memory, for the tests. It behaves as the one of the system: see [`Order`].

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};

use logs_query::Direction;

use crate::{
    log_store::{Entry, Kind, LogStore, Order, Reader, Record, Snapshot},
    predicate::{Condition, KeyValue},
};

pub const START: u64 = 1_700_000_000_000_000;
pub const SECOND: u64 = 1_000_000;

/// An error of the program `app`, so many milliseconds after [`START`].
pub fn entry(milliseconds: u64) -> FakeRecord {
    FakeRecord {
        time: START + milliseconds * 1000,
        entry: Entry {
            kind: Kind::Log,
            process: "app".into(),
            pid: 42,
            sender: "libapp".into(),
            subsystem: "com.example".into(),
            level: 4,
            message: format!("message {milliseconds}"),
            format: "message %d".into(),
            ..Entry::default()
        },
        seen: Arc::default(),
    }
}

/// What was asked of a log.
#[derive(Default)]
pub struct Seen {
    /// The entries that the store looked at, whether it gave them or not.
    pub looked_at: AtomicUsize,
    pub reads: AtomicUsize,
    pub backward_reads: AtomicUsize,
    pub texts_made: AtomicUsize,
}

#[derive(Default)]
pub struct FakeLog {
    /// In the order of their times.
    pub records: Mutex<Vec<FakeRecord>>,
    pub seen: Arc<Seen>,
    pub cannot_open: AtomicBool,
    /// Each opening loses a thread, and there are so many, when it is not zero.
    pub loses_threads: AtomicUsize,
    pub opened: AtomicUsize,
    pub refuses_conditions: AtomicBool,
    /// Every reader fails after so many entries, when it is not zero.
    pub breaks_after: AtomicUsize,
}

impl FakeLog {
    pub fn new(records: impl IntoIterator<Item = FakeRecord>) -> Self {
        let log = Self::default();
        log.add(records);
        log
    }

    pub fn add(&self, records: impl IntoIterator<Item = FakeRecord>) {
        let with_seen = |record| FakeRecord {
            seen: self.seen.clone(),
            ..record
        };
        let records = records.into_iter().map(with_seen);
        self.records.lock().unwrap().extend(records);
    }
}

impl LogStore for FakeLog {
    type Snapshot = FakeSnapshot;

    fn is_worn_out(&self) -> bool {
        let most = self.loses_threads.load(Relaxed);
        most != 0 && self.opened.load(Relaxed) >= most
    }

    fn open(&self) -> Result<FakeSnapshot, String> {
        self.opened.fetch_add(1, Relaxed);
        if self.cannot_open.load(Relaxed) {
            return Err("no rights".into());
        }
        Ok(FakeSnapshot {
            records: self.records.lock().unwrap().clone().into(),
            seen: self.seen.clone(),
            refuses_conditions: self.refuses_conditions.load(Relaxed),
            breaks_after: self.breaks_after.load(Relaxed),
        })
    }
}

pub struct FakeSnapshot {
    records: Arc<[FakeRecord]>,
    seen: Arc<Seen>,
    refuses_conditions: bool,
    breaks_after: usize,
}

impl Snapshot for FakeSnapshot {
    type Record = FakeRecord;
    type Reader = FakeReader;

    fn read(&self, order: &Order<'_>) -> Result<FakeReader, String> {
        self.seen.reads.fetch_add(1, Relaxed);
        if self.refuses_conditions && !order.conditions.is_empty() {
            return Err("unknown key".into());
        }
        let position = match order.direction {
            Direction::Forward => self
                .records
                .partition_point(|one| one.time < order.span.after),
            Direction::Backward => {
                self.seen.backward_reads.fetch_add(1, Relaxed);
                0
            }
        };
        let end = match order.direction {
            Direction::Forward => order.span.before,
            Direction::Backward => order.span.after,
        };
        Ok(FakeReader {
            records: self.records.clone(),
            seen: self.seen.clone(),
            position,
            direction: order.direction,
            end,
            conditions: order.conditions.to_vec(),
            left: match self.breaks_after {
                0 => usize::MAX,
                entries => entries,
            },
        })
    }
}

pub struct FakeReader {
    records: Arc<[FakeRecord]>,
    seen: Arc<Seen>,
    position: usize,
    direction: Direction,
    end: u64,
    conditions: Vec<Condition>,
    left: usize,
}

impl Reader for FakeReader {
    type Record = FakeRecord;

    fn next(&mut self) -> Result<Option<FakeRecord>, String> {
        self.left = self.left.checked_sub(1).ok_or("the store is gone")?;
        loop {
            let place = match self.direction {
                Direction::Forward => Some(self.position),
                Direction::Backward => self.records.len().checked_sub(self.position + 1),
            };
            let Some(record) = place.and_then(|place| self.records.get(place)) else {
                return Ok(None);
            };
            self.position += 1;
            self.seen.looked_at.fetch_add(1, Relaxed);
            let is_beyond = match self.direction {
                Direction::Forward => record.time > self.end,
                Direction::Backward => record.time < self.end,
            };
            if is_beyond || self.conditions.iter().all(|one| record.meets(one)) {
                return Ok(Some(record.clone()));
            }
        }
    }
}

#[derive(Clone)]
pub struct FakeRecord {
    pub time: u64,
    pub entry: Entry,
    seen: Arc<Seen>,
}

impl FakeRecord {
    fn meets(&self, condition: &Condition) -> bool {
        let entry = &self.entry;
        let text = |text: &str| KeyValue::Text(text.into());
        let value = match condition.key {
            "process" => text(&entry.process),
            "subsystem" => text(&entry.subsystem),
            "processIdentifier" => KeyValue::Number(entry.pid.into()),
            "logType" if entry.kind == Kind::Log => {
                let names = ["", "debug", "info", "default", "error", "fault"];
                text(names[entry.level as usize])
            }
            _ => return false,
        };
        condition.values.contains(&value)
    }
}

impl Record for FakeRecord {
    fn time_usec(&self) -> u64 {
        self.time
    }

    fn describe(&self, with_texts: bool, entry: &mut Entry) -> Result<(), String> {
        *entry = self.entry.clone();
        if with_texts {
            self.seen.texts_made.fetch_add(1, Relaxed);
        } else {
            entry.message.clear();
            entry.format.clear();
        }
        Ok(())
    }
}
