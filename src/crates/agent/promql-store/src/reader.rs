// SPDX-License-Identifier: GPL-3.0-or-later
//! The series and readers of `nd-dbengine` as those of [`nd_promql`]: the same contract in two sets of types.

use std::cell::Cell;

use nd_dbengine::engine as db;
use nd_promql::{
    stop::Stop,
    storage::{
        Found, PageReader, ReadCause, ReadError, SERIES_NAN, SeriesCounter, SeriesPage, SeriesSpan,
        SeriesWork, Slot, SlotError, SlotState, StoredSeries,
    },
};

/// The place of an extent is told in units of this size.
const BLOCK: u64 = 4096;

pub(crate) fn read_error(error: db::ReadError) -> ReadError {
    ReadError {
        cause: match error.cause {
            // the second never comes out of a reader
            db::ReadCause::Cancelled | db::ReadCause::NotCached => ReadCause::Cancelled,
            db::ReadCause::Io => ReadCause::Io,
            db::ReadCause::Extent => ReadCause::Extent,
            db::ReadCause::Checksum => ReadCause::Checksum,
            db::ReadCause::Decompression => ReadCause::Decompression,
            db::ReadCause::Descriptor => ReadCause::Descriptor,
            db::ReadCause::Payload => ReadCause::Payload,
            db::ReadCause::Expired => ReadCause::Expired,
        },
        system_errno: error.os_error.unwrap_or(0),
        file: error.file.unwrap_or(0),
        block: u32::try_from(error.offset.unwrap_or(0) / BLOCK).unwrap_or(u32::MAX),
        slot: error.slot.unwrap_or(0),
    }
}

fn slot_error(error: db::SlotError) -> SlotError {
    match error {
        db::SlotError::Read(error) => SlotError::Read(read_error(error)),
        db::SlotError::Start(error) => SlotError::Start(read_error(error)),
        db::SlotError::Add(error) => SlotError::Add(read_error(error)),
    }
}

fn page(stretch: db::Stretch) -> SeriesPage {
    SeriesPage {
        first: stretch.first,
        last: stretch.last,
        cadence: stretch.cadence,
        entries: stretch.entries,
    }
}

fn slot(slot: db::Slot) -> Slot {
    Slot {
        time: slot.time,
        value: slot.value,
        cadence: slot.cadence,
        state: match slot.state {
            db::SlotState::Number => SlotState::Number,
            db::SlotState::Empty => SlotState::Empty,
            db::SlotState::Hole => SlotState::Hole,
        },
    }
}

/// A value of a run: no value and a stored NaN are told apart.
fn put(values: &[Cell<f64>]) -> impl FnMut(usize, Option<f64>) {
    |at, value| {
        let value = match value {
            None => f64::NAN,
            Some(value) if value.is_nan() => f64::from_bits(SERIES_NAN),
            Some(value) => value,
        };
        if let Some(place) = values.get(at) {
            place.set(value);
        }
    }
}

/// Runs `work` with the counter in the type of the engine.
fn counting<R>(
    counter: Option<&mut SeriesCounter>,
    work: impl FnOnce(Option<&mut db::Counter>) -> R,
) -> R {
    let Some(counter) = counter else {
        return work(None);
    };
    let mut own = db::Counter {
        value: counter.value,
        started: counter.started,
    };
    let result = work(Some(&mut own));
    counter.value = own.value;
    counter.started = own.started;
    result
}

/// An open series with its spans.
pub struct StoredOne {
    series: db::Series,
    spans: Vec<SeriesSpan>,
}

impl StoredOne {
    pub(crate) fn new(series: db::Series) -> Self {
        let span = |span: &db::Span| SeriesSpan {
            first: span.first,
            last: span.last,
            // below the number of tiers
            tier: span.tier as u32,
            boundary: span.boundary,
            cadence: span.cadence,
            stored_to: span.stored_to,
        };
        Self {
            spans: series.spans().iter().map(span).collect(),
            series,
        }
    }
}

impl StoredSeries for StoredOne {
    type Group = db::ReadGroup;
    type Reader = Reader;

    fn spans(&self) -> &[SeriesSpan] {
        &self.spans
    }

    fn reader(&self, group: &db::ReadGroup, last: i64, only_ends: bool, absolute: bool) -> Reader {
        let options = db::ReaderOptions {
            last,
            only_ends,
            absolute,
        };
        Reader(self.series.reader(group, options))
    }
}

/// The readers of one cursor.
pub struct Reader(db::SeriesReader);

impl PageReader for Reader {
    fn set_ahead(&mut self, span: Option<usize>) {
        self.0.set_ahead(span);
    }

    fn set_ends(&mut self, first: Option<usize>, last: Option<usize>) {
        self.0.set_ends(first, last);
    }

    fn work(&self) -> SeriesWork {
        let work = self.0.work();
        SeriesWork {
            readers: work.spans,
            // The engine does not count its lookups in the cache apart from the pages that it took.
            lookups: work.lookups,
            pages: work.lookups,
            replayed: work.replayed,
            codec_prefix: work.skipped,
            counter_prefix: work.skipped_counters,
        }
    }

    fn open(&mut self, span: usize, stop: &Stop<'_>) -> Result<(), ReadError> {
        let cancelled = || stop.check().is_err();
        self.0.open(span, &cancelled).map_err(read_error)
    }

    fn close(&mut self, span: usize, _: &Stop<'_>) {
        self.0.close(span);
    }

    fn next_page(
        &mut self,
        span: usize,
        keep_from: i64,
        stop: &Stop<'_>,
    ) -> Result<Found, ReadError> {
        let cancelled = || stop.check().is_err();
        let found = self.0.next_page(span, keep_from, &cancelled);
        Ok(match found.map_err(read_error)? {
            db::Found::Page(found) => Found::Page(page(found)),
            db::Found::Hole(found) => Found::Gap(page(found)),
            db::Found::End => Found::End,
        })
    }

    fn front_page(&self, span: usize) -> Option<SeriesPage> {
        self.0.front_page(span).map(page)
    }

    fn values(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut SeriesCounter>,
        values: &[Cell<f64>],
    ) -> Result<usize, SlotError> {
        counting(counter, |counter| {
            self.0
                .values(span, position, counter, values.len(), put(values))
        })
        .map_err(slot_error)
    }

    fn unread(&mut self, span: usize, replay: bool, count: u32) {
        self.0.unread(span, replay, count);
    }

    fn slot(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut SeriesCounter>,
        _: &Stop<'_>,
    ) -> Result<Slot, SlotError> {
        counting(counter, |counter| self.0.slot(span, position, counter))
            .map(slot)
            .map_err(slot_error)
    }

    fn take(&mut self, counter: &mut SeriesCounter, _: &Stop<'_>) -> Result<f64, SlotError> {
        let mut own = db::Counter {
            value: counter.value,
            started: counter.started,
        };
        let sum = self.0.take(&mut own);
        counter.value = own.value;
        counter.started = own.started;
        sum.map_err(slot_error)
    }

    fn replay_reached(&mut self, span: usize, time: i64) -> bool {
        self.0.replay_reached(span, time)
    }

    fn replay_begin(
        &mut self,
        span: usize,
        first: i64,
        last: i64,
        stop: &Stop<'_>,
    ) -> Result<(), ReadError> {
        let cancelled = || stop.check().is_err();
        self.0
            .replay_begin(span, first, last, &cancelled)
            .map_err(read_error)
    }

    fn replay_extend(&mut self, span: usize, last: i64) -> Result<(), ReadError> {
        self.0.replay_extend(span, last).map_err(read_error)
    }

    fn replay_next(
        &mut self,
        span: usize,
        counter: Option<&mut SeriesCounter>,
        values: &[Cell<f64>],
        stop: &Stop<'_>,
    ) -> Result<Option<(Slot, usize)>, SlotError> {
        let cancelled = || stop.check().is_err();
        counting(counter, |counter| {
            self.0
                .replay_next(span, counter, values.len(), put(values), &cancelled)
        })
        .map(|found| found.map(|(found, more)| (slot(found), more)))
        .map_err(slot_error)
    }

    fn replay_stop(&mut self, span: usize, keep_position: bool) {
        self.0.replay_stop(span, keep_position);
    }

    fn release(&mut self, span: usize, first: i64, stop: &Stop<'_>) -> Result<(), ReadError> {
        let cancelled = || stop.check().is_err();
        self.0.release(span, first, &cancelled).map_err(read_error)
    }

    fn trim(&mut self, span: usize, first: i64) {
        self.0.trim(span, first);
    }
}
