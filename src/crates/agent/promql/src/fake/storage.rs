// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/fake/storage.rs at 5e09cda807.
//! The stored data that a test sets up, and a storage engine over it.
//!
//! The data belongs to the UUID of a metric. A series has the data of the moment when it was opened.
use super::{FakeAgent, FakeMetric, State, enter, with};
use crate::{
    stop::Stop,
    storage::{
        Found as PageFound, PageReader, PageStore, ReadCause, ReadError, SERIES_MAX_SPANS,
        SERIES_MAX_VALUES, SERIES_NAN, SeriesCounter, SeriesPage, SeriesSpan, SeriesWork, Slot,
        SlotError, SlotState, SpanRequest, StoredSeries, TIERS,
    },
};
use std::{cell::Cell, collections::HashMap, rc::Rc};
use uuid::Uuid;

/// A page of the fake storage engine: slots with a fixed distance.
#[derive(Clone, Debug)]
pub struct StoredPage {
    /// The time of the first slot, in seconds.
    pub first: i64,
    /// The seconds from one slot to the next.
    pub cadence: u32,
    /// `Some` for a page of a counter in the new format: what the counter was before the first slot. A page in the old
    /// format does not know it, and looks like that of a gauge.
    pub start: Option<f64>,
    /// The slots, at least one.
    pub slots: Vec<StoredSlot>,
}

/// One slot of a page.
#[derive(Clone, Copy, Debug)]
pub struct StoredSlot {
    /// The sum of the samples of its interval. For a counter these are the increments of one second each.
    pub sum: Option<f64>,
    /// The number of samples in the sum.
    pub count: u32,
    /// The counter began again at 0 before this slot.
    pub reset: bool,
    /// The slot cannot be read.
    pub bad: bool,
}

impl StoredSlot {
    /// A slot with one sample.
    pub fn number(value: f64) -> Self {
        Self {
            sum: Some(value),
            count: 1,
            reset: false,
            bad: false,
        }
    }

    /// A slot without samples.
    pub fn empty() -> Self {
        Self {
            sum: None,
            count: 0,
            reset: false,
            bad: false,
        }
    }
}

/// All data of a metric.
#[derive(Clone, Default)]
struct Stored {
    tiers: [Vec<StoredPage>; TIERS],
}

impl FakeMetric {
    /// Replaces the samples in tier 0. Each stands for one second, and `None` is a second without a value. The seconds
    /// grow, and one that is left out is a hole. The values of a counter are its increments.
    ///
    /// A metric without samples has no data, so its series cannot be opened.
    pub fn set_samples(self, samples: &[(i64, Option<f64>)]) -> Self {
        let slot = |value: &Option<f64>| value.map_or_else(StoredSlot::empty, StoredSlot::number);
        let pages = samples.chunk_by(|one, next| one.0 + 1 == next.0);
        let pages = pages.map(|page| StoredPage {
            first: page[0].0,
            cadence: 1,
            start: None,
            slots: page.iter().map(|(_, value)| slot(value)).collect(),
        });
        self.set_pages(0, pages.collect())
    }

    /// Replaces the pages of a tier. They are in the order of time and do not overlap.
    pub fn set_pages(self, tier: usize, pages: Vec<StoredPage>) -> Self {
        let whole =
            |page: &StoredPage| page.first > 0 && page.cadence > 0 && !page.slots.is_empty();
        assert!(
            pages.iter().all(whole),
            "a page has slots, a time and a cadence"
        );
        assert!(pages.is_sorted_by(|one, next| one.last() < next.first));
        self.change_stored(|stored| stored.tiers[tier] = pages)
    }

    /// Whether a cursor holds a page of tier 0, for a metric that has no other tier.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn holds_page(self, number: usize) -> bool {
        with(|state| {
            let uuid = state.metrics[self.0].uuid;
            let uuid = uuid.expect("a metric without a UUID has no stored data");
            let stored = &state.storage.stored[&uuid];
            let pages = &stored.tiers[0];
            let in_window = |reader: &Reader, page: Option<&StoredPage>| {
                page.is_some_and(|page| {
                    reader.scanned_to >= page.first && reader.keep_from <= page.last()
                })
            };
            let holds = |only_ends: bool, reader: &Reader| {
                let is_end = !in_window(reader, number.checked_sub(1).map(|before| &pages[before]))
                    || !in_window(reader, pages.get(number + 1));
                in_window(reader, pages.get(number)) && (is_end || !only_ends)
            };
            let mut cursors = state.storage.cursors.values();
            cursors.any(|cursor| {
                let mut readers = cursor.readers.iter().flatten();
                Rc::ptr_eq(&cursor.stored, stored)
                    && readers.any(|reader| holds(cursor.only_ends, reader))
            })
        })
    }

    fn change_stored(self, change: impl FnOnce(&mut Stored)) -> Self {
        with(|state| {
            let uuid = state.metrics[self.0].uuid;
            let uuid = uuid.expect("a metric without a UUID has no stored data");
            change(Rc::make_mut(state.storage.stored.entry(uuid).or_default()));
        });
        self
    }
}

impl StoredPage {
    pub(crate) fn last(&self) -> i64 {
        self.time(self.slots.len() - 1)
    }

    fn time(&self, position: usize) -> i64 {
        self.first + position as i64 * i64::from(self.cadence)
    }

    fn geometry(&self) -> SeriesPage {
        SeriesPage {
            first: self.first,
            last: self.last(),
            cadence: self.cadence,
            entries: self.slots.len() as u32,
        }
    }

    /// Adds a slot to a counter. False when it has nothing that can be added.
    fn add(&self, position: usize, counter: &mut f64, absolute: bool) -> bool {
        let slot = &self.slots[position];
        if slot.reset {
            *counter = 0.0;
        }
        let Some(sum) = slot.sum else { return true };
        let up = absolute || self.start.is_some();
        let sum = if up { sum.abs() } else { sum };
        *counter += sum / f64::from(slot.count) * f64::from(self.cadence);
        slot.count > 0
    }

    /// What the counter is before a slot. An error when a slot before it is bad, and no reset makes up for it.
    fn start_at(&self, position: usize) -> Result<f64, ReadError> {
        let Some(mut counter) = self.start else {
            return Ok(0.0);
        };
        let mut good = Ok(());
        for before in 0..position {
            if self.slots[before].bad {
                good = Err(payload(before));
            } else {
                if self.slots[before].reset {
                    good = Ok(());
                }
                self.add(before, &mut counter, true);
            }
        }
        good.map(|()| counter)
    }
}

fn read_error(cause: ReadCause) -> ReadError {
    ReadError::of(cause)
}

fn payload(position: usize) -> ReadError {
    ReadError {
        slot: position as u32,
        ..read_error(ReadCause::Payload)
    }
}

/// What the fake storage engine has.
#[derive(Default)]
pub(super) struct Storage {
    stored: HashMap<[u8; 16], Rc<Stored>>,
    /// The cursors of each group, in the order of their creation.
    groups: HashMap<usize, Vec<usize>>,
    cursors: HashMap<usize, Box<Cursor>>,
    /// The last number given to a group or a cursor.
    last_id: usize,
    /// What each opening of a series fails with.
    open_error: Option<ReadError>,
    /// What each read of a page fails with.
    read_error: Option<ReadError>,
    /// For each page that was read: the spans that were known of the cursors of the group.
    read_ahead: Vec<Vec<u32>>,
    /// The spans of the first and the last page that a cursor keeps, each time that they were said.
    ends: Vec<(u32, u32)>,
}

struct Cursor {
    group: usize,
    stored: Rc<Stored>,
    spans: Vec<SeriesSpan>,
    counter: bool,
    absolute: bool,
    only_ends: bool,
    ahead: u32,
    readers: Vec<Option<Reader>>,
    held: Option<Held>,
    work: SeriesWork,
    /// The slots that the storage engine decodes for all this. To give back a run, it decodes the page up to there again.
    decoded: u64,
}

/// What a replay finds: a slot with its place, or a hole.
type ReplayFound = (Slot, Option<Held>);

/// A slot of a counter that was read and not added.
#[derive(Clone, Copy)]
struct Held {
    span: usize,
    page: usize,
    position: usize,
    replay: bool,
}

struct Reader {
    tier: u32,
    first: i64,
    last: i64,
    /// What is before this is given up.
    keep_from: i64,
    /// The reader has come to this second.
    scanned_to: i64,
    /// The page that was given last.
    front: Option<usize>,
    /// The next slot that the decoder gives without a detour.
    decoder: usize,
    /// The slots that were read ahead and can be given back.
    run: u32,
    replay: Option<Replay>,
    /// The same for the replay, and their cadence.
    replay_run: (u32, u32),
    error: Option<ReadError>,
}

/// The seconds from `next` to `last` are still to come.
struct Replay {
    next: i64,
    last: i64,
}

/// What is at or after a time.
enum Place {
    Slot {
        page: usize,
        position: usize,
    },
    /// The seconds before a page.
    Hole {
        from: i64,
        page: usize,
    },
    Nothing,
}

impl Reader {
    fn pages<'a>(&self, stored: &'a Stored) -> &'a [StoredPage] {
        &stored.tiers[self.tier as usize]
    }

    /// It can start after the end of the reader, which then ends in a hole.
    fn page_from(&self, stored: &Stored, time: i64) -> Option<usize> {
        let mut pages = self.pages(stored).iter();
        pages.position(|page| page.last() >= time)
    }

    fn place(&self, stored: &Stored, time: i64) -> Place {
        let Some(at) = self.page_from(stored, time) else {
            return Place::Nothing;
        };
        let page = &self.pages(stored)[at];
        if time < page.first {
            let before = at.checked_sub(1).map(|at| &self.pages(stored)[at]);
            let from = before.map_or(self.first, |page| self.first.max(page.last() + 1));
            return Place::Hole { from, page: at };
        }
        let distance = (time - page.first) as u64;
        Place::Slot {
            page: at,
            position: distance.div_ceil(u64::from(page.cadence)) as usize,
        }
    }

    fn trim(&mut self, stored: &Stored, first: i64) {
        self.keep_from = self.keep_from.max(first);
        let gone = |page: &usize| self.pages(stored)[*page].last() < self.keep_from;
        if self.front.as_ref().is_some_and(gone) {
            self.front = None;
        }
    }

    fn fail<T>(&mut self, error: ReadError) -> Result<T, ReadError> {
        self.error = Some(error);
        self.replay = None;
        Err(error)
    }

    /// The first error of a reader stays.
    fn check(&mut self, poll: Option<bool>) -> Result<(), ReadError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if poll == Some(false) {
            return self.fail(read_error(ReadCause::Cancelled));
        }
        Ok(())
    }
}

/// The spans of a series, chosen as the storage engine does it. The cadence of a tier is that of its last page.
fn plan(stored: &Stored, request: &SpanRequest) -> Vec<SeriesSpan> {
    struct Tier {
        first: i64,
        last: i64,
        cadence: u32,
    }
    let tiers: Vec<Option<Tier>> = (0..TIERS)
        .map(|tier| {
            let pages = &stored.tiers[tier];
            let asked = request.tier.is_none_or(|only| only as usize == tier);
            let (first, last) = (pages.first()?, pages.last()?);
            asked.then(|| Tier {
                first: first.first,
                last: last.last(),
                cadence: last.cadence,
            })
        })
        .collect();
    let there = || {
        let tiers = tiers.iter().enumerate();
        tiers.filter_map(|(number, tier)| Some((number, tier.as_ref()?)))
    };
    let span = |first, last, tier: usize| SeriesSpan {
        first,
        last,
        tier: tier as u32,
        boundary: 0,
        cadence: tiers[tier].as_ref().map_or(0, |tier| tier.cadence),
        stored_to: tiers[tier].as_ref().map_or(0, |tier| tier.last),
    };

    // Each second belongs to the finest tier that has it.
    let mut spans: Vec<SeriesSpan> = Vec::new();
    for second in Seconds::new(request, there().map(|(_, tier)| (tier.first, tier.last))) {
        let mut owners =
            there().filter(|(_, tier)| tier.first <= second.0 && second.0 <= tier.last);
        let Some((owner, _)) = owners.next() else {
            continue;
        };
        match spans.last_mut() {
            Some(last) if last.tier as usize == owner && last.last + 1 == second.0 => {
                last.last = second.1;
            }
            _ => spans.push(span(second.0, second.1, owner)),
        }
    }

    // The span of the tier that is coarse enough.
    let mut chosen_at = None;
    if request.max_cadence > 0 && !spans.is_empty() {
        let first = spans[0].first;
        let last = request.last_evaluation.min(spans[spans.len() - 1].last);
        let step = there()
            .find(|(number, _)| *number == 0)
            .map_or(1, |(_, tier)| i64::from(tier.cadence));
        let best = there()
            .filter(|(_, tier)| {
                let interval = i64::from(tier.cadence);
                let collected = (last - step.min(interval)).max(0);
                tier.cadence <= request.max_cadence
                    && first <= last
                    && tier.last >= first
                    && tier.first <= last
                    && tier.last >= collected - collected % interval - interval
            })
            .fold(None::<(usize, &Tier)>, |best, tier| match best {
                Some(best) if best.1.cadence >= tier.1.cadence => Some(best),
                _ => Some(tier),
            });
        if let Some((number, tier)) = best.filter(|(number, _)| *number != 0) {
            // The first coarse slot begins one cadence before its time.
            let lower = tier.first - i64::from(tier.cadence);
            let end = last.min(tier.last);
            let old = spans
                .iter()
                .filter(|span| lower > first && span.first <= lower);
            let mut chosen: Vec<_> = old
                .map(|old| span(old.first, old.last.min(lower), old.tier as usize))
                .collect();
            chosen_at = Some(chosen.len());
            chosen.push(span(first.max(tier.first), end, number));
            let tail = spans.iter().filter(|span| {
                request.fine_tail
                    && end < last
                    && span.last > end
                    && span.first <= last
                    && span.cadence < tier.cadence
            });
            chosen.extend(tail.map(|tail| {
                span(
                    tail.first.max(end + 1),
                    tail.last.min(last),
                    tail.tier as usize,
                )
            }));
            spans = chosen;
        }
    }

    // The coarse slot that reaches into a finer span has its complete interval.
    for at in 1..spans.len() {
        let (coarse, fine) = (spans[at - 1], spans[at]);
        let (long, short) = (i64::from(coarse.cadence), i64::from(fine.cadence));
        let starts_here = |(number, tier): (usize, &Tier)| {
            number == fine.tier as usize && tier.first == fine.first
        };
        if !request.counter
            || coarse.tier <= fine.tier
            || !there().any(starts_here)
            || long <= short
            || long % short != 0
            || fine.first % short != 0
        {
            continue;
        }
        let lower = fine.first - short;
        let end = lower - lower % long + long;
        let coarse_last = there().find(|(number, _)| *number == coarse.tier as usize);
        if lower > 0
            && lower % long != 0
            && coarse.last >= lower
            && end > coarse.last
            && end <= fine.last
            && coarse_last.is_some_and(|(_, tier)| end <= tier.last)
            && has_cadence(stored, &fine, end, true)
        {
            spans[at - 1].boundary = (end - coarse.last) as u32;
        }
    }

    // The cadence of a tier is that of its last page. When older ones differ, the choice was wrong.
    let is_wrong =
        |span: &SeriesSpan| !has_cadence(stored, span, span.last + i64::from(span.boundary), false);
    if chosen_at.is_some_and(|at| is_wrong(&spans[at])) {
        let finest = SpanRequest {
            max_cadence: 0,
            ..*request
        };
        return plan(stored, &finest);
    }
    spans
}

/// Whether all pages of a span up to `end` have its cadence, and, if asked, one of them has a slot at `end`.
fn has_cadence(stored: &Stored, span: &SeriesSpan, end: i64, slot_at_end: bool) -> bool {
    let pages = stored.tiers[span.tier as usize].iter();
    let mut pages = pages
        .filter(|page| span.first <= page.last() && page.first <= end)
        .peekable();
    let is_there = |page: &StoredPage| (end - page.first) % i64::from(page.cadence) == 0;
    let last = pages.clone().last();
    pages.peek().is_some()
        && pages.all(|page| page.cadence == span.cadence && (!slot_at_end || is_there(page)))
        && (!slot_at_end || last.is_some_and(|page| end <= page.last()))
}

/// The parts of the request in which the set of tiers with data stays the same.
struct Seconds(Vec<(i64, i64)>);

impl Seconds {
    fn new(request: &SpanRequest, tiers: impl Iterator<Item = (i64, i64)>) -> Self {
        let mut starts: Vec<_> = tiers
            .flat_map(|(first, last)| [first, last + 1])
            .filter(|start| request.first < *start && *start <= request.last)
            .collect();
        starts.push(request.first);
        starts.sort_unstable();
        starts.dedup();
        let ends = starts.iter().skip(1).map(|start| start - 1);
        let ends: Vec<_> = ends.chain([request.last]).collect();
        Self(starts.into_iter().zip(ends).rev().collect())
    }
}

impl Iterator for Seconds {
    type Item = (i64, i64);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.pop()
    }
}

impl Cursor {
    fn at(&mut self, span: usize) -> (&mut Reader, &Rc<Stored>, &mut SeriesWork) {
        let reader = self.readers[span].as_mut();
        (reader.expect("a reader"), &self.stored, &mut self.work)
    }

    fn next_page(
        &mut self,
        span: usize,
        keep_from: i64,
        broken: Option<ReadError>,
        goes_on: bool,
    ) -> Result<PageFound, ReadError> {
        let (reader, stored, work) = self.at(span);
        reader.trim(stored, keep_from);
        reader.check(Some(goes_on))?;
        if reader.scanned_to >= reader.last {
            return Ok(PageFound::End);
        }
        work.lookups += 1;
        let from = reader.scanned_to + 1;
        if let Some(error) = broken {
            return reader.fail(error);
        }
        reader.front = None;
        reader.run = 0;
        let Some(at) = reader.page_from(stored, from) else {
            reader.scanned_to = reader.last;
            return Ok(PageFound::End);
        };
        let page = reader.pages(stored)[at].geometry();
        if from < page.first {
            reader.scanned_to = (page.first - 1).min(reader.last);
            let hole = SeriesPage {
                first: from,
                last: page.first - 1,
                entries: 0,
                ..page
            };
            return Ok(PageFound::Gap(hole));
        }
        reader.scanned_to = page.last.min(reader.last);
        reader.front = Some(at);
        reader.decoder = 0;
        work.pages += 1;
        Ok(PageFound::Page(page))
    }

    /// Reads a slot of a page, and adds it to `counter`.
    fn read(
        &mut self,
        held: Held,
        counter: Option<&mut SeriesCounter>,
        goes_on: impl FnOnce() -> bool,
    ) -> Result<Slot, SlotError> {
        let stored = self.stored.clone();
        let is_counter = self.counter;
        let Held {
            span,
            page,
            position,
            replay,
        } = held;
        let (reader, _, work) = self.at(span);
        let page = &reader.pages(&stored)[page];
        let read = SlotError::Read;
        reader.check(None).map_err(read)?;
        if !replay && reader.decoder != position {
            work.codec_prefix += position as u64;
            if page.start.is_some() {
                work.counter_prefix += position as u64;
            }
        }
        let mut decoded = 1;
        if !replay {
            if reader.decoder != position {
                decoded += position as u64;
            }
            reader.decoder = position + 1;
            reader.run = 0;
        }
        self.decoded += decoded;
        let (reader, ..) = self.at(span);
        let slot = page.slots[position];
        if slot.bad {
            return reader.fail(payload(position)).map_err(read);
        }
        let mut result = Slot {
            time: page.time(position),
            value: f64::NAN,
            cadence: page.cadence,
            state: if slot.sum.is_some() {
                SlotState::Number
            } else {
                SlotState::Empty
            },
        };
        match counter {
            Some(counter) => result.value = self.add(held, counter, goes_on)?,
            None if is_counter => self.held = Some(held),
            None => {
                if let Some(sum) = slot.sum.filter(|_| slot.count > 0) {
                    result.value = sum / f64::from(slot.count);
                }
            }
        }
        Ok(result)
    }

    fn add(
        &mut self,
        held: Held,
        counter: &mut SeriesCounter,
        goes_on: impl FnOnce() -> bool,
    ) -> Result<f64, SlotError> {
        let (absolute, stored) = (self.absolute, self.stored.clone());
        let (reader, ..) = self.at(held.span);
        let page = &reader.pages(&stored)[held.page];
        if !counter.started {
            let start = SlotError::Start;
            if page.start.is_some() {
                let poll = (!held.replay).then(goes_on);
                reader.check(poll).map_err(start)?;
            }
            counter.value = match page.start_at(held.position) {
                Ok(value) => value,
                Err(error) => return reader.fail(error).map_err(start),
            };
            counter.started = true;
        }
        if !page.add(held.position, &mut counter.value, absolute) {
            return Err(SlotError::Add(payload(held.position)));
        }
        let has_value = page.slots[held.position].sum.is_some();
        Ok(if has_value { counter.value } else { f64::NAN })
    }

    /// The values after a slot that was read, as far as they are on its page and can be read. After an empty slot of a
    /// counter there are none.
    fn read_on(
        &mut self,
        from: Held,
        slot: &Slot,
        mut counter: Option<&mut SeriesCounter>,
        count: u32,
    ) -> Vec<f64> {
        let (stored, is_counter) = (self.stored.clone(), self.counter);
        let (reader, ..) = self.at(from.span);
        let page = &reader.pages(&stored)[from.page];
        let last = match &reader.replay {
            Some(replay) if from.replay => replay.last,
            _ => i64::MAX,
        };
        let (mut values, mut state) = (Vec::new(), slot.state);
        for position in (from.position + 1..page.slots.len()).take(count as usize) {
            let is_empty = is_counter && state == SlotState::Empty;
            if is_empty || page.slots[position].bad || page.time(position) > last {
                break;
            }
            let before = counter.as_deref().copied();
            let next = Held { position, ..from };
            let Ok(slot) = self.read(next, counter.as_deref_mut(), || true) else {
                if let (Some(counter), Some(before)) = (counter, before) {
                    *counter = before;
                }
                if !from.replay {
                    self.at(from.span).0.decoder = position;
                }
                break;
            };
            state = slot.state;
            values.push(coded(&slot));
        }
        values
    }

    fn replay_next(
        &mut self,
        span: usize,
        counter: Option<&mut SeriesCounter>,
        goes_on: impl FnOnce() -> bool,
    ) -> Result<Option<ReplayFound>, SlotError> {
        let (reader, stored, work) = self.at(span);
        reader.check(None).map_err(SlotError::Read)?;
        let pages = reader.pages(stored);
        loop {
            let place = |time| reader.place(stored, time);
            let Some(replay) = &reader.replay else {
                let failed = reader.fail(read_error(ReadCause::Descriptor));
                return failed.map_err(SlotError::Read);
            };
            let (next, last) = (replay.next, replay.last);
            let (time, page, position) = match place(next) {
                Place::Nothing => return Ok(None),
                Place::Slot { page, position } => (pages[page].time(position), page, position),
                Place::Hole { from, page } => {
                    let cadence = pages[page].cadence;
                    let length = pages[page].first - from;
                    let time = next.max(from + length % i64::from(cadence));
                    let end = pages[page].first;
                    if length < i64::from(cadence) || time >= end {
                        reader.replay = Some(Replay { next: end, last });
                        if end > last {
                            return Ok(None);
                        }
                        continue;
                    }
                    if time > last {
                        return Ok(None);
                    }
                    reader.replay = Some(Replay { next: end, last });
                    work.replayed += 1;
                    let hole = Slot {
                        time,
                        value: f64::NAN,
                        cadence,
                        state: SlotState::Hole,
                    };
                    return Ok(Some((hole, None)));
                }
            };
            if time > last {
                return Ok(None);
            }
            reader.replay = Some(Replay {
                next: time + 1,
                last,
            });
            work.replayed += 1;
            let held = Held {
                span,
                page,
                position,
                replay: true,
            };
            let slot = self.read(held, counter, goes_on)?;
            return Ok(Some((slot, Some(held))));
        }
    }
}

/// How a value is written into a run.
fn coded(slot: &Slot) -> f64 {
    match slot.state {
        SlotState::Number if slot.value.is_nan() => f64::from_bits(SERIES_NAN),
        _ => slot.value,
    }
}

/// The series of a metric.
pub struct FakeSeries {
    stored: Rc<Stored>,
    spans: Vec<SeriesSpan>,
    counter: bool,
}

/// A group of cursors.
pub struct FakeReadGroup(usize);

/// The readers of a cursor.
pub struct FakeReader(usize);

impl Drop for FakeSeries {
    fn drop(&mut self) {
        enter("nd_agent_series_close");
    }
}

impl Drop for FakeReadGroup {
    fn drop(&mut self) {
        enter("nd_agent_series_group_free");
        with(|state| state.storage.groups.remove(&self.0));
    }
}

impl Drop for FakeReader {
    fn drop(&mut self) {
        enter("nd_agent_series_cursor_free");
        with(|state| {
            if let Some(freed) = state.storage.cursors.remove(&self.0)
                && let Some(cursors) = state.storage.groups.get_mut(&freed.group)
            {
                cursors.retain(|&id| id != self.0);
            }
        });
    }
}

impl PageStore for FakeAgent {
    type Series = FakeSeries;

    fn group(&self) -> FakeReadGroup {
        enter("nd_agent_series_group_create");
        with(|state| {
            state.storage.last_id += 1;
            let id = state.storage.last_id;
            state.storage.groups.insert(id, Vec::new());
            FakeReadGroup(id)
        })
    }

    fn open(
        &self,
        _host: &[u8],
        uuid: &Uuid,
        request: &SpanRequest,
        stop: &Stop<'_>,
    ) -> Result<Option<FakeSeries>, ReadError> {
        enter("nd_agent_series_open");
        let goes_on = stop.check().is_ok();
        assert!(
            request.first >= 1 && request.last >= request.first,
            "the interval is empty"
        );
        with(|state| {
            let Some(stored) = state.storage.stored.get(uuid.as_bytes()).cloned() else {
                return Ok(None);
            };
            if let Some(error) = state.storage.open_error {
                return Err(error);
            }
            if !goes_on {
                return Err(read_error(ReadCause::Cancelled));
            }
            let spans = plan(&stored, request);
            assert!(spans.len() <= SERIES_MAX_SPANS);
            Ok((!spans.is_empty()).then(|| FakeSeries {
                stored,
                spans,
                counter: request.counter,
            }))
        })
    }
}

impl StoredSeries for FakeSeries {
    type Group = FakeReadGroup;
    type Reader = FakeReader;

    fn spans(&self) -> &[SeriesSpan] {
        &self.spans
    }

    fn reader(
        &self,
        group: &FakeReadGroup,
        _last: i64,
        only_ends: bool,
        absolute: bool,
    ) -> FakeReader {
        enter("nd_agent_series_cursor_create");
        with(|state| {
            let storage = &mut state.storage;
            storage.last_id += 1;
            let id = storage.last_id;
            let cursor = Box::new(Cursor {
                group: group.0,
                stored: self.stored.clone(),
                spans: self.spans.clone(),
                counter: self.counter,
                absolute,
                only_ends,
                ahead: 0,
                readers: self.spans.iter().map(|_| None).collect(),
                held: None,
                decoded: 0,
                work: SeriesWork::default(),
            });
            storage.groups.entry(group.0).or_default().push(id);
            storage.cursors.insert(id, cursor);
            FakeReader(id)
        })
    }
}

impl State {
    /// The cursor, and the slot that it holds. Each call ends the hold.
    fn cursor(&mut self, id: usize) -> (&mut Cursor, Option<Held>) {
        let cursor = self.storage.cursors.get_mut(&id).expect("an open cursor");
        let held = cursor.held.take();
        (cursor, held)
    }

    /// The cursor of a span that has a reader.
    fn reader_of(&mut self, id: usize, span: usize) -> &mut Cursor {
        let cursor = self.cursor(id).0;
        assert!(
            matches!(cursor.readers.get(span), Some(Some(_))),
            "span {span} has no reader"
        );
        cursor
    }

    /// A slot of the front page of a span, if the caller may read it.
    fn front(&mut self, id: usize, span: usize, position: u32, to_counter: bool) -> Held {
        let cursor = self.reader_of(id, span);
        let is_counter = cursor.counter;
        let (reader, stored, _) = cursor.at(span);
        let page = reader.front.expect("a front page");
        let entries = reader.pages(stored)[page].geometry().entries;
        assert!(position < entries, "the front page has no slot {position}");
        assert!(is_counter || !to_counter, "a gauge gets no counter");
        Held {
            span,
            page,
            position: position as usize,
            replay: false,
        }
    }
}

impl PageReader for FakeReader {
    fn set_ahead(&mut self, span: Option<usize>) {
        enter("nd_agent_series_cursor_ahead");
        with(|state| state.cursor(self.0).0.ahead = span.map_or(u32::MAX, |span| span as u32));
    }

    fn set_ends(&mut self, first: Option<usize>, last: Option<usize>) {
        enter("nd_agent_series_cursor_ends");
        let number = |span: Option<usize>| span.map_or(u32::MAX, |span| span as u32);
        with(|state| {
            assert!(
                state.cursor(self.0).0.only_ends,
                "the ends are for a cursor that keeps only them"
            );
            state.storage.ends.push((number(first), number(last)));
        });
    }

    fn work(&self) -> SeriesWork {
        enter("nd_agent_series_cursor_work");
        with(|state| state.cursor(self.0).0.work)
    }

    fn open(&mut self, span: usize, stop: &Stop<'_>) -> Result<(), ReadError> {
        enter("nd_agent_series_reader_open");
        let goes_on = stop.check().is_ok();
        with(|state| {
            let cursor = state.cursor(self.0).0;
            assert!(
                matches!(cursor.readers.get(span), Some(None)),
                "span {span} has a reader, or is none"
            );
            if !goes_on {
                return Err(read_error(ReadCause::Cancelled));
            }
            let part = cursor.spans[span];
            cursor.readers[span] = Some(Reader {
                tier: part.tier,
                first: part.first,
                last: part.last + i64::from(part.boundary),
                keep_from: part.first,
                scanned_to: part.first - 1,
                front: None,
                decoder: 0,
                run: 0,
                replay: None,
                replay_run: (0, 0),
                error: None,
            });
            cursor.work.readers += 1;
            Ok(())
        })
    }

    fn close(&mut self, span: usize, _stop: &Stop<'_>) {
        enter("nd_agent_series_reader_close");
        with(|state| state.reader_of(self.0, span).readers[span] = None);
    }

    fn next_page(
        &mut self,
        span: usize,
        keep_from: i64,
        stop: &Stop<'_>,
    ) -> Result<PageFound, ReadError> {
        enter("nd_agent_series_next_page");
        let goes_on = stop.check().is_ok();
        with(|state| {
            let broken = state.storage.read_error;
            let cursor = state.reader_of(self.0, span);
            let group = cursor.group;
            let found = cursor.next_page(span, keep_from, broken, goes_on)?;
            if matches!(found, PageFound::Page(_)) {
                let storage = &mut state.storage;
                let ahead = |id: &usize| storage.cursors[id].ahead;
                let ahead = storage.groups[&group].iter().map(ahead).collect();
                storage.read_ahead.push(ahead);
            }
            Ok(found)
        })
    }

    fn front_page(&self, span: usize) -> Option<SeriesPage> {
        enter("nd_agent_series_front_page");
        with(|state| {
            let (reader, stored, _) = state.reader_of(self.0, span).at(span);
            Some(reader.pages(stored)[reader.front?].geometry())
        })
    }

    fn values(
        &mut self,
        span: usize,
        position: u32,
        mut counter: Option<&mut SeriesCounter>,
        values: &[Cell<f64>],
    ) -> Result<usize, SlotError> {
        enter("nd_agent_series_values");
        with(|state| {
            let held = state.front(self.0, span, position, counter.is_some());
            assert!(
                counter.as_ref().is_none_or(|counter| counter.started),
                "the counter has not started"
            );
            assert!((1..=SERIES_MAX_VALUES).contains(&values.len()));
            let cursor = state.reader_of(self.0, span);
            let first = cursor.read(held, counter.as_deref_mut(), || true)?;
            let more = cursor.read_on(held, &first, counter, values.len() as u32 - 1);
            cursor.at(span).0.run = more.len() as u32;
            let found = std::iter::once(coded(&first)).chain(more.iter().copied());
            for (value, found) in values.iter().zip(found) {
                value.set(found);
            }
            Ok(1 + more.len())
        })
    }

    fn unread(&mut self, span: usize, replay: bool, count: u32) {
        enter("nd_agent_series_unread");
        with(|state| {
            let cursor = state.reader_of(self.0, span);
            let stored = cursor.stored.clone();
            let (reader, _, work) = cursor.at(span);
            let run = if replay {
                &mut reader.replay_run.0
            } else {
                &mut reader.run
            };
            assert!(
                std::mem::take(run) >= count,
                "slots are given back that were not read ahead"
            );
            let mut again = 0;
            if !replay {
                reader.decoder -= count as usize;
                again = reader.decoder;
            } else if let Some(replay) = &mut reader.replay {
                replay.next -= i64::from(count) * i64::from(reader.replay_run.1);
                work.replayed -= u64::from(count);
                let next = replay.next;
                if let Place::Slot { position, .. } = reader.place(&stored, next) {
                    again = position;
                }
            }
            cursor.decoded += again as u64;
        });
    }

    fn slot(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut SeriesCounter>,
        stop: &Stop<'_>,
    ) -> Result<Slot, SlotError> {
        enter("nd_agent_series_slot");
        with(|state| {
            let held = state.front(self.0, span, position, counter.is_some());
            let cursor = state.reader_of(self.0, span);
            cursor.read(held, counter, || stop.check().is_ok())
        })
    }

    fn take(&mut self, counter: &mut SeriesCounter, stop: &Stop<'_>) -> Result<f64, SlotError> {
        enter("nd_agent_series_take");
        with(|state| {
            let (cursor, held) = state.cursor(self.0);
            let held = held.expect("a slot that the cursor holds");
            cursor.add(held, counter, || stop.check().is_ok())
        })
    }

    fn replay_reached(&mut self, span: usize, time: i64) -> bool {
        enter("nd_agent_series_replay_reached");
        with(|state| {
            let (reader, ..) = state.reader_of(self.0, span).at(span);
            reader.keep_from <= time && time <= reader.scanned_to
        })
    }

    fn replay_begin(
        &mut self,
        span: usize,
        first: i64,
        last: i64,
        stop: &Stop<'_>,
    ) -> Result<(), ReadError> {
        enter("nd_agent_series_replay_begin");
        let goes_on = stop.check().is_ok();
        with(|state| {
            let (reader, ..) = state.reader_of(self.0, span).at(span);
            reader.check(Some(goes_on))?;
            if first < reader.keep_from || last > reader.scanned_to || last < first {
                return reader.fail(read_error(ReadCause::Descriptor));
            }
            reader.replay = Some(Replay { next: first, last });
            reader.replay_run.0 = 0;
            Ok(())
        })
    }

    fn replay_extend(&mut self, span: usize, last: i64) -> Result<(), ReadError> {
        enter("nd_agent_series_replay_extend");
        with(|state| {
            let (reader, ..) = state.reader_of(self.0, span).at(span);
            reader.check(None)?;
            match &mut reader.replay {
                Some(replay) if replay.last <= last && last <= reader.scanned_to => {
                    replay.last = last;
                    reader.replay_run.0 = 0;
                    Ok(())
                }
                _ => reader.fail(read_error(ReadCause::Descriptor)),
            }
        })
    }

    fn replay_next(
        &mut self,
        span: usize,
        mut counter: Option<&mut SeriesCounter>,
        values: &[Cell<f64>],
        stop: &Stop<'_>,
    ) -> Result<Option<(Slot, usize)>, SlotError> {
        enter("nd_agent_series_replay_next");
        with(|state| {
            let cursor = state.reader_of(self.0, span);
            let is_counter = cursor.counter;
            let found =
                cursor.replay_next(span, counter.as_deref_mut(), || stop.check().is_ok())?;
            let Some((found, held)) = found else {
                return Ok(None);
            };
            let more = match held {
                Some(held) if counter.is_some() == is_counter => {
                    cursor.read_on(held, &found, counter, values.len() as u32)
                }
                _ => Vec::new(),
            };
            let (reader, _, work) = cursor.at(span);
            reader.replay_run = (more.len() as u32, found.cadence);
            work.replayed += more.len() as u64;
            if let Some(replay) = &mut reader.replay {
                replay.next += more.len() as i64 * i64::from(found.cadence);
            }
            for (value, &more) in values.iter().zip(&more) {
                value.set(more);
            }
            Ok(Some((found, more.len())))
        })
    }

    fn replay_stop(&mut self, span: usize, keep_position: bool) {
        enter("nd_agent_series_replay_stop");
        with(|state| {
            let cursor = state.reader_of(self.0, span);
            if !keep_position {
                cursor.at(span).0.replay = None;
            }
        });
    }

    fn release(&mut self, span: usize, first: i64, stop: &Stop<'_>) -> Result<(), ReadError> {
        enter("nd_agent_series_release");
        let goes_on = stop.check().is_ok();
        with(|state| {
            let broken = state.storage.read_error;
            let cursor = state.reader_of(self.0, span);
            let (reader, ..) = cursor.at(span);
            reader.check(None)?;
            if first < reader.keep_from {
                return Ok(());
            }
            if first > reader.scanned_to {
                if first != reader.scanned_to + 1 || first > reader.last {
                    return reader.fail(read_error(ReadCause::Descriptor));
                }
                cursor.next_page(span, first, broken, goes_on)?;
            }
            let (reader, stored, _) = cursor.at(span);
            reader.check(Some(goes_on))?;
            reader.trim(stored, first);
            reader.replay = None;
            Ok(())
        })
    }

    fn trim(&mut self, span: usize, first: i64) {
        enter("nd_agent_series_trim");
        with(|state| {
            let (reader, stored, _) = state.reader_of(self.0, span).at(span);
            reader.trim(stored, first);
        });
    }
}

impl super::Fake {
    /// Lets each opening of a series with stored data fail, or none.
    pub fn fail_open(&self, error: Option<ReadError>) {
        with(|state| state.storage.open_error = error);
    }

    /// Lets each cursor fail when it reads its next page, or none.
    pub fn fail_read(&self, error: Option<ReadError>) {
        with(|state| state.storage.read_error = error);
    }
}

#[cfg(test)]
impl super::Fake {
    /// For each page that was read: the next spans of all cursors in the group, `u32::MAX` for one that is done.
    pub(crate) fn read_ahead(&self) -> Vec<Vec<u32>> {
        with(|state| state.storage.read_ahead.clone())
    }

    /// The spans of the ends of the window, each time that a cursor said them.
    pub(crate) fn ends(&self) -> Vec<(u32, u32)> {
        with(|state| state.storage.ends.clone())
    }

    /// The slots that were decoded for all cursors that are open.
    pub(crate) fn decoded(&self) -> u64 {
        with(|state| {
            let cursors = state.storage.cursors.values();
            cursors.map(|cursor| cursor.decoded).sum()
        })
    }

    /// The second from which the readers of all cursors keep their pages.
    pub(crate) fn kept_from(&self) -> Vec<i64> {
        with(|state| {
            let cursors = state.storage.cursors.values();
            let readers = cursors.flat_map(|cursor| cursor.readers.iter().flatten());
            readers.map(|reader| reader.keep_from).collect()
        })
    }
}
