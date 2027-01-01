// SPDX-License-Identifier: GPL-3.0-or-later
//! One query: reads the channels for `logs-query`, row by row.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
    io,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use chrono::DateTime;
use logs_query::{Direction, Field, Fields, LogSource, ReadWindow, Rows, Source, last_value};

use crate::{
    accounts::{Accounts, PATIENCE, User},
    channels::{Found, is_disordered, may_grow},
    columns::{Column, FIELDS},
    event_log::{Event, EventLog, Guid, NameKind, Reader},
    publishers::{Publisher, Publishers},
    row::{Row, RowNames},
    xml,
};

/// So many events in a row beyond the end of the window are the end of a channel whose events are in order. A few can be
/// there before, as programs write at the same time.
const BEYOND_THE_END: usize = 10;

/// How often to ask whether the query is over, which needs the time and that is slow on some machines.
const ROWS_PER_CHECK: u32 = 256;

pub struct Query<'a, L: EventLog> {
    event_log: &'a L,
    publishers: &'a Publishers,
    accounts: &'a Accounts,
    channels: Arc<Found>,
    /// True when only the channels are asked for, and not their events.
    is_info: bool,
    direction: Direction,
    /// The publishers of this query. Their files stay open until its end.
    open: RefCell<OpenPublishers<L>>,
    /// What is left of the time to wait for names of users.
    patience: Cell<Duration>,
}

/// By name, and then by id.
type OpenPublishers<L> = HashMap<String, Vec<(Option<Guid>, Rc<OpenPublisher<L>>)>>;

struct OpenPublisher<L: EventLog> {
    known: Arc<Publisher>,
    files: Files<L>,
}

/// The files of a publisher, which are opened when the first one needs them.
struct Files<L: EventLog> {
    name: String,
    opened: OnceCell<Option<L::Publisher>>,
}

impl<L: EventLog> Files<L> {
    fn get(&self, event_log: &L) -> Option<&L::Publisher> {
        let open = || match self.name.as_str() {
            "" => None,
            name => event_log.publisher(name).ok(),
        };
        self.opened.get_or_init(open).as_ref()
    }
}

/// An event on the page, which gets its message at the end.
pub struct PageEvent<L: EventLog> {
    handle: L::Handle,
    publisher: Rc<OpenPublisher<L>>,
}

impl<'a, L: EventLog> Query<'a, L> {
    pub fn new(
        event_log: &'a L,
        publishers: &'a Publishers,
        accounts: &'a Accounts,
        channels: Arc<Found>,
    ) -> Self {
        Self {
            event_log,
            publishers,
            accounts,
            channels,
            is_info: false,
            direction: Direction::Backward,
            open: RefCell::default(),
            patience: Cell::new(PATIENCE),
        }
    }

    /// Takes from the request what decides how the channels are listed.
    pub fn for_request(self, request: &serde_json::Value) -> Self {
        let is_forward = request.get("direction").and_then(|one| one.as_str()) == Some("forward");
        Self {
            is_info: request.get("info").and_then(|one| one.as_bool()) == Some(true),
            direction: match is_forward {
                true => Direction::Forward,
                false => Direction::Backward,
            },
            ..self
        }
    }

    fn publisher_of(&self, event: &Event) -> Rc<OpenPublisher<L>> {
        let mut open = self.open.borrow_mut();
        let with_name = open.get(&event.provider);
        let found = with_name.and_then(|all| all.iter().find(|(id, _)| *id == event.provider_id));
        if let Some((_, publisher)) = found {
            return publisher.clone();
        }
        let files = Files {
            name: event.provider.clone(),
            opened: OnceCell::new(),
        };
        let names = || {
            let files = files.get(self.event_log)?;
            Some(self.event_log.names(files))
        };
        let known = self.publishers.of(event, names);
        let publisher = Rc::new(OpenPublisher { known, files });
        let with_name = open.entry(event.provider.clone()).or_default();
        with_name.push((event.provider_id, publisher.clone()));
        publisher
    }

    fn names<'s>(
        &self,
        source: &'s Source,
        event: &Event,
        handle: &L::Handle,
        publisher: &OpenPublisher<L>,
        has_search: bool,
    ) -> RowNames<'s> {
        let name = |kind| {
            let ask = || {
                let files = publisher.files.get(self.event_log);
                self.event_log.name(files, handle, kind)
            };
            publisher.known.name(event, kind, ask)
        };
        RowNames {
            channel: &source.name,
            api: publisher.known.api,
            level: name(NameKind::Level),
            task: name(NameKind::Task),
            opcode: name(NameKind::Opcode),
            keywords: name(NameKind::Keywords),
            user: self.user_of(event),
            texts: match has_search {
                true => self.texts(handle, publisher),
                false => String::new(),
            },
        }
    }

    fn user_of(&self, event: &Event) -> Option<Arc<User>> {
        let sid = event.user.as_slice();
        let sid_text = || self.event_log.sid_text(sid);
        (!sid.is_empty()).then(|| self.accounts.user(sid, sid_text, &self.patience))
    }

    /// The message and the data, for a search.
    fn texts(&self, handle: &L::Handle, publisher: &OpenPublisher<L>) -> String {
        let xml = self.event_log.xml(None, handle).unwrap_or_default();
        let files = publisher.files.get(self.event_log);
        let message = files.and_then(|files| self.event_log.message(files, handle).ok());
        let message = message.or_else(|| xml::rendered_message(&xml));
        let mut texts = message.unwrap_or_default();
        texts.push('\n');
        texts.push_str(&xml::data_values(&xml));
        texts
    }
}

impl<L: EventLog> LogSource for Query<'_, L> {
    type Handle = PageEvent<L>;

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn sources(&self) -> Vec<Source> {
        let mut sources = self.channels.sources.clone();
        if self.is_info {
            return sources;
        }
        // The engine reads those first that are known to be good for the page. It keeps this order where it does not know.
        match self.direction {
            Direction::Backward => {
                sources.sort_by_key(|one| std::cmp::Reverse(one.facts.last_usec));
            }
            Direction::Forward => sources.sort_by_key(|one| one.facts.first_usec),
        }
        for source in sources.iter_mut().filter(|source| may_grow(source)) {
            source.facts.last_usec = None;
        }
        sources
    }

    fn sources_version(&self) -> u64 {
        self.channels.version
    }

    fn read(
        &self,
        source: &Source,
        window: &ReadWindow,
        rows: &mut Rows<'_, '_, PageEvent<L>>,
    ) -> Result<(), String> {
        let text = |error: io::Error| error.to_string();
        let (mut event, mut row) = (Event::default(), Row::default());
        let is_disordered = is_disordered(source);
        let xpath = match is_disordered {
            true => xpath(window),
            false => "*".to_owned(),
        };
        let reader = self.event_log.read(&source.name, &xpath, window.direction);
        let mut reader = reader.map_err(text)?;
        if !is_disordered {
            let is_over = || rows.check().is_break();
            let started = go_to_start(&mut reader, window, source.disorder_usec, is_over);
            if !started.map_err(text)? {
                return Ok(());
            }
        }
        let (mut beyond, mut outside) = (0, 0_u32);
        loop {
            let handle = match reader.next(&mut event) {
                Ok(Some(handle)) => handle,
                Ok(None) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                    if rows.check().is_break() {
                        return Ok(());
                    }
                    continue;
                }
                Err(error) => return Err(text(error)),
            };
            let time = event.time_usec;
            if !(window.after_usec..=window.before_usec).contains(&time) {
                let is_beyond = match window.direction {
                    _ if is_disordered => false,
                    Direction::Backward => time < window.after_usec,
                    Direction::Forward => time > window.before_usec,
                };
                beyond = if is_beyond { beyond + 1 } else { 0 };
                outside = outside.wrapping_add(1);
                let is_check_due = outside.is_multiple_of(ROWS_PER_CHECK);
                if beyond >= BEYOND_THE_END || is_check_due && rows.check().is_break() {
                    return Ok(());
                }
                continue;
            }
            beyond = 0;
            let publisher = self.publisher_of(&event);
            let names = self.names(source, &event, &handle, &publisher, window.has_search);
            row.fill(&event, &names);
            let for_page = || PageEvent { handle, publisher };
            if rows.add(time, &row.values(), for_page).is_break() {
                return Ok(());
            }
        }
    }

    fn complete(&self, event: PageEvent<L>, fields: &mut Fields) {
        let files = event.publisher.files.get(self.event_log);
        let xml = self
            .event_log
            .xml(files, &event.handle)
            // without its files the publisher has no texts, but the event is still there
            .or_else(|_| self.event_log.xml(None, &event.handle))
            .unwrap_or_default();
        let value = |column: Column| {
            let value = last_value(fields, column.name()).unwrap_or_default();
            String::from_utf8_lossy(value).into_owned()
        };
        let text = xml::rendered_message(&xml).or_else(|| {
            let message = self.event_log.message(files?, &event.handle).ok()?;
            (!message.is_empty()).then_some(message)
        });
        let (id, provider) = (value(Column::EventId), value(Column::Provider));
        let message = xml::message(text, &xml, &id, &provider);
        for (column, text) in [(Column::Message, message), (Column::Xml, xml)] {
            fields.insert(column.name().to_owned(), vec![text.into_bytes()]);
        }
    }
}

/// Goes to where the window begins, by looking at a few events only. This needs events in the order of their times, or
/// nearly so. It says whether there is anything to read.
///
/// Windows could select by time too, but then it compares every event of the channel, which takes a second for each
/// 100,000, and it does so again each time that somebody waits for new ones.
///
/// Where the clock was set back in the middle of a channel, the same times are there twice. A window in them may get the
/// events of one side only: the other is not found by this search, or it is behind the events that end the reading.
fn go_to_start(
    reader: &mut impl Reader,
    window: &ReadWindow,
    disorder_usec: u64,
    mut is_over: impl FnMut() -> bool,
) -> io::Result<bool> {
    let is_early = |time: u64| match window.direction {
        Direction::Backward => time > window.before_usec.saturating_add(disorder_usec),
        Direction::Forward => time.saturating_add(disorder_usec) < window.after_usec,
    };
    let mut event = Event::default();
    // True when there is such an event and it comes before the window. The next one to read is the one behind it.
    let mut is_early_at = |reader: &mut _, position| -> io::Result<bool> {
        if !Reader::go_to(reader, position)? {
            return Ok(false);
        }
        loop {
            match Reader::next(reader, &mut event) {
                Ok(found) => return Ok(found.is_some() && is_early(event.time_usec)),
                Err(error) if error.kind() == io::ErrorKind::TimedOut && !is_over() => {}
                Err(error) => return Err(error),
            }
        }
    };
    for _ in 0..3 {
        if !is_early_at(reader, 0)? {
            break;
        }
        let (mut early, mut later) = (0, 1);
        while is_early_at(reader, later)? {
            (early, later) = (later, later * 2);
        }
        while later - early > 1 {
            let middle = early.midpoint(later);
            match is_early_at(reader, middle)? {
                true => early = middle,
                false => later = middle,
            }
        }
        // Windows drops the oldest events of a full channel, and then all others have new positions
        if is_early_at(reader, early)? {
            return Ok(true);
        }
    }
    reader.go_to(0)
}

/// Selects the events of a window.
fn xpath(window: &ReadWindow) -> String {
    // Windows looks at milliseconds only
    let after = (window.after_usec != 0)
        .then(|| time_text(window.after_usec))
        .flatten()
        .map(|time| format!("@SystemTime>='{time}'"));
    let before = time_text(window.before_usec.saturating_add(1000))
        .map(|time| format!("@SystemTime<='{time}'"));
    match after.into_iter().chain(before).collect::<Vec<_>>() {
        conditions if conditions.is_empty() => "*".to_owned(),
        conditions => format!("*[System[TimeCreated[{}]]]", conditions.join(" and ")),
    }
}

/// `None` for a time after the year 9999, which stands for no end.
fn time_text(usec: u64) -> Option<String> {
    const END: i64 = 253_402_300_800_000_000;
    let usec = i64::try_from(usec).ok().filter(|usec| *usec < END)?;
    let time = DateTime::from_timestamp_micros(usec)?;
    Some(time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Relaxed;

    use super::*;
    use crate::fake::{FakeLog, SECOND, START, event};

    fn window(after_usec: u64, before_usec: u64, direction: Direction) -> ReadWindow {
        ReadWindow {
            after_usec,
            before_usec,
            direction,
            has_search: false,
        }
    }

    #[test]
    fn windows_selects_by_time() {
        let times = window(
            1_700_000_000_123_456,
            1_700_000_001_999_999,
            Direction::Forward,
        );
        let (after, before) = ("2023-11-14T22:13:20.123Z", "2023-11-14T22:13:22.000Z");
        assert_eq!(
            xpath(&times),
            format!("*[System[TimeCreated[@SystemTime>='{after}' and @SystemTime<='{before}']]]")
        );
        assert_eq!(xpath(&window(0, u64::MAX, Direction::Forward)), "*");
    }

    /// The first event that is read, and how many were looked at before.
    fn start(log: &FakeLog, window: &ReadWindow) -> (Option<u64>, usize) {
        let mut reader = log.read("A", "*", window.direction).unwrap();
        let before = log.given.load(Relaxed);
        let has_any = go_to_start(&mut reader, window, 2 * SECOND, || false).unwrap();
        let cost = log.given.load(Relaxed) - before;
        let mut event = Event::default();
        if !has_any {
            return (None, cost);
        }
        loop {
            if let Ok(found) = reader.next(&mut event) {
                return (found.map(|event| event.record), cost);
            }
        }
    }

    #[test]
    fn the_start_of_a_window_is_found_in_a_few_steps() {
        // one each second, and the first has number 1
        let log = FakeLog::new(&[("A", (0..5000).map(event).collect())]);
        let at = |second: u64| START + second * SECOND;
        for (after, before, direction, first) in [
            (at(3000), at(3100), Direction::Forward, Some(2999)),
            (at(3000), at(3100), Direction::Backward, Some(3103)),
            (at(4999), u64::MAX, Direction::Forward, Some(4998)),
            (0, at(0), Direction::Backward, Some(3)),
            (at(9000), u64::MAX, Direction::Forward, None),
            (0, at(0) - 9 * SECOND, Direction::Backward, None),
        ] {
            let (found, cost) = start(&log, &window(after, before, direction));
            assert_eq!(found, first, "{after} {before}");
            assert!(cost <= 30, "{cost}");
        }
        // at the edge of the channel there is nothing to search
        assert_eq!(
            start(&log, &window(0, at(9), Direction::Forward)),
            (Some(1), 1)
        );
        let newest = window(at(4000), u64::MAX, Direction::Backward);
        assert_eq!(start(&log, &newest), (Some(5000), 1));
        let empty = FakeLog::new(&[("A", vec![])]);
        assert_eq!(start(&empty, &newest), (None, 0));
    }
}
