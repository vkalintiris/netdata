// SPDX-License-Identifier: GPL-3.0-or-later
//! The pages and slots of a series, forward and again.

use std::collections::VecDeque;

use nd_base::{Seconds, SnFlags, StoragePoint};

use super::super::collect::without_unknown_count;
use super::super::error::{ReadCause, ReadError};
use super::super::file::PageRef;
use super::super::live::PageData;
use super::super::query::Part;
use super::{Inner, ReadGroup, Series, Span, chunk, group, is_retired};
use crate::page;

/// Asked before each read of a page. True ends the call with [`ReadCause::Cancelled`].
pub(crate) type Cancelled<'a> = &'a dyn Fn() -> bool;

/// How a [`SeriesReader`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReaderOptions {
    /// The last second that is needed. The others of the group read ahead up to it.
    pub last: Seconds,
    /// Keep only the first and the last page between the calls. A replay gets the others from the cache or from the disk
    /// again: slower, with less memory.
    pub only_ends: bool,
    /// Ordinary pages, which older daemons used for counters too, can have a counter that goes down. With this it goes up by
    /// the same amount, as it does in counter pages.
    pub absolute: bool,
}

/// A page, or a hole between two pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    /// The time of the first slot, or the first second of the hole.
    pub first: Seconds,
    /// The time of the last slot, or the last second of the hole. A hole can end after the span.
    pub last: Seconds,
    /// The seconds between two slots, at least 1. Of a hole: those of the page after it.
    pub cadence: u32,
    /// The number of slots. A hole has 0.
    pub entries: u32,
}

/// What [`SeriesReader::next_page`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Page(Stretch),
    Hole(Stretch),
    /// The span has nothing more.
    End,
}

/// The running value of a counter. It belongs to a place in the series, so keep one for each place to go on from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counter {
    pub value: f64,
    /// False before the first slot. The page then says where the counter stood, or it starts at 0.
    pub started: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotState {
    Number,
    /// The slot is stored without a value.
    Empty,
    /// No page has this time. Only a replay gives it: one for each hole, at its first missing time.
    Hole,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub time: Seconds,
    /// The mean of a gauge, or the running value of a counter. NAN when `state` is not `Number`, when the slot of a counter
    /// was only read, and when a coarse slot says that it is made of nothing.
    pub value: f64,
    pub cadence: u32,
    pub state: SlotState,
}

/// A slot that could not be read or added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SlotError {
    #[error(transparent)]
    Read(ReadError),
    /// The slot was read, but the page does not know where its counter stood.
    #[error("the start of the counter: {0}")]
    Start(ReadError),
    /// The slot was read, but it cannot be added to the counter.
    #[error("the sum of the counter: {0}")]
    Add(ReadError),
}

/// The work of a [`SeriesReader`] so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReaderWork {
    /// Spans that were opened.
    pub spans: u64,
    /// Pages that were taken from memory, the cache or the disk, again or not.
    pub lookups: u64,
    /// Pages that [`SeriesReader::next_page`] has given.
    pub(crate) pages: u64,
    /// Slots that a replay has given.
    pub replayed: u64,
    /// Slots that were decoded only to get to a later one of the same page.
    pub skipped: u64,
    /// The part of them that were in counter pages.
    pub skipped_counters: u64,
}

/// Reads the pages of a [`Series`]. Each span is opened, read forward page by page, and closed.
///
/// What was read can be read again, from the time that was given up last. A replay does not move the way forward.
///
/// After a failed read a span gives the same error to every later call. A span that is not open, or a time that it does not
/// have, fails with [`ReadCause::Descriptor`].
pub struct SeriesReader {
    series: Series,
    member: group::Member,
    options: ReaderOptions,
    spans: Vec<Option<SpanReader>>,
    /// The spans of the first and the last page to keep. `None` until somebody says it: each span keeps its own.
    ends: Option<(Option<usize>, Option<usize>)>,
    held: Option<Held>,
    work: ReaderWork,
}

/// A slot of a counter that was read and not added yet.
#[derive(Clone, Copy)]
struct Held {
    span: usize,
    block: u64,
    position: u32,
    cadence: u32,
    point: StoragePoint,
    origin: Origin,
}

/// Where a counter stands before a slot.
#[derive(Clone, Copy)]
enum Origin {
    /// The page is an ordinary one.
    Zero,
    /// A counter page says it, if it can be read up to here.
    Page(Option<f64>),
}

struct SpanReader {
    index: usize,
    span: Span,
    /// What was read and not given up.
    blocks: VecDeque<Block>,
    /// The number of the first block. They are counted from the start of the span.
    first_block: u64,
    /// What is before this is given up.
    keep_from: Seconds,
    /// The blocks go up to here.
    scanned_to: Seconds,
    /// The last block is a page, and `next_page` gave it last.
    has_front: bool,
    forward: Way,
    replay: Option<Replay>,
    /// At `keep_from`, where most replays begin.
    start: Way,
    /// The first second that no block has.
    next: Seconds,
    /// The pages up to here were looked up.
    found_to: Seconds,
    pages: VecDeque<Part>,
    error: Option<ReadError>,
}

struct Block {
    stretch: Stretch,
    /// The slots of the page before the first one that is served.
    skipped: u32,
    /// A hole has none.
    page: Option<PageRef>,
    /// `None` when it has to be loaded again.
    data: Option<PageData>,
}

/// The seconds from `next` to `last` are still to come.
struct Replay {
    next: Seconds,
    last: Seconds,
    way: Way,
    cadence: u32,
    /// It begins at `keep_from` and has read nothing yet.
    at_start: bool,
}

/// A place in a page.
#[derive(Clone, Default)]
struct Way {
    block: u64,
    decoder: Option<page::Cursor>,
    /// An earlier place, for slots that are given back.
    mark: Option<page::Cursor>,
}

impl Block {
    fn position(&self, time: Seconds) -> u64 {
        let distance = (time - self.stretch.first).max(0).unsigned_abs();
        distance.div_ceil(self.stretch.cadence.max(1).into())
    }

    fn time(&self, position: u64) -> Seconds {
        let distance = position.saturating_mul(self.stretch.cadence.into());
        self.stretch.first.saturating_add_unsigned(distance)
    }
}

impl Way {
    /// Goes to a slot of a page, and says how many slots were decoded for that.
    fn go(&mut self, block: u64, data: &PageData, position: u32) -> (&mut page::Cursor, u32) {
        if self.block != block {
            *self = Self {
                block,
                ..Self::default()
            };
        }
        let reached = |decoder: &Option<page::Cursor>| {
            decoder
                .as_ref()
                .is_some_and(|decoder| decoder.position() <= position)
        };
        if !reached(&self.decoder) {
            self.decoder = self.mark.take_if(|mark| mark.position() <= position);
        }
        let decoder = self
            .decoder
            .get_or_insert_with(|| page::Cursor::new(&data.page, 0, data.update_every));
        let skipped = position - decoder.position();
        while decoder.position() < position {
            decoder.next(&data.page);
        }
        (decoder, skipped)
    }
}

/// What a span needs of its reader.
struct Context<'a> {
    series: &'a Inner,
    member: &'a group::Member,
    options: ReaderOptions,
    /// Which ends the span keeps.
    ends: (bool, bool),
    work: &'a mut ReaderWork,
}

impl SeriesReader {
    pub(super) fn new(series: Series, group: &ReadGroup, options: ReaderOptions) -> Self {
        let count = series.0.spans.len();
        let mut reader = Self {
            member: group.join(),
            series,
            options,
            spans: std::iter::repeat_with(|| None).take(count).collect(),
            ends: None,
            held: None,
            work: ReaderWork::default(),
        };
        reader.set_ahead(Some(0));
        reader
    }

    /// Says which span is read next, `None` when none is. The others of the group read ahead for it.
    pub fn set_ahead(&mut self, span: Option<usize>) {
        let wanted = span.and_then(|i| {
            let span = self.series.0.spans.get(i)?;
            let metric = self.series.0.metric(span.tier)?;
            let read_to = self
                .spans
                .get(i)?
                .as_ref()
                .map(|reader| reader.scanned_to + 1);
            let first = read_to.unwrap_or(span.first);
            Some((metric, first, span.reach().min(self.options.last)))
        });
        self.member.want(wanted);
    }

    /// With `only_ends`: says which spans have the first and the last page that are to be kept.
    pub fn set_ends(&mut self, first: Option<usize>, last: Option<usize>) {
        self.ends = Some((first, last));
        for i in 0..self.spans.len() {
            if let Some((reader, context)) = self.span(i) {
                let numbers = [reader.first_block, reader.last_block()];
                for number in numbers {
                    reader.unload(number, &context);
                }
            }
        }
    }

    /// The work of all spans, also of those that are closed.
    pub fn work(&self) -> ReaderWork {
        self.work
    }

    /// Opens a span that is not open.
    pub fn open(&mut self, span: usize, cancelled: Cancelled<'_>) -> Result<(), ReadError> {
        let (Some(&part), Some(place)) = (self.series.0.spans.get(span), self.spans.get_mut(span))
        else {
            return Err(ReadError::new(ReadCause::Descriptor, 0));
        };
        if cancelled() {
            return Err(ReadError::new(ReadCause::Cancelled, part.tier));
        }
        self.work.spans += 1;
        *place = Some(SpanReader::new(span, part));
        Ok(())
    }

    pub fn close(&mut self, span: usize) {
        if let Some(place) = self.spans.get_mut(span) {
            *place = None;
        }
    }

    /// Goes on to the next page of a span, or to the next hole. Gives up what is before `keep_from`, as [`trim`](Self::trim)
    /// does.
    pub fn next_page(
        &mut self,
        span: usize,
        keep_from: Seconds,
        cancelled: Cancelled<'_>,
    ) -> Result<Found, ReadError> {
        let (reader, mut context) = self.open_span(span)?;
        reader.trim(keep_from);
        reader.check(Some(cancelled))?;
        let found = reader.next_page(&mut context, cancelled);
        let found = found.map_err(|error| reader.fail(error))?;
        Ok(found)
    }

    /// The page that [`next_page`](Self::next_page) gave last, if it is not given up.
    pub fn front_page(&self, span: usize) -> Option<Stretch> {
        let reader = self.spans.get(span)?.as_ref()?;
        let block = reader.blocks.back().filter(|_| reader.has_front)?;
        Some(block.stretch)
    }

    /// Reads up to `count` slots of the front page, from `position` on, and gives their values to `put`: `None` for a slot
    /// without a value. Returns how many were read, at least 1. A run ends before a slot that cannot be read or added, so only
    /// the first one can fail.
    ///
    /// For a counter the slots are added to `counter`, and the values are the sums. The run then ends after a slot without a
    /// value, so `counter` is always the sum after the last slot of the run.
    pub fn values(
        &mut self,
        span: usize,
        position: u32,
        mut counter: Option<&mut Counter>,
        count: usize,
        mut put: impl FnMut(usize, Option<f64>),
    ) -> Result<usize, SlotError> {
        self.held = None;
        let (reader, mut context) = self.open_span(span).map_err(SlotError::Read)?;
        let block = reader.front()?;
        let (slot, _) =
            reader.slot(&mut context, false, block, position, counter.as_deref_mut())?;
        put(0, value_of(&slot));
        let more = reader.run(
            &mut context,
            false,
            block,
            &slot,
            position,
            counter,
            count.saturating_sub(1),
            |i, v| put(i + 1, v),
        );
        Ok(1 + more)
    }

    /// The caller did not use the last `count` slots of the last run, of [`values`](Self::values) or of
    /// [`replay_next`](Self::replay_next). They are read again later.
    pub fn unread(&mut self, span: usize, replay: bool, count: u32) {
        let Some((reader, context)) = self.span(span) else {
            return;
        };
        // the way forward has no place of its own: the caller names the slot, and the decoder goes back to its mark
        if replay && let Some(replay) = &mut reader.replay {
            replay.next -= Seconds::from(count) * Seconds::from(replay.cadence);
            context.work.replayed = context.work.replayed.saturating_sub(count.into());
        }
    }

    /// Reads one slot of the front page. The slot of a counter is added to `counter`; without one it is only read, and
    /// [`take`](Self::take) can add it.
    pub fn slot(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut Counter>,
    ) -> Result<Slot, SlotError> {
        self.held = None;
        let (reader, mut context) = self.open_span(span).map_err(SlotError::Read)?;
        let block = reader.front()?;
        let (slot, held) = reader.slot(&mut context, false, block, position, counter)?;
        self.held = held;
        Ok(slot)
    }

    /// Adds the slot that the last call has only read to `counter`, and returns the new sum.
    pub fn take(&mut self, counter: &mut Counter) -> Result<f64, SlotError> {
        let held = self.held.take();
        let span = held.map_or(0, |held| held.span);
        let absolute = self.options.absolute;
        let (reader, _) = self.open_span(span).map_err(SlotError::Read)?;
        match held {
            Some(held) => reader.add(&held, counter, absolute),
            None => Err(SlotError::Read(reader.fail_with(ReadCause::Descriptor))),
        }
    }

    /// Whether a replay can begin at this time.
    pub fn replay_reached(&self, span: usize, time: Seconds) -> bool {
        let reader = self.spans.get(span).and_then(Option::as_ref);
        reader.is_some_and(|reader| (reader.keep_from..=reader.scanned_to).contains(&time))
    }

    /// Begins to read a span again from `first` to `last`, and ends another replay of it. The span was read up to `last`, and
    /// `first` is not given up.
    pub fn replay_begin(
        &mut self,
        span: usize,
        first: Seconds,
        last: Seconds,
        cancelled: Cancelled<'_>,
    ) -> Result<(), ReadError> {
        self.replay_stop(span, false);
        let (reader, _) = self.open_span(span)?;
        reader.check(Some(cancelled))?;
        if first < reader.keep_from || last > reader.scanned_to || last < first {
            return Err(reader.fail_with(ReadCause::Descriptor));
        }
        reader.replay = Some(Replay {
            next: first,
            last,
            way: reader.start.clone(),
            cadence: 0,
            at_start: first == reader.keep_from,
        });
        Ok(())
    }

    /// Moves the end of a replay to `last`, which is not before the old end.
    pub fn replay_extend(&mut self, span: usize, last: Seconds) -> Result<(), ReadError> {
        let (reader, _) = self.open_span(span)?;
        reader.check(None)?;
        match &mut reader.replay {
            Some(replay) if (replay.last..=reader.scanned_to).contains(&last) => {
                replay.last = last;
                Ok(())
            }
            _ => Err(reader.fail_with(ReadCause::Descriptor)),
        }
    }

    /// The next slot of a replay, or `None` at its end. `counter` is as for [`slot`](Self::slot); a hole is never added.
    ///
    /// Also reads up to `count` slots that follow on the same page, each one cadence later, and gives their values to `put` as
    /// [`values`](Self::values) does. Returns how many. There are none for a slot that is only read.
    pub fn replay_next(
        &mut self,
        span: usize,
        counter: Option<&mut Counter>,
        count: usize,
        put: impl FnMut(usize, Option<f64>),
        cancelled: Cancelled<'_>,
    ) -> Result<Option<(Slot, usize)>, SlotError> {
        self.held = None;
        let (reader, mut context) = self.open_span(span).map_err(SlotError::Read)?;
        reader.check(None).map_err(SlotError::Read)?;
        let found = reader.replay_next(&mut context, counter, count, put, cancelled)?;
        Ok(found.map(|(slot, held, more)| {
            self.held = held;
            (slot, more)
        }))
    }

    /// Ends the replay of a span. With `keep_position` it only gives its page back, and can go on with
    /// [`replay_extend`](Self::replay_extend).
    pub fn replay_stop(&mut self, span: usize, keep_position: bool) {
        let Some((reader, context)) = self.span(span) else {
            return;
        };
        let Some(replay) = reader.replay.take() else {
            return;
        };
        reader.unload(replay.way.block, &context);
        if keep_position {
            reader.replay = Some(replay);
        }
    }

    /// Gives up what is before `first`, and ends the replay. The span was read up to the second before `first`. When it was
    /// read no further, it goes on by one page.
    pub fn release(
        &mut self,
        span: usize,
        first: Seconds,
        cancelled: Cancelled<'_>,
    ) -> Result<(), ReadError> {
        self.replay_stop(span, false);
        let (reader, mut context) = self.open_span(span)?;
        reader.check(Some(cancelled))?;
        if first < reader.keep_from {
            return Ok(());
        }
        if first > reader.scanned_to {
            if first != reader.scanned_to + 1 || first > reader.span.reach() {
                return Err(reader.fail_with(ReadCause::Descriptor));
            }
            let found = reader.next_page(&mut context, cancelled);
            found.map_err(|error| reader.fail(error))?;
        }
        reader.trim(first);
        Ok(())
    }

    /// Gives up the pages that end before `first`. Nothing before `first` can be read again.
    pub fn trim(&mut self, span: usize, first: Seconds) {
        if let Some((reader, _)) = self.span(span) {
            reader.trim(first);
        }
    }

    fn span(&mut self, i: usize) -> Option<(&mut SpanReader, Context<'_>)> {
        let reader = self.spans.get_mut(i)?.as_mut()?;
        let ends = self.ends.map_or((true, true), |(first, last)| {
            (first == Some(i), last == Some(i))
        });
        let context = Context {
            series: &self.series.0,
            member: &self.member,
            options: self.options,
            ends,
            work: &mut self.work,
        };
        Some((reader, context))
    }

    fn open_span(&mut self, i: usize) -> Result<(&mut SpanReader, Context<'_>), ReadError> {
        let tier = self.series.0.spans.get(i).map_or(0, |span| span.tier);
        self.span(i)
            .ok_or_else(|| ReadError::new(ReadCause::Descriptor, tier))
    }
}

fn value_of(slot: &Slot) -> Option<f64> {
    (slot.state == SlotState::Number).then_some(slot.value)
}

impl SpanReader {
    fn new(index: usize, span: Span) -> Self {
        Self {
            index,
            span,
            blocks: VecDeque::new(),
            first_block: 0,
            keep_from: span.first,
            scanned_to: span.first - 1,
            has_front: false,
            forward: Way::default(),
            replay: None,
            start: Way::default(),
            next: span.first,
            found_to: span.first - 1,
            pages: VecDeque::new(),
            error: None,
        }
    }

    fn error(&self, cause: ReadCause) -> ReadError {
        ReadError::new(cause, self.span.tier)
    }

    /// The first error stays.
    fn fail(&mut self, error: ReadError) -> ReadError {
        self.replay = None;
        *self.error.get_or_insert(error)
    }

    fn fail_with(&mut self, cause: ReadCause) -> ReadError {
        self.fail(self.error(cause))
    }

    fn check(&mut self, cancelled: Option<Cancelled<'_>>) -> Result<(), ReadError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if cancelled.is_some_and(|cancelled| cancelled()) {
            return Err(self.fail_with(ReadCause::Cancelled));
        }
        Ok(())
    }

    fn last_block(&self) -> u64 {
        (self.first_block + self.blocks.len() as u64).saturating_sub(1)
    }

    fn block(&self, number: u64) -> Option<&Block> {
        let at = number.checked_sub(self.first_block)?;
        self.blocks.get(usize::try_from(at).ok()?)
    }

    fn block_mut(&mut self, number: u64) -> Option<&mut Block> {
        let at = number.checked_sub(self.first_block)?;
        self.blocks.get_mut(usize::try_from(at).ok()?)
    }

    fn front(&mut self) -> Result<u64, SlotError> {
        self.check(None).map_err(SlotError::Read)?;
        if self.has_front {
            return Ok(self.last_block());
        }
        Err(SlotError::Read(self.fail_with(ReadCause::Descriptor)))
    }

    fn trim(&mut self, first: Seconds) {
        self.keep_from = self.keep_from.max(first);
        while let Some(block) = self.blocks.front()
            && block.stretch.last < self.keep_from
        {
            self.blocks.pop_front();
            self.first_block += 1;
        }
        self.has_front &= !self.blocks.is_empty();
    }

    /// Frees a page that nobody reads now, if only the ends are kept.
    fn unload(&mut self, number: u64, context: &Context<'_>) {
        let (first, last) = context.ends;
        let kept = !context.options.only_ends
            || (first && number == self.first_block)
            || (last && number == self.last_block())
            || self
                .replay
                .as_ref()
                .is_some_and(|replay| replay.way.block == number);
        if !kept && let Some(block) = self.block_mut(number) {
            block.data = None;
        }
    }

    /// Adds the next page or hole.
    fn next_page(
        &mut self,
        context: &mut Context<'_>,
        cancelled: Cancelled<'_>,
    ) -> Result<Found, ReadError> {
        let left = self.last_block();
        let had_front = std::mem::replace(&mut self.has_front, false);
        let found = self.find_next(context, cancelled)?;
        self.scanned_to = match &found {
            Some(block) => block.stretch.last.min(self.span.reach()),
            None => self.span.reach(),
        };
        let Some(block) = found else {
            return Ok(Found::End);
        };
        let stretch = block.stretch;
        self.has_front = block.page.is_some();
        self.next = stretch.last + 1;
        context.member.passed(self.span.tier, self.next);
        self.blocks.push_back(block);
        if had_front {
            self.unload(left, context);
        }
        if self.has_front {
            context.work.pages += 1;
            return Ok(Found::Page(stretch));
        }
        Ok(Found::Hole(stretch))
    }

    fn find_next(
        &mut self,
        context: &mut Context<'_>,
        cancelled: Cancelled<'_>,
    ) -> Result<Option<Block>, ReadError> {
        let (tier, reach) = (self.span.tier, self.span.reach());
        while self.next <= reach {
            if let Some(Part { page, first, .. }) = self.pages.front()
                && *first > self.next
            {
                return Ok(Some(Block {
                    stretch: Stretch {
                        first: self.next,
                        last: first - 1,
                        cadence: page.update_every.max(1),
                        entries: 0,
                    },
                    skipped: 0,
                    page: None,
                    data: None,
                }));
            }
            if let Some(Part { page, first, last }) = self.pages.pop_front() {
                if last < self.next {
                    continue;
                }
                let data = self.load(context, &page, cancelled)?;
                let cadence = match data.update_every {
                    0 => self.span.cadence,
                    cadence => cadence,
                };
                // nearly always all of the page
                let slots = |time: Seconds| {
                    let slots = time.max(0) / Seconds::from(cadence);
                    u32::try_from(slots).unwrap_or(u32::MAX)
                };
                let skipped = slots(first - data.start);
                let left_out = slots(data.end - last);
                return Ok(Some(Block {
                    stretch: Stretch {
                        first,
                        last: last.min(data.end),
                        cadence,
                        entries: data.entries.saturating_sub(skipped + left_out),
                    },
                    skipped,
                    page: Some(page),
                    data: Some(data),
                }));
            }
            // Past the end of the span, the next page says how long the hole at the end is.
            let first = self.found_to + 1;
            if first > self.span.stored_to.max(reach) {
                return Ok(None);
            }
            if cancelled() {
                return Err(self.error(ReadCause::Cancelled));
            }
            let mut last = first + chunk(self.span.cadence);
            if first <= reach {
                last = last.min(reach);
            }
            self.pages = context
                .series
                .pages(tier, first, last, last < reach)?
                .into();
            self.skip_what_was_read();
            self.found_to = last;
        }
        Ok(None)
    }

    /// The first page of a lookup comes with all that it has before. In the middle of a span that was read already, or is
    /// hidden by a page written later.
    fn skip_what_was_read(&mut self) {
        let is_begun = self.next > self.span.first;
        if let Some(part) = self.pages.front_mut()
            && is_begun
            && part.first < self.next
        {
            let step = Seconds::from(part.page.update_every.max(1));
            part.first = self.next + (part.first - self.next).rem_euclid(step);
            if part.first > part.last {
                self.pages.pop_front();
            }
        }
    }

    fn load(
        &self,
        context: &mut Context<'_>,
        page: &PageRef,
        cancelled: Cancelled<'_>,
    ) -> Result<PageData, ReadError> {
        if cancelled() {
            return Err(self.error(ReadCause::Cancelled));
        }
        if is_retired(page) {
            return Err(self.error(ReadCause::Expired));
        }
        context.work.lookups += 1;
        let data = match (context.series.metric(self.span.tier), page.data()) {
            (_, Some(data)) => data.clone(),
            (Some(metric), None) => context.member.load(metric, page)?,
            (None, None) => return Err(self.error(ReadCause::Descriptor)),
        };
        if data.slots() != data.entries {
            let error = self.error(ReadCause::Descriptor);
            return Err(at_page(error, page));
        }
        Ok(data)
    }

    /// The samples of a block, loaded again if they were freed.
    fn data(
        &mut self,
        context: &mut Context<'_>,
        number: u64,
        cancelled: Cancelled<'_>,
    ) -> Result<PageData, ReadError> {
        let Some(block) = self.block(number) else {
            return Err(self.error(ReadCause::Descriptor));
        };
        if let Some(data) = &block.data {
            return Ok(data.clone());
        }
        let Some(page) = block.page.clone() else {
            return Err(self.error(ReadCause::Descriptor));
        };
        let data = self.load(context, &page, cancelled)?;
        if let Some(block) = self.block_mut(number) {
            block.data = Some(data.clone());
        }
        Ok(data)
    }

    fn payload_error(&self, number: u64, position: u32) -> ReadError {
        let block = self.block(number);
        let skipped = block.map_or(0, |block| block.skipped);
        let error = self.error(ReadCause::Payload).slot(skipped + position);
        match block.and_then(|block| block.page.as_ref()) {
            Some(page) => at_page(error, page),
            None => error,
        }
    }

    /// Reads a slot of a page that is loaded, and adds it to `counter`.
    fn slot(
        &mut self,
        context: &mut Context<'_>,
        replay: bool,
        number: u64,
        position: u32,
        counter: Option<&mut Counter>,
    ) -> Result<(Slot, Option<Held>), SlotError> {
        let held = self
            .decode(context, replay, number, position, true)
            .map_err(|error| SlotError::Read(self.fail(error)))?;
        let block = self.block(number);
        let mut slot = Slot {
            time: block.map_or(0, |block| block.time(position.into())),
            value: f64::NAN,
            cadence: held.cadence,
            state: match held.point.sum.is_nan() {
                true => SlotState::Empty,
                false => SlotState::Number,
            },
        };
        if !context.series.counter {
            if held.point.count > 0 {
                slot.value = held.point.sum / f64::from(held.point.count);
            }
            return Ok((slot, None));
        }
        let Some(counter) = counter else {
            return Ok((slot, Some(held)));
        };
        slot.value = self.add(&held, counter, context.options.absolute)?;
        Ok((slot, None))
    }

    fn decode(
        &mut self,
        context: &mut Context<'_>,
        replay: bool,
        number: u64,
        position: u32,
        mark: bool,
    ) -> Result<Held, ReadError> {
        if self.block(number).is_some_and(|block| block.data.is_none()) {
            self.data(context, number, &|| false)?;
        }
        let at = usize::try_from(number.saturating_sub(self.first_block)).unwrap_or(usize::MAX);
        let block = self.blocks.get(at);
        let Some((block, data)) = block.and_then(|block| Some((block, block.data.as_ref()?)))
        else {
            return Err(self.error(ReadCause::Descriptor));
        };
        if position >= block.stretch.entries {
            return Err(self.error(ReadCause::Descriptor));
        }
        let way = match &mut self.replay {
            Some(on) if replay => &mut on.way,
            _ => &mut self.forward,
        };
        let is_counter = data.page.kind().is_counter();
        let (decoder, skipped) = way.go(number, data, block.skipped + position);
        context.work.skipped += u64::from(skipped);
        if is_counter {
            context.work.skipped_counters += u64::from(skipped);
        }
        let origin = match is_counter {
            true => Origin::Page(decoder.counter()),
            false => Origin::Zero,
        };
        let before = mark.then(|| decoder.clone());
        let point = decoder.next(&data.page);
        if before.is_some() {
            way.mark = before;
        }
        // a damaged counter page has no more samples after the damage, also for a reader of a gauge
        let is_lost = |point: &StoragePoint| {
            point.sum.is_nan() && point.flags.contains(SnFlags::COUNTER_INVALID)
        };
        let Some(mut point) = point.filter(|point| !is_lost(point)) else {
            return Err(self.payload_error(number, position));
        };
        if !is_counter {
            point.flags = without_unknown_count(point.flags);
        }
        Ok(Held {
            span: self.index,
            block: number,
            position,
            cadence: block.stretch.cadence,
            point,
            origin,
        })
    }

    fn add(
        &mut self,
        held: &Held,
        counter: &mut Counter,
        absolute: bool,
    ) -> Result<f64, SlotError> {
        if !counter.started {
            counter.value = match held.origin {
                Origin::Zero => 0.0,
                Origin::Page(Some(value)) => value,
                Origin::Page(None) => {
                    let error = self.payload_error(held.block, held.position);
                    return Err(SlotError::Start(self.fail(error)));
                }
            };
            counter.started = true;
        }
        let positive = absolute || matches!(held.origin, Origin::Page(_));
        let cadence = held.cadence.into();
        if !held
            .point
            .advance_counter(&mut counter.value, cadence, positive)
        {
            return Err(SlotError::Add(
                self.payload_error(held.block, held.position),
            ));
        }
        Ok(match held.point.sum.is_nan() {
            true => f64::NAN,
            false => counter.value,
        })
    }

    /// Reads on after a slot, on the same page. It ends before a slot that fails, which is then the first of another call.
    #[expect(clippy::too_many_arguments, reason = "the two ways share it")]
    fn run(
        &mut self,
        context: &mut Context<'_>,
        replay: bool,
        number: u64,
        slot: &Slot,
        position: u32,
        mut counter: Option<&mut Counter>,
        count: usize,
        mut put: impl FnMut(usize, Option<f64>),
    ) -> usize {
        let is_counter = context.series.counter;
        let entries = self.block(number).map_or(0, |block| block.stretch.entries);
        let last = match &self.replay {
            Some(on) if replay => on.last,
            _ => Seconds::MAX,
        };
        let mut state = slot.state;
        let mut time = slot.time;
        let mut read = 0;
        for position in (position + 1..entries).take(count) {
            time += Seconds::from(slot.cadence);
            if time > last || (is_counter && state == SlotState::Empty) {
                break;
            }
            let Ok(held) = self.decode(context, replay, number, position, false) else {
                break;
            };
            let value = match &mut counter {
                Some(counter) => {
                    let before = **counter;
                    match self.add(&held, counter, context.options.absolute) {
                        Ok(value) => value,
                        Err(_) => {
                            **counter = before;
                            break;
                        }
                    }
                }
                None if held.point.count == 0 => f64::NAN,
                None => held.point.sum / f64::from(held.point.count),
            };
            state = match held.point.sum.is_nan() {
                true => SlotState::Empty,
                false => SlotState::Number,
            };
            put(read, (state == SlotState::Number).then_some(value));
            read += 1;
        }
        read
    }

    fn replay_next(
        &mut self,
        context: &mut Context<'_>,
        mut counter: Option<&mut Counter>,
        count: usize,
        put: impl FnMut(usize, Option<f64>),
        cancelled: Cancelled<'_>,
    ) -> Result<Option<(Slot, Option<Held>, usize)>, SlotError> {
        loop {
            let Some(replay) = &self.replay else {
                return Err(SlotError::Read(self.fail_with(ReadCause::Descriptor)));
            };
            let (next, last) = (replay.next, replay.last);
            let mut number = replay.way.block.max(self.first_block);
            while self
                .block(number)
                .is_some_and(|block| block.stretch.last < next)
            {
                number += 1;
            }
            let Some(block) = self.block(number).filter(|_| next <= last) else {
                return Ok(None);
            };
            let stretch = block.stretch;
            let cadence = Seconds::from(stretch.cadence);
            let is_hole = block.page.is_none();
            let position = block.position(next);
            let time = match is_hole {
                true => next.max(stretch.first + (stretch.last - stretch.first + 1) % cadence),
                false => block.time(position),
            };
            let fits = !is_hole || stretch.last - stretch.first + 1 >= cadence;
            self.enter(context, number);
            if is_hole && let Some(replay) = &mut self.replay {
                // the next replay needs the hole too
                replay.at_start = false;
            }
            if time > stretch.last || !fits {
                self.go_on(stretch.last + 1);
                continue;
            }
            if time > last {
                return Ok(None);
            }
            context.work.replayed += 1;
            if is_hole {
                self.go_on(stretch.last + 1);
                let hole = Slot {
                    time,
                    value: f64::NAN,
                    cadence: stretch.cadence,
                    state: SlotState::Hole,
                };
                return Ok(Some((hole, None, 0)));
            }
            self.data(context, number, cancelled)
                .map_err(|error| SlotError::Read(self.fail(error)))?;
            let position = u32::try_from(position).unwrap_or(u32::MAX);
            let (slot, held) =
                self.slot(context, true, number, position, counter.as_deref_mut())?;
            if let Some(replay) = &mut self.replay
                && std::mem::take(&mut replay.at_start)
            {
                // the next replay need not decode the page up to here
                self.start = Way {
                    block: number,
                    decoder: replay.way.mark.clone(),
                    mark: None,
                };
            }
            let more = match held {
                Some(_) => 0,
                None => self.run(context, true, number, &slot, position, counter, count, put),
            };
            context.work.replayed += more as u64;
            if let Some(replay) = &mut self.replay {
                replay.cadence = stretch.cadence;
                replay.next = time + 1 + more as Seconds * cadence;
            }
            return Ok(Some((slot, held, more)));
        }
    }

    fn go_on(&mut self, next: Seconds) {
        if let Some(replay) = &mut self.replay {
            replay.next = next;
        }
    }

    /// Moves the replay to a block, and frees the one that it leaves.
    fn enter(&mut self, context: &Context<'_>, number: u64) {
        let Some(replay) = &mut self.replay else {
            return;
        };
        let left = replay.way.block;
        if left != number {
            replay.way = Way {
                block: number,
                ..Way::default()
            };
            self.unload(left, context);
        }
    }
}

fn at_page(error: ReadError, page: &PageRef) -> ReadError {
    match page.file() {
        Some((file, offset)) => error.at(file, Some(offset)),
        None => error,
    }
}
