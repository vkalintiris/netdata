// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/storage/series.rs at 5e09cda807.
//! A series and its spans.
use super::{
    Cursor, CursorOptions, PageStore, ReadError, SERIES_MAX_VALUES, SeriesSpan, SpanRequest,
    StoredSeries,
};
use crate::stop::Stop;
use std::{cell::Cell, rc::Rc};
use uuid::Uuid;

/// What to open a series for.
#[derive(Clone, Copy, Debug)]
pub struct SeriesRequest {
    /// The first millisecond of the samples.
    pub start_ms: i64,
    /// The last millisecond of the samples, included.
    pub end_ms: i64,
    /// The metric is a counter, see [`MetricInfo::counter`](crate::catalogue::MetricInfo::counter).
    pub counter: bool,
    /// The only tier to read. `None` reads the finest data that is there, and older data from coarser tiers.
    pub tier: Option<u32>,
    /// Coarser samples than the finest ones are enough.
    pub resolution: Option<Resolution>,
    /// The second up to which nothing is on its way any more, from [`MetricInfo::settled_s`](crate::catalogue::MetricInfo::settled_s).
    /// Read it before the series is opened. When nothing is stored after the last sample, although it is settled that one is
    /// missing, the rest of the range is a hole as between two pages.
    pub settled_s: i64,
    /// The caller only wants to know whether there is data, and makes no cursor. A host that keeps its samples in memory
    /// then does not copy them.
    pub only_presence: bool,
}

/// How coarse the samples may be.
#[derive(Clone, Copy, Debug)]
pub struct Resolution {
    /// The largest distance of two samples, in seconds. The storage engine takes the coarsest tier that keeps to it and
    /// has the data. When there is none, the series is opened as without a `Resolution`.
    pub max_cadence_s: u32,
    /// The time of the last sample that is needed. A coarse tier gets its samples late, so it can lack the newest ones.
    pub last_ms: i64,
    /// Finer tiers serve what the coarse one does not have yet at the end.
    pub fine_tail: bool,
}

/// The samples of a metric in a range of time.
///
/// It does not keep the files of the series. When the storage engine deletes one that the series needs, the next read fails
/// with [`ReadCause::Expired`](super::ReadCause::Expired). So hold it for one request, and never store it. A clone is the
/// same series.
pub struct Series<P: PageStore>(Rc<SeriesRef<P>>);

impl<P: PageStore> Clone for Series<P> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// Invariant: there is at least one span.
struct SeriesRef<P: PageStore> {
    stored: P::Series,
    first: i64,
    last: i64,
    /// The first missing second after all that is stored or can still be in memory, when nothing will come there.
    end_hole: Option<i64>,
    counter: bool,
    only_presence: bool,
}

impl<P: PageStore> Series<P> {
    /// Opens the stored samples of a metric of a host. `None`: there is no data in this range.
    ///
    /// It may read indexes from the disk. `stop` can end that: then the error has the cause
    /// [`ReadCause::Cancelled`](super::ReadCause::Cancelled), and [`Stop::interrupted`] says why.
    pub fn open(
        pages: &P,
        host: &[u8],
        uuid: Uuid,
        request: &SeriesRequest,
        stop: &Stop<'_>,
    ) -> Result<Option<Self>, ReadError> {
        let first = first_second(request.start_ms);
        let last = floor_seconds(request.end_ms);
        if first > last {
            return Ok(None);
        }
        let resolution = request.resolution;
        let asked = SpanRequest {
            first,
            last,
            last_evaluation: resolution.map_or(0, |resolution| floor_seconds(resolution.last_ms)),
            tier: request.tier,
            max_cadence: resolution.map_or(0, |resolution| resolution.max_cadence_s),
            fine_tail: resolution.is_some_and(|resolution| resolution.fine_tail),
            counter: request.counter,
            only_presence: request.only_presence,
        };
        let Some(stored) = pages.open(host, &uuid, &asked, stop)? else {
            return Ok(None);
        };
        let spans = stored.spans();
        if spans.is_empty() {
            return Ok(None);
        }
        let end_hole = end_hole(spans, request.settled_s);
        Ok(Some(Self(Rc::new(SeriesRef {
            stored,
            first,
            last,
            end_hole,
            counter: request.counter,
            only_presence: request.only_presence,
        }))))
    }

    /// Makes a cursor for a part of the range. It reads nothing yet, and cannot fail.
    pub fn cursor(&self, group: &ReadGroup<P>, options: CursorOptions) -> Cursor<P> {
        debug_assert!(
            !self.0.only_presence,
            "the series was opened without samples"
        );
        Cursor::new(self.clone(), group.clone(), options)
    }

    pub(super) fn stored(&self) -> &P::Series {
        &self.0.stored
    }

    pub(super) fn spans(&self) -> &[SeriesSpan] {
        self.0.stored.spans()
    }

    /// The first second that was asked for.
    pub(super) fn first(&self) -> i64 {
        self.0.first
    }

    /// The last second that was asked for.
    pub(super) fn last(&self) -> i64 {
        self.0.last
    }

    /// The first missing second after all that is stored or can still be in memory, when nothing will come there. It can be
    /// after `last`.
    pub(super) fn end_hole(&self) -> Option<i64> {
        self.0.end_hole
    }

    pub(super) fn is_counter(&self) -> bool {
        self.0.counter
    }
}

fn end_hole(spans: &[SeriesSpan], settled: i64) -> Option<i64> {
    let span = spans.last()?;
    let cadence = i64::from(span.cadence).max(1);
    // The daemon keeps a slot of a coarse tier for up to one more cadence before it stores it.
    let slots = if span.tier == 0 { 1 } else { 2 };
    let hole = span.stored_to + slots * cadence;
    (hole <= settled).then_some(hole)
}

/// Cursors that read ahead for each other.
///
/// The storage engine writes the pages of many metrics into one block of a file. When a cursor reads a block, the pages
/// that the other cursors of its group need next are taken from it as well. So the cursors that are read side by side
/// belong into one group. A clone is the same group.
pub struct ReadGroup<P: PageStore>(Rc<Group<P>>);

impl<P: PageStore> Clone for ReadGroup<P> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

struct Group<P: PageStore> {
    stored: <P::Series as StoredSeries>::Group,
    shared: Shared,
}

/// What the cursors of a group share to save memory.
pub(super) struct Shared {
    /// The values that one cursor has read and not returned yet. One place for all cursors is enough: a query reads one
    /// series up to a time before it goes on with the next.
    pub(super) values: Cell<[f64; SERIES_MAX_VALUES]>,
    /// The running sum after the last of the values, for a counter.
    pub(super) sum: Cell<f64>,
    /// The number of times that the place was used, to know whose values they are.
    pub(super) turn: Cell<u64>,
}

impl<P: PageStore> ReadGroup<P> {
    /// Makes a group without cursors.
    pub fn new(pages: &P) -> Self {
        Self(Rc::new(Group {
            stored: pages.group(),
            shared: Shared {
                values: Cell::new([0.0; SERIES_MAX_VALUES]),
                sum: Cell::new(0.0),
                turn: Cell::new(0),
            },
        }))
    }

    pub(super) fn stored(&self) -> &<P::Series as StoredSeries>::Group {
        &self.0.stored
    }

    pub(super) fn shared(&self) -> &Shared {
        &self.0.shared
    }

    /// The room for the next run of values.
    pub(super) fn values(&self, count: usize) -> &[Cell<f64>] {
        let values: &Cell<[f64]> = &self.0.shared.values;
        &values.as_slice_of_cells()[..count.min(SERIES_MAX_VALUES)]
    }
}

/// The first full second that is not before `ms`.
pub(super) fn ceil_seconds(ms: i64) -> i64 {
    ms.div_euclid(1000) + i64::from(ms.rem_euclid(1000) != 0)
}

/// The last full second that is not after `ms`.
pub(super) fn floor_seconds(ms: i64) -> i64 {
    ms.div_euclid(1000)
}

/// The first second to read for `ms`. The Agent has nothing at 0 or before.
pub(super) fn first_second(ms: i64) -> i64 {
    ceil_seconds(ms).max(1)
}
