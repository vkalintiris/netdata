// SPDX-License-Identifier: GPL-3.0-or-later
//! An event log in memory, for the tests.

use std::{
    collections::BTreeMap,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use logs_query::Direction;

use crate::event_log::{
    Account, ChannelConfig, ChannelType, Event, EventLog, NameKind, Names, Reader, Size,
};

pub const START: u64 = 1_700_000_000_000_000;
pub const SECOND: u64 = 1_000_000;

/// The ids of users. The name of the slow one comes only when the test wants it.
pub const SYSTEM: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
pub const SLOW_USER: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0];

/// An event so many seconds after [`START`].
pub fn event(seconds: u64) -> Event {
    Event {
        time_usec: START + seconds * SECOND,
        computer: "host".into(),
        provider: "Test".into(),
        id: 7,
        level: 4,
        ..Event::default()
    }
}

#[derive(Default)]
pub struct FakeLog {
    /// The events of each channel in the order in which they came.
    channels: Mutex<BTreeMap<String, Vec<Event>>>,
    /// Channels that exist and cannot be read.
    failing: Mutex<Vec<String>>,
    /// Channels that fail after so many events.
    pub breaks_after: Mutex<BTreeMap<String, usize>>,
    /// Publishers whose files are missing.
    pub not_installed: Mutex<Vec<String>>,
    reads: AtomicUsize,
    pub texts_made: AtomicUsize,
    /// The events that came out of all readers.
    pub given: Arc<AtomicUsize>,
    accounts: AtomicUsize,
    slow_user_answers: Mutex<bool>,
    changed: Condvar,
}

impl FakeLog {
    pub fn new(channels: &[(&str, Vec<Event>)]) -> Self {
        let log = Self::default();
        for (name, events) in channels {
            log.channels.lock().unwrap().insert((*name).into(), vec![]);
            for event in events {
                log.add(name, event.clone());
            }
        }
        log
    }

    pub fn add(&self, channel: &str, mut event: Event) {
        let mut channels = self.channels.lock().unwrap();
        let events = channels.entry(channel.into()).or_default();
        event.record = events.len() as u64 + 1;
        events.push(event);
    }

    pub fn fail_channel(&self, name: &str) {
        self.channels.lock().unwrap().insert(name.into(), vec![]);
        self.failing.lock().unwrap().push(name.into());
    }

    pub fn reads(&self) -> usize {
        self.reads.load(Relaxed)
    }

    pub fn accounts_asked(&self) -> usize {
        self.accounts.load(Relaxed)
    }

    pub fn let_slow_user_answer(&self) {
        *self.slow_user_answers.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn events(&self, channel: &str) -> io::Result<Vec<Event>> {
        if self
            .failing
            .lock()
            .unwrap()
            .iter()
            .any(|one| one == channel)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let channels = self.channels.lock().unwrap();
        channels
            .get(channel)
            .cloned()
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}

pub struct FakeReader {
    events: Vec<Event>,
    position: usize,
    breaks_after: Option<usize>,
    given: Arc<AtomicUsize>,
    /// Every second call says that it takes longer.
    is_slow: bool,
}

impl Reader for FakeReader {
    type Handle = Event;

    fn go_to(&mut self, position: u64) -> io::Result<bool> {
        self.position = position as usize;
        Ok(self.position < self.events.len())
    }

    fn next(&mut self, event: &mut Event) -> io::Result<Option<Event>> {
        self.is_slow = !self.is_slow;
        if self.is_slow {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(left) = &mut self.breaks_after {
            *left = left
                .checked_sub(1)
                .ok_or_else(|| io::Error::other("the log was cleared"))?;
        }
        let next = self.events.get(self.position).cloned();
        Ok(next.inspect(|next| {
            self.position += 1;
            self.given.fetch_add(1, Relaxed);
            *event = next.clone();
        }))
    }
}

impl EventLog for FakeLog {
    type Handle = Event;
    type Publisher = String;
    type Reader = FakeReader;

    fn channels(&self) -> io::Result<Vec<String>> {
        Ok(self.channels.lock().unwrap().keys().cloned().collect())
    }
    fn config(&self, channel: &str) -> io::Result<ChannelConfig> {
        let is_forwarded = channel == "ForwardedEvents";
        Ok(ChannelConfig {
            channel_type: ChannelType::Operational,
            is_enabled: true,
            owner: match is_forwarded {
                true => "Microsoft-Windows-EventCollector".into(),
                false => String::new(),
            },
            ..ChannelConfig::default()
        })
    }
    fn size(&self, channel: &str) -> io::Result<Size> {
        let events = self.events(channel)?.len() as u64;
        Ok(Size {
            bytes: 69_632,
            events,
        })
    }
    /// It does not understand the XPath, and gives all events.
    fn read(&self, channel: &str, _: &str, direction: Direction) -> io::Result<FakeReader> {
        let mut events = self.events(channel)?;
        self.reads.fetch_add(1, Relaxed);
        if direction == Direction::Backward {
            events.reverse();
        }
        Ok(FakeReader {
            events,
            position: 0,
            breaks_after: self.breaks_after.lock().unwrap().get(channel).copied(),
            given: self.given.clone(),
            is_slow: false,
        })
    }

    fn publisher(&self, name: &str) -> io::Result<String> {
        match self
            .not_installed
            .lock()
            .unwrap()
            .iter()
            .any(|one| one == name)
        {
            true => Err(io::ErrorKind::NotFound.into()),
            false => Ok(name.into()),
        }
    }
    fn names(&self, _: &String) -> Names {
        Names {
            tasks: vec![(1, "Logon".into())],
            has_files: true,
            ..Names::default()
        }
    }
    fn name(&self, _: Option<&String>, _: &Event, _: NameKind) -> Option<String> {
        None
    }
    fn xml(&self, publisher: Option<&String>, event: &Event) -> io::Result<String> {
        self.texts_made.fetch_add(1, Relaxed);
        let rendered = match publisher {
            Some(name) => format!(
                "<RenderingInfo><Message>{name} says &quot;{}&quot;</Message></RenderingInfo>",
                event.record
            ),
            None => String::new(),
        };
        Ok(format!(
            "<Event><System/><EventData><Data>value{}</Data></EventData>{rendered}</Event>",
            event.record
        ))
    }
    fn message(&self, publisher: Option<&String>, event: &Event) -> io::Result<String> {
        let name = publisher.ok_or(io::ErrorKind::NotFound)?;
        Ok(format!("{name} says \"{}\"", event.record))
    }

    fn sid_text(&self, sid: &[u8]) -> Option<String> {
        Some(format!("S-1-5-{}", sid.get(8)?))
    }
    fn account(&self, sid: &[u8]) -> Option<Account> {
        self.accounts.fetch_add(1, Relaxed);
        let (domain, name) = match sid {
            SYSTEM => ("NT AUTHORITY", "SYSTEM"),
            _ => {
                let answers = self.slow_user_answers.lock().unwrap();
                let _ready = self.changed.wait_while(answers, |answers| !*answers);
                ("FAR", "slow")
            }
        };
        Some(Account {
            domain: domain.into(),
            name: name.into(),
        })
    }
}
