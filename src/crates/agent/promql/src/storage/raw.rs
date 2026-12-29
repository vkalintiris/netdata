// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/storage/raw.rs at 5e09cda807: the same interface over the traits of `pages`.
//! The readers of a cursor, with the values that they have read ahead.
use super::{
    Found, PageReader, PageStore, ReadError, ReadGroup, SERIES_MAX_SPANS, SERIES_MAX_VALUES,
    SERIES_NAN, Series, SeriesCounter, SeriesPage, SeriesWork, Slot, SlotError, StoredSeries,
};
use crate::stop::Stop;
use std::cell::Cell;

/// The readers of one cursor.
///
/// Invariant: bit `n` of `open` says that span `n` has a reader.
pub(super) struct Readers<P: PageStore> {
    raw: <P::Series as StoredSeries>::Reader,
    open: u16,
    series: Series<P>,
    group: ReadGroup<P>,
}

const _: () = assert!(SERIES_MAX_SPANS <= u16::BITS as usize);

/// Values that were read ahead. They are in the group until it reads the next ones.
#[derive(Clone, Copy, Default)]
pub(super) struct Run {
    turn: u64,
    next: u32,
    end: u32,
}

impl Run {
    #[inline(always)]
    pub(super) fn len(&self) -> u32 {
        self.end - self.next
    }
}

impl<P: PageStore> Readers<P> {
    pub(super) fn new(
        series: Series<P>,
        group: ReadGroup<P>,
        last: i64,
        only_ends: bool,
        absolute: bool,
    ) -> Self {
        let raw = series
            .stored()
            .reader(group.stored(), last, only_ends, absolute);
        Self {
            raw,
            open: 0,
            series,
            group,
        }
    }

    pub(super) fn series(&self) -> &Series<P> {
        &self.series
    }

    #[inline(always)]
    pub(super) fn is_open(&self, span: usize) -> bool {
        span < SERIES_MAX_SPANS && self.open >> span & 1 == 1
    }

    pub(super) fn open(&mut self, span: usize, stop: &Stop<'_>) -> Result<(), ReadError> {
        debug_assert!(span < self.series.spans().len() && !self.is_open(span));
        self.raw.open(span, stop)?;
        self.open |= 1 << span;
        Ok(())
    }

    pub(super) fn close(&mut self, span: usize, stop: &Stop<'_>) {
        self.open &= !(1 << span);
        self.raw.close(span, stop);
    }

    pub(super) fn set_ahead(&mut self, span: Option<usize>) {
        self.raw.set_ahead(span);
    }

    pub(super) fn set_ends(&mut self, first: Option<usize>, last: Option<usize>) {
        self.raw.set_ends(first, last);
    }

    pub(super) fn work(&self) -> SeriesWork {
        self.raw.work()
    }

    pub(super) fn next_page(
        &mut self,
        span: usize,
        keep_from: i64,
        stop: &Stop<'_>,
    ) -> Result<Found, ReadError> {
        self.raw.next_page(span, keep_from, stop)
    }

    pub(super) fn front_page(&self, span: usize) -> Option<SeriesPage> {
        self.raw.front_page(span)
    }

    /// Reads up to `count` values of the front page, which is there and has the first one. A `counter` has started, and is
    /// then after the last of them.
    pub(super) fn read_values(
        &mut self,
        span: usize,
        position: u32,
        count: u32,
        mut counter: Option<&mut SeriesCounter>,
        run: &mut Run,
    ) -> Result<(), SlotError> {
        let turn = self.take_turn();
        let room = self.group.values(count as usize);
        let read = self
            .raw
            .values(span, position, counter.as_deref_mut(), room)?;
        self.keep_sum(counter.as_deref());
        // Field by field: a copy of the whole run waits until its parts are in the memory, at each call.
        run.turn = turn;
        run.next = 0;
        run.end = read.min(SERIES_MAX_VALUES) as u32;
        Ok(())
    }

    fn take_turn(&self) -> u64 {
        let turn = &self.group.shared().turn;
        turn.set(turn.get() + 1);
        turn.get()
    }

    #[inline(always)]
    fn keep_sum(&self, counter: Option<&SeriesCounter>) {
        if let Some(counter) = counter {
            self.group.shared().sum.set(counter.value);
        }
    }

    /// The running sum after the last run that was read. Only for the cursor that has read it.
    #[inline(always)]
    pub(super) fn sum_after_run(&self) -> f64 {
        self.group.shared().sum.get()
    }

    /// The run has values, and nobody has used their place since.
    #[inline(always)]
    pub(super) fn has(&self, run: &Run) -> bool {
        run.next < run.end && run.turn == self.group.shared().turn.get()
    }

    /// The next value of a run that is there.
    #[inline(always)]
    pub(super) fn take_value(&self, run: &mut Run) -> Option<f64> {
        let values: &Cell<[f64]> = &self.group.shared().values;
        let value = values.as_slice_of_cells()[run.next as usize % SERIES_MAX_VALUES].get();
        run.next += 1;
        if value.is_nan() {
            return (value.to_bits() == SERIES_NAN).then_some(f64::NAN);
        }
        Some(value)
    }

    /// Gives back the values of a run that nobody used. The reader has done nothing else on this way since.
    pub(super) fn unread(&mut self, span: usize, replay: bool, run: &mut Run) {
        self.raw.unread(span, replay, run.len());
        *run = Run::default();
    }

    pub(super) fn slot(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut SeriesCounter>,
        stop: &Stop<'_>,
    ) -> Result<Slot, SlotError> {
        self.raw.slot(span, position, counter, stop)
    }

    /// Adds the slot that the last call has read to `counter`, and returns the new sum.
    pub(super) fn take(
        &mut self,
        counter: &mut SeriesCounter,
        stop: &Stop<'_>,
    ) -> Result<f64, SlotError> {
        self.raw.take(counter, stop)
    }

    /// Whether a replay can begin at this time. Without a reader it cannot.
    pub(super) fn replay_reached(&mut self, span: usize, time: i64) -> bool {
        self.is_open(span) && self.raw.replay_reached(span, time)
    }

    pub(super) fn replay_begin(
        &mut self,
        span: usize,
        first: i64,
        last: i64,
        stop: &Stop<'_>,
    ) -> Result<(), ReadError> {
        self.raw.replay_begin(span, first, last, stop)
    }

    pub(super) fn replay_extend(&mut self, span: usize, last: i64) -> Result<(), ReadError> {
        self.raw.replay_extend(span, last)
    }

    /// The next slot of the replay, and the values that follow it. `counter` is as for [`slot`](Self::slot), and is then
    /// after the last of them.
    pub(super) fn replay_next(
        &mut self,
        span: usize,
        mut counter: Option<&mut SeriesCounter>,
        reads_ahead: bool,
        stop: &Stop<'_>,
    ) -> Result<Option<(Slot, Run)>, SlotError> {
        let turn = self.take_turn();
        let room = self
            .group
            .values(if reads_ahead { SERIES_MAX_VALUES } else { 0 });
        let found = self
            .raw
            .replay_next(span, counter.as_deref_mut(), room, stop)?;
        self.keep_sum(counter.as_deref());
        Ok(found.map(|(slot, count)| {
            let run = Run {
                turn,
                next: 0,
                end: count.min(SERIES_MAX_VALUES) as u32,
            };
            (slot, run)
        }))
    }

    pub(super) fn replay_stop(&mut self, span: usize, keep_position: bool) {
        self.raw.replay_stop(span, keep_position);
    }

    pub(super) fn release(
        &mut self,
        span: usize,
        first: i64,
        stop: &Stop<'_>,
    ) -> Result<(), ReadError> {
        self.raw.release(span, first, stop)
    }

    pub(super) fn trim(&mut self, span: usize, first: i64) {
        self.raw.trim(span, first);
    }
}
