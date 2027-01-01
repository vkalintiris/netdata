// SPDX-License-Identifier: GPL-3.0-or-later
//! One query: reads the log for `logs-query`, row by row.

use std::{ops::ControlFlow, time::Instant};

use logs_query::{
    ALL_SOURCES, Direction, Field, Fields, LogSource, ReadWindow, Rows, Source, SourceOption,
    SourceSelection,
};

use crate::{
    columns::{Column, FACETS, FIELDS},
    known::KnownValues,
    log_store::{Entry, LogStore, Order, Reader, Record, Snapshot},
    predicate::{Condition, conditions},
    row::Row,
    steps::{MOST_ENTRIES, Span, Steps},
};

const SOURCE: SourceOption = SourceOption {
    id: "all",
    name: "macOS unified log",
    info: "Native macOS unified log store queried through Apple's OSLog framework.",
    pill: "native",
    default_selected: true,
};
/// What a request may call it, in any case.
const SOURCE_NAMES: [&str; 3] = [SOURCE.id, "system", "macos-unified-log"];
pub const SOURCE_GROUPS: &[(&str, u64)] = &[(SOURCE.id, ALL_SOURCES)];

const PROGRESS_PARTS: usize = 10_000;

/// A window that ends at most so long ago is read backward from the newest entry. All entries after the window are read
/// then too, at about 70,000 each second.
const NEARLY_NOW_USEC: u64 = 10_000_000;

/// Entries this close to each other may be in the wrong order.
const DISORDER_USEC: u64 = 1_000;

/// How often to ask whether the query is over.
const ENTRIES_PER_CHECK: usize = 64;

pub type RecordOf<S> = <<S as LogStore>::Snapshot as Snapshot>::Record;

pub struct Query<'a, S> {
    pub store: &'a S,
    pub known: &'a KnownValues,
    pub now_usec: u64,
}

impl<S: LogStore> Query<'_, S> {
    fn open(&self) -> Result<S::Snapshot, String> {
        self.store
            .open()
            .inspect_err(|error| tracing::error!("cannot open the unified log: {error}"))
    }
}

impl<S: LogStore> LogSource for Query<'_, S> {
    type Handle = RecordOf<S>;

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn sources(&self) -> Vec<Source> {
        vec![Source {
            name: SOURCE.name.to_owned(),
            groups: ALL_SOURCES,
            disorder_usec: DISORDER_USEC,
            ..Source::default()
        }]
    }

    fn source_options(&self) -> Option<Vec<SourceOption>> {
        Some(vec![SOURCE])
    }

    fn is_selected(&self, source: &Source, selection: &SourceSelection) -> bool {
        let is_ours = |name: &String| {
            SOURCE_NAMES
                .iter()
                .any(|one| name.eq_ignore_ascii_case(one))
        };
        // `includes` knows patterns such as `macos*`; the plain names are taken in any case
        selection.includes(source.groups, SOURCE_NAMES) || selection.names.iter().any(is_ours)
    }

    fn sources_version(&self) -> u64 {
        1
    }

    fn progress_parts(&self) -> usize {
        PROGRESS_PARTS
    }

    fn found_values(&self, field: &str, values: &[&[u8]]) {
        if FACETS.iter().any(|column| column.name() == field) {
            self.known.add(field, values);
        }
    }

    fn known_values(&self, field: &str) -> Vec<Vec<u8>> {
        self.known.of(field)
    }

    fn read(
        &self,
        _: &Source,
        window: &ReadWindow,
        rows: &mut Rows<'_, '_, RecordOf<S>>,
    ) -> Result<(), String> {
        let mut reading = Reading {
            snapshot: self.open()?,
            conditions: conditions(rows.filters()),
            window: Span {
                after: window.after_usec,
                before: window.before_usec,
            },
            direction: window.direction,
            with_texts: window.has_search,
            rows,
            looked_at: 0,
            entry: Entry::default(),
            row: Row::default(),
        };
        let ends_now = window.before_usec.saturating_add(NEARLY_NOW_USEC) >= self.now_usec;
        match reading.run(ends_now) {
            Ok(()) | Err(End::Over) => Ok(()),
            Err(End::Failed(error)) => {
                tracing::error!("cannot read the log: {error}");
                Err(error)
            }
        }
    }

    fn complete(&self, record: RecordOf<S>, fields: &mut Fields) {
        let mut entry = Entry::default();
        if let Err(error) = record.describe(true, &mut entry) {
            tracing::error!("cannot read the texts of an entry of the log: {error}");
            return;
        }
        for (column, text) in [
            (Column::Message, entry.message),
            (Column::FormatString, entry.format),
        ] {
            if !text.is_empty() {
                fields.insert(column.name().to_owned(), vec![text.into_bytes()]);
            }
        }
    }
}

/// Why a reading ends before the end of its window.
enum End {
    /// The query needs no more entries, its time is over, or nobody waits for it. The rows know which.
    Over,
    Failed(String),
}

impl From<String> for End {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

/// The entries of a step that is read forward, to be shown backward.
enum Held<R> {
    All(Vec<(u64, R)>),
    /// There are more than a step may hold. The last one that was read has this time.
    TooMany(u64),
}

/// The reading of one window.
struct Reading<'a, 'r, 'c, N: Snapshot> {
    snapshot: N,
    /// Empty when the store refused them.
    conditions: Vec<Condition>,
    window: Span,
    direction: Direction,
    with_texts: bool,
    rows: &'a mut Rows<'r, 'c, N::Record>,
    looked_at: usize,
    entry: Entry,
    row: Row,
}

impl<N: Snapshot> Reading<'_, '_, '_, N> {
    fn run(&mut self, ends_now: bool) -> Result<(), End> {
        // A long way without an entry that meets the conditions could not be interrupted. Steps end it.
        let has_conditions = !self.conditions.is_empty();
        match self.direction {
            Direction::Backward if ends_now && !has_conditions => {
                self.read_through(self.window).map(|_| ())
            }
            Direction::Forward if !has_conditions => {
                self.in_steps(Steps::whole(self.window, self.direction))
            }
            _ => self.in_steps(Steps::new(self.window, self.direction)),
        }
    }

    fn in_steps(&mut self, mut steps: Steps) -> Result<(), End> {
        while let Some(span) = steps.current() {
            self.check()?;
            let started = Instant::now();
            let entries = match self.direction {
                Direction::Forward => self.read_through(span)?,
                Direction::Backward => match self.hold(span, steps.can_shrink())? {
                    Held::All(records) => {
                        let entries = records.len();
                        for (time, record) in records.into_iter().rev() {
                            self.add(time, record)?;
                        }
                        entries
                    }
                    Held::TooMany(reached) => {
                        steps.shrink(reached);
                        continue;
                    }
                },
            };
            steps.done(entries, started.elapsed());
            self.show_progress(match self.direction {
                Direction::Forward => span.before,
                Direction::Backward => span.after,
            });
        }
        Ok(())
    }

    /// Gives the entries of a span to the rows in the order of the store, and says how many there are.
    fn read_through(&mut self, span: Span) -> Result<usize, End> {
        let mut reader = self.start(span, self.direction)?;
        let mut entries = 0;
        while let Some((time, record)) = self.next_in(&mut reader, span, self.direction)? {
            self.add(time, record)?;
            entries += 1;
            if entries % ENTRIES_PER_CHECK == 0 {
                self.show_progress(time);
            }
        }
        Ok(entries)
    }

    fn hold(&mut self, span: Span, is_limited: bool) -> Result<Held<N::Record>, End> {
        let mut reader = self.start(span, Direction::Forward)?;
        let mut records = Vec::new();
        while let Some((time, record)) = self.next_in(&mut reader, span, Direction::Forward)? {
            if is_limited && records.len() == MOST_ENTRIES {
                return Ok(Held::TooMany(time));
            }
            records.push((time, record));
        }
        Ok(Held::All(records))
    }

    fn start(&mut self, span: Span, direction: Direction) -> Result<N::Reader, End> {
        let span = Span {
            after: span.after.saturating_sub(DISORDER_USEC),
            before: span.before.saturating_add(DISORDER_USEC),
        };
        self.snapshot.check()?;
        let without_conditions = Order {
            span,
            direction,
            conditions: &[],
        };
        if !self.conditions.is_empty() {
            let order = Order {
                conditions: &self.conditions,
                ..without_conditions
            };
            match self.snapshot.read(&order) {
                Ok(reader) => return Ok(reader),
                Err(error) => {
                    tracing::warn!("the log store refuses a filter, reading without it: {error}");
                    self.conditions.clear();
                }
            }
        }
        Ok(self.snapshot.read(&without_conditions)?)
    }

    /// The next entry that is in the span. `None` is the end of the span or of the store.
    fn next_in(
        &mut self,
        reader: &mut N::Reader,
        span: Span,
        direction: Direction,
    ) -> Result<Option<(u64, N::Record)>, End> {
        while let Some(record) = reader.next()? {
            self.looked_at += 1;
            if self.looked_at.is_multiple_of(ENTRIES_PER_CHECK) {
                self.check()?;
            }
            let time = record.time_usec();
            if (span.after..=span.before).contains(&time) && time != 0 {
                return Ok(Some((time, record)));
            }
            let is_beyond = match direction {
                Direction::Forward => time > span.before.saturating_add(DISORDER_USEC),
                Direction::Backward => time != 0 && time < span.after.saturating_sub(DISORDER_USEC),
            };
            if is_beyond {
                break;
            }
        }
        Ok(None)
    }

    fn add(&mut self, time: u64, record: N::Record) -> Result<(), End> {
        record.describe(self.with_texts, &mut self.entry)?;
        self.row.fill(&self.entry);
        match self.rows.add(time, &self.row.values(), || record) {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(()) => Err(End::Over),
        }
    }

    fn check(&mut self) -> Result<(), End> {
        match self.rows.check() {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(()) => Err(End::Over),
        }
    }

    /// The window is done up to this time.
    fn show_progress(&mut self, time: u64) {
        let Span { after, before } = self.window;
        let done = match self.direction {
            Direction::Forward => time.saturating_sub(after),
            Direction::Backward => before.saturating_sub(time),
        };
        let share = done as f64 / before.saturating_sub(after).max(1) as f64;
        self.rows
            .set_progress((share * PROGRESS_PARTS as f64) as usize);
    }
}
