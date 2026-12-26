// SPDX-License-Identifier: GPL-3.0-or-later
//! A series and its spans.
use super::{Cursor, CursorOptions};
use crate::{Agent, Host, ReadError, Stop, Uuid, sys::storage as sys};
use std::{
    cell::Cell,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    rc::Rc,
};

/// The number of storage tiers that the Agent can have. Tier 0 has the finest samples.
pub const TIERS: usize = 5;

/// What to open a series for.
#[derive(Clone, Copy, Debug)]
pub struct SeriesRequest {
    /// The first millisecond of the samples.
    pub start_ms: i64,
    /// The last millisecond of the samples, included.
    pub end_ms: i64,
    /// The metric is a counter, see [`MetricInfo::counter`](crate::MetricInfo::counter).
    pub counter: bool,
    /// The only tier to read. `None` reads the finest data that is there, and older data from coarser tiers.
    pub tier: Option<u32>,
    /// Coarser samples than the finest ones are enough.
    pub resolution: Option<Resolution>,
    /// The second up to which nothing is on its way any more, from [`MetricInfo::settled_s`](crate::MetricInfo::settled_s).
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
/// with [`ReadCause::Expired`](crate::ReadCause::Expired). It keeps the [`Host`] open. So hold it for one request, and never
/// store it. A clone is the same series.
#[derive(Clone)]
pub struct Series(Rc<SeriesRef>);

/// Invariant: it owns `raw`, and there is at least one span.
struct SeriesRef {
    raw: NonNull<sys::RRDENG_SERIES>,
    spans: Box<[sys::SeriesSpan]>,
    first: i64,
    last: i64,
    /// The first missing second after all that is stored or can still be in memory, when nothing will come there.
    end_hole: Option<i64>,
    counter: bool,
    only_presence: bool,
    /// The series belongs to the storage of the host.
    _host: Host,
}

impl Drop for SeriesRef {
    fn drop(&mut self) {
        // SAFETY: this value owns the series and closes it once, before its host. Each cursor owns a clone of the
        // `Series`, so all of them are freed.
        unsafe { sys::nd_agent_series_close(self.raw.as_ptr()) }
    }
}

impl Series {
    /// Opens the stored samples of a metric. `None`: there is no data in this range.
    ///
    /// It may read indexes from the disk. `stop` can end that: then the error has the cause
    /// [`ReadCause::Cancelled`](crate::ReadCause::Cancelled), and [`Stop::interrupted`] says why.
    pub fn open(
        host: &Host,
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
        let asked = sys::SeriesRequest {
            first,
            last,
            last_evaluation: resolution.map_or(0, |resolution| floor_seconds(resolution.last_ms)),
            // The Agent does not have a tier with a number that does not fit.
            tier: request
                .tier
                .map_or(-1, |tier| i32::try_from(tier).unwrap_or(i32::MAX)),
            max_cadence: resolution.map_or(0, |resolution| resolution.max_cadence_s),
            fine_tail: resolution.is_some_and(|resolution| resolution.fine_tail),
            counter: request.counter,
            only_presence: request.only_presence,
        };
        let mut spans = [const { MaybeUninit::<sys::SeriesSpan>::uninit() }; sys::SERIES_MAX_SPANS];
        let (mut raw, mut count, mut error) = (ptr::null_mut(), 0, MaybeUninit::uninit());
        // SAFETY: the host is held, the interval is not empty, `spans` has the room that C needs, and the others are
        // places to write to. The poll lives until the call returns.
        let open = unsafe {
            sys::nd_agent_series_open(
                host.as_ptr(),
                uuid.0.as_ptr(),
                &asked,
                &stop.as_poll(),
                &mut raw,
                spans.as_mut_ptr().cast(),
                &mut count,
                error.as_mut_ptr(),
            )
        };
        // SAFETY: C has written what it returns.
        match unsafe { sys::SeriesOpen::known(open) } {
            Some(sys::SeriesOpen::Ready) => {
                // SAFETY: C has written `count` spans, and `MaybeUninit<T>` has the layout of `T`.
                let spans = unsafe {
                    &*(ptr::from_ref(&spans[..count as usize]) as *const [sys::SeriesSpan])
                };
                Ok(Some(Self(Rc::new(SeriesRef {
                    // SAFETY: C has written the series.
                    raw: unsafe { NonNull::new_unchecked(raw) },
                    spans: spans.into(),
                    first,
                    last,
                    end_hole: end_hole(spans, request.settled_s),
                    counter: request.counter,
                    only_presence: request.only_presence,
                    _host: host.clone(),
                }))))
            }
            Some(sys::SeriesOpen::NoData) => Ok(None),
            // SAFETY: C has written the error.
            Some(sys::SeriesOpen::Failed) => Err(unsafe { ReadError::from_c(error) }),
            None => Err(ReadError::UNKNOWN),
        }
    }

    /// Makes a cursor for a part of the range. It reads nothing yet, and cannot fail.
    pub fn cursor(&self, group: &ReadGroup, options: CursorOptions) -> Cursor {
        debug_assert!(
            !self.0.only_presence,
            "the series was opened without samples"
        );
        Cursor::new(self.clone(), group.clone(), options)
    }

    pub(super) fn as_ptr(&self) -> *const sys::RRDENG_SERIES {
        self.0.raw.as_ptr()
    }

    pub(super) fn spans(&self) -> &[sys::SeriesSpan] {
        &self.0.spans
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

fn end_hole(spans: &[sys::SeriesSpan], settled: i64) -> Option<i64> {
    let span = spans.last()?;
    let cadence = i64::from(span.cadence).max(1);
    // The Agent keeps a slot of a coarse tier for up to one more cadence before it stores it.
    let slots = if span.tier == 0 { 1 } else { 2 };
    let hole = span.stored_to + slots * cadence;
    (hole <= settled).then_some(hole)
}

/// Cursors that read ahead for each other.
///
/// The storage engine writes the pages of many metrics into one block of a file. When a cursor reads a block, the pages
/// that the other cursors of its group need next are taken from it as well. So the cursors that are read side by side
/// belong into one group. A clone is the same group.
#[derive(Clone)]
pub struct ReadGroup(pub(super) Rc<Group>);

/// Invariant: it owns `raw`.
pub(super) struct Group {
    raw: NonNull<sys::RRDENG_SERIES_GROUP>,
    /// The values that one cursor has read and not returned yet. One place for all cursors is enough: a query reads one
    /// series up to a time before it goes on with the next.
    pub(super) values: Cell<[f64; sys::SERIES_MAX_VALUES]>,
    /// The running sum after the last of the values, for a counter.
    pub(super) sum: Cell<f64>,
    /// The number of times that the place was used, to know whose values they are.
    pub(super) turn: Cell<u64>,
    /// The cursor whose slot C holds, only to compare. Each call that reads for any cursor changes it.
    pub(super) holder: Cell<*const sys::RRDENG_SERIES_CURSOR>,
}

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: this value owns the group and frees it once. Each cursor owns a clone of the `ReadGroup`, so all of
        // them are freed.
        unsafe { sys::nd_agent_series_group_free(self.raw.as_ptr()) }
    }
}

impl ReadGroup {
    /// Makes a group without cursors.
    pub fn new(_: Agent) -> Self {
        // SAFETY: the `Agent` says that the storage engine runs. C never returns null.
        let raw = unsafe { NonNull::new_unchecked(sys::nd_agent_series_group_create()) };
        Self(Rc::new(Group {
            raw,
            values: Cell::new([0.0; sys::SERIES_MAX_VALUES]),
            sum: Cell::new(0.0),
            turn: Cell::new(0),
            holder: Cell::new(ptr::null()),
        }))
    }

    pub(super) fn as_ptr(&self) -> *mut sys::RRDENG_SERIES_GROUP {
        self.0.raw.as_ptr()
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
