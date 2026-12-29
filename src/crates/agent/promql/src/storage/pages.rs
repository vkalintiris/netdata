// SPDX-License-Identifier: GPL-3.0-or-later
// The contract of netdata-agent/src/sys/storage.rs at 5e09cda807 (`src/database/engine/demand.c`), as Rust traits.
//! What the storage engine of the daemon has to give: pages and slots.
//!
//! - All times are seconds since the epoch, and an interval has both of its ends.
//! - A *span* is the part of a series that one tier serves. It is named by its place in
//!   [`StoredSeries::spans`], and the caller never names one outside of that list.
//! - A *page* is a block of samples with a fixed distance, the *cadence*. A *slot* is one place on it. The sample of a
//!   slot stands for the interval that ends at the time of the slot.
//! - A host in the database mode `ram` or `alloc` keeps its finest samples in memory. [`PageStore::open`] copies those of
//!   the interval, and gives the copy as pages of tier 0.
//! - A cursor has at most one *reader* for each span. Below, "needs the reader" means that the caller has opened it.
//! - A series and its cursors stay on one thread. No method returns while a lock is held.
//! - A method that asks a [`Stop`] fails with [`ReadCause::Cancelled`] when the stop says to end.
//! - After a failed read a reader gives the same error to every later call.
use crate::stop::Stop;
use std::{cell::Cell, fmt};
use uuid::Uuid;

/// The number of storage tiers that the daemon can have. Tier 0 has the finest samples.
pub const TIERS: usize = nd_base::STORAGE_TIERS;

/// The largest number of spans of a series.
pub const SERIES_MAX_SPANS: usize = 2 * TIERS - 1;

/// The largest number of values that a reader gives at once.
pub const SERIES_MAX_VALUES: usize = 16;

/// The bits of a value in a run that is NaN itself. Any other NaN says that the slot has no value. No arithmetic makes
/// these bits.
pub const SERIES_NAN: u64 = 0x7ff8_0000_0000_0002;

/// Why the storage engine could not read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadCause {
    Unknown,
    /// The stop ended the read, or the storage engine gave it up.
    Cancelled,
    /// The operating system could not read the file.
    Io,
    /// The block of the page is not what its index says.
    Extent,
    /// The checksum of the block is wrong.
    Checksum,
    /// The block cannot be decompressed.
    Decompression,
    /// The index of the file is wrong, or it asks for something that the reader cannot do.
    Descriptor,
    /// A slot has no valid content.
    Payload,
    /// The data was removed while it was read, because it is older than the retention.
    Expired,
}

/// A failed read. The numbers are 0 when they are not known.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadError {
    pub cause: ReadCause,
    /// `errno` of the operating system.
    pub system_errno: i32,
    /// The number of the data file.
    pub file: u32,
    /// The place of the block in the file, in units of 4096 bytes.
    pub block: u32,
    /// The slot of the page.
    pub slot: u32,
}

impl ReadError {
    /// A failure of which only the cause is known.
    pub const fn of(cause: ReadCause) -> Self {
        Self {
            cause,
            system_errno: 0,
            file: 0,
            block: 0,
            slot: 0,
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self.cause {
            ReadCause::Unknown => "unknown",
            ReadCause::Cancelled => "cancelled",
            ReadCause::Io => "I/O",
            ReadCause::Extent => "extent",
            ReadCause::Checksum => "checksum",
            ReadCause::Decompression => "decompression",
            ReadCause::Descriptor => "descriptor",
            ReadCause::Payload => "payload",
            ReadCause::Expired => "expired retention",
        };
        let Self {
            file,
            block,
            slot,
            system_errno,
            ..
        } = self;
        write!(
            formatter,
            "dbengine {cause} error (file {file}, block {block}, slot {slot}, errno {system_errno})"
        )
    }
}

/// What to open a series for. All times are seconds.
#[derive(Clone, Copy, Debug)]
pub struct SpanRequest {
    /// The first second, at least 1.
    pub first: i64,
    /// The last second, not before `first`.
    pub last: i64,
    /// With `max_cadence`: the time of the last sample that somebody asks for.
    pub last_evaluation: i64,
    /// The only tier to use. `None`: the finest data that there is, and older data from coarser tiers.
    pub tier: Option<u32>,
    /// 0 for the finest data. Else one tier is enough, if its samples are at most this many seconds apart and it has the
    /// data. When there is none, the series is opened as with 0.
    pub max_cadence: u32,
    /// With `max_cadence`: finer tiers serve what the chosen one does not have yet at the end.
    pub fine_tail: bool,
    /// The metric is a counter.
    pub counter: bool,
    /// The caller makes no cursor. It only wants to know whether there is data.
    pub only_presence: bool,
}

/// A part of a series that one tier serves.
#[derive(Clone, Copy, Debug)]
pub struct SeriesSpan {
    pub first: i64,
    pub last: i64,
    /// 0 is the finest one.
    pub tier: u32,
    /// Only for a counter, else 0: `last` plus this is the end of a coarse slot that reaches into the next span. If that
    /// slot has a value, it serves its complete interval.
    pub boundary: u32,
    /// The cadence that the tier has here.
    pub cadence: u32,
    /// The last second that the tier has of the metric, also when it is after the request.
    pub stored_to: i64,
}

/// A page, or a hole between two pages. A hole can end after the end of the span.
#[derive(Clone, Copy, Debug)]
pub struct SeriesPage {
    /// The time of the first slot, or the first second of the hole.
    pub first: i64,
    /// The time of the last slot, or the last second of the hole.
    pub last: i64,
    /// Never 0 for a page. Of a hole: the cadence of the page after it, or 0.
    pub cadence: u32,
    /// The number of slots. A hole has 0.
    pub entries: u32,
}

/// What [`PageReader::next_page`] found.
#[derive(Clone, Copy, Debug)]
pub enum Found {
    Page(SeriesPage),
    Gap(SeriesPage),
    /// The span has nothing more.
    End,
}

/// The running value of a counter. It belongs to a place in the series, so the caller keeps one for each place that it
/// wants to go on from.
#[derive(Clone, Copy, Debug)]
pub struct SeriesCounter {
    pub value: f64,
    /// False before the first slot. The reader then takes the start from the page, if the page has one, and sets it.
    pub started: bool,
}

/// What a slot holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SlotState {
    Number,
    /// The slot is stored without a value.
    Empty,
    /// No page has this time. Only a replay gives it.
    Hole,
}

/// One slot.
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub time: i64,
    /// The mean of a gauge, or the running value of a counter. NaN when `state` is not `Number`, when the slot of a
    /// counter was only read, and for a gauge when a coarse slot says that it is made of no samples.
    pub value: f64,
    pub cadence: u32,
    pub state: SlotState,
}

/// A slot that could not be read or added. The three count differently.
#[derive(Clone, Copy, Debug)]
pub enum SlotError {
    Read(ReadError),
    /// The slot was read, but the start of the counter on its page is not valid.
    Start(ReadError),
    /// The slot was read, but it cannot be added to the counter.
    Add(ReadError),
}

/// The work of all readers that a cursor had so far.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SeriesWork {
    /// Readers that were opened.
    pub readers: u64,
    /// Pages that were looked up in the page cache.
    pub lookups: u64,
    /// Pages that were taken.
    pub pages: u64,
    /// Slots that a replay decoded.
    pub replayed: u64,
    /// Slots that were decoded only to get to a later one of the same page.
    pub codec_prefix: u64,
    /// Slots that were added up only to know a counter at a later one of the same page.
    pub counter_prefix: u64,
}

/// The storage engine of all hosts.
pub trait PageStore: 'static {
    type Series: StoredSeries;

    /// Makes a group of cursors that read ahead for each other: when one reads from the disk, it also takes the pages of
    /// the others that lie in the same block. One query has one group.
    fn group(&self) -> <Self::Series as StoredSeries>::Group;

    /// Opens the stored data of a metric of a host, and decides which tier serves which part of the interval. `None`: the
    /// engine has nothing of the metric in the interval. It may read indexes from the disk.
    ///
    /// The series does not keep files: when retention deletes data that it needs, the next read fails with
    /// [`ReadCause::Expired`].
    fn open(
        &self,
        host: &[u8],
        uuid: &Uuid,
        request: &SpanRequest,
        stop: &Stop<'_>,
    ) -> Result<Option<Self::Series>, ReadError>;
}

/// The pages that a query may read of one metric.
pub trait StoredSeries {
    type Group;
    type Reader: PageReader;

    /// At least one, in the order of time, not overlapping, and at most [`SERIES_MAX_SPANS`]. Always the same.
    fn spans(&self) -> &[SeriesSpan];

    /// Makes the readers of a cursor, none of which is open. The others of the group read ahead for it up to `last`, and
    /// it counts as reading span 0 next. The result keeps what it needs of the series and the group.
    /// - `only_ends`: between the calls it keeps only the first and the last of its pages pinned, and gets the others again
    ///   when a replay needs them. Else it keeps all pages that a replay can need.
    /// - `absolute`: a negative slot of a counter in an old page counts up, as each slot of a new page does.
    fn reader(
        &self,
        group: &Self::Group,
        last: i64,
        only_ends: bool,
        absolute: bool,
    ) -> Self::Reader;
}

/// The readers of one cursor, one for each span.
pub trait PageReader {
    /// Says which span is read next, `None` when none is, for the others that read ahead. The caller says it before any
    /// call for any cursor of the group that may read from the disk.
    fn set_ahead(&mut self, span: Option<usize>);

    /// With `only_ends`: says which spans have the first and the last page. Spans without a reader may be named.
    fn set_ends(&mut self, first: Option<usize>, last: Option<usize>);

    /// The work of all readers, also of those that are closed.
    fn work(&self) -> SeriesWork;

    /// Opens the reader of a span, which has none. After an error there still is none.
    fn open(&mut self, span: usize, stop: &Stop<'_>) -> Result<(), ReadError>;

    /// Needs the reader.
    fn close(&mut self, span: usize, stop: &Stop<'_>);

    /// Goes on to the next page of a span, or to the next hole. It never gives the same page twice. Gives up what is
    /// before `keep_from`, as [`trim`](Self::trim) does. Needs the reader, and may read from the disk.
    fn next_page(
        &mut self,
        span: usize,
        keep_from: i64,
        stop: &Stop<'_>,
    ) -> Result<Found, ReadError>;

    /// The page that [`next_page`](Self::next_page) gave last, if the reader still has it. Needs the reader.
    fn front_page(&self, span: usize) -> Option<SeriesPage>;

    /// Reads slots of the front page, from `position` on, and writes only their values to `values`, see [`SERIES_NAN`].
    /// Returns how many were read: at least 1, and at most `values.len()`. It can be fewer than there are: a run ends
    /// before a bad slot, so only a bad first one is a failure, and it may end after a slot without a value. Needs the
    /// reader and a front page with more than `position` slots.
    /// - `counter` is `None` for a gauge.
    /// - Else the slots are added to `counter`, which has started, and the values are the sums. The run ends after a slot
    ///   without a value, so `counter` is always the sum after the last slot that was read.
    fn values(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut SeriesCounter>,
        values: &[Cell<f64>],
    ) -> Result<usize, SlotError>;

    /// The caller did not use the last `count` slots of the last run of the replay, or of the front page. The reader is
    /// then as if they were never read. No other call has moved the same way in between.
    fn unread(&mut self, span: usize, replay: bool, count: u32);

    /// Reads one slot of the front page. Needs the reader and a front page with more than `position` slots.
    /// - The series is a gauge: `counter` is `None`.
    /// - The series is a counter: the slot is added to `counter`. Without one the slot is only read, and the reader holds
    ///   it for [`take`](Self::take).
    fn slot(
        &mut self,
        span: usize,
        position: u32,
        counter: Option<&mut SeriesCounter>,
        stop: &Stop<'_>,
    ) -> Result<Slot, SlotError>;

    /// Adds the slot that the last call has read without a counter to `counter`, and returns the new sum. That slot was a
    /// `Number`, and no other method of this reader was called in between.
    fn take(&mut self, counter: &mut SeriesCounter, stop: &Stop<'_>) -> Result<f64, SlotError>;

    /// Whether the reader has come to this time, so that a replay can begin there. Needs the reader.
    fn replay_reached(&mut self, span: usize, time: i64) -> bool;

    /// Begins to read a span again from `first` to `last`, and ends another replay of it. Needs the reader, which has come
    /// to `last` and has not given up `first`. May read from the disk.
    fn replay_begin(
        &mut self,
        span: usize,
        first: i64,
        last: i64,
        stop: &Stop<'_>,
    ) -> Result<(), ReadError>;

    /// Moves the end of a replay that began to `last`, which is not before the old end. Needs the reader.
    fn replay_extend(&mut self, span: usize, last: i64) -> Result<(), ReadError>;

    /// The next slot of the replay, or `None` at its end. `counter` is as for [`slot`](Self::slot), but a hole is never
    /// held and never added. Needs the reader and a replay that began.
    ///
    /// Also reads up to `values.len()` slots that follow on the same page, each one cadence later, writes their values as
    /// [`values`](Self::values) does, and returns how many there are. There are none for a slot that the reader holds.
    fn replay_next(
        &mut self,
        span: usize,
        counter: Option<&mut SeriesCounter>,
        values: &[Cell<f64>],
        stop: &Stop<'_>,
    ) -> Result<Option<(Slot, usize)>, SlotError>;

    /// Ends the replay of a span, if there is one. With `keep_position` it only gives its page back, and can go on with
    /// [`replay_extend`](Self::replay_extend). Needs the reader.
    fn replay_stop(&mut self, span: usize, keep_position: bool);

    /// Gives up what is before `first`, keeps the state of the decoder there, and ends the replay. A later replay does not
    /// begin before `first`. Needs the reader, which has come to the second before `first`; it goes on by one page when it
    /// has come no further.
    fn release(&mut self, span: usize, first: i64, stop: &Stop<'_>) -> Result<(), ReadError>;

    /// Gives up the pages that end before `first`, without reading. A later replay does not begin before `first`. Needs
    /// the reader.
    fn trim(&mut self, span: usize, first: i64);
}
