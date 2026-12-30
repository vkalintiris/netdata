//! The page-only walk of the `rows` operation: a page of records, by
//! identity, without the statistics the existing request computes.
//!
//! One call reads a part of the question's window (the call's window) in the
//! page's direction:
//!
//! - the files that can hold a row on the page's side of the anchor are put
//!   in walk order: for a backward page by the newest identity they can hold
//!   (newest first), for a forward page by the oldest (oldest first). The
//!   identities come from the files' second ranges, so nothing is opened to
//!   order them;
//! - the caller asks for the next files ([`RowsWalk::next_wave`]), makes them
//!   readable and hands them back ([`RowsWalk::read_wave`]), which reads them
//!   on the engine's worker pool, several at once. Each file is tested
//!   against the page's boundary before it is read: once the page holds more
//!   than `limit` rows, a file whose nearest possible identity is beyond the
//!   `limit`-th row cannot change the page, and since the files are in walk
//!   order every file after it cannot either, so the walk ends;
//! - a part (a sealed file, an indexed chunk, a tail) is evaluated with the
//!   filter plan over the rows it can still give, and its matches become
//!   identities ([`FileRows`]); the page keeps the `limit + 1` identities
//!   nearest the anchor, and the open part or the rows of a tail that serve
//!   them;
//! - [`RowsWalk::finish`] reads the rows of the page. When the call stopped
//!   before every file was read (its budget), only rows that no unread file
//!   could precede in page order are returned, cut at whole seconds so that
//!   the next call, which covers the rest of the window, starts at a second.
//!
//! A walk made with [`RowsWalk::counting`] also gives the counts of `stats`
//! for the part its page covers, from the same evaluation of each file (see
//! `rows/counts.rs`).
//!
//! Each of the three readings (the waves, the rows of the page, its counts)
//! goes in rounds when a remote file is read by pieces
//! ([`RowsWalk::with_pieces`], `pieces.rs`).
//!
//! The existing request's page (`page.rs`, `engine.rs`) is not used: it
//! orders by a cursor that changes as files change stage and computes the
//! statistics of every file it opens. What is shared is below it: the worker
//! pool, the opening of sources, the readers, the tail scan and the filter
//! plan.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use super::cursor::NS_PER_S;
use super::fileset::{FileDesc, FileSource, files_in};
use super::filter::{Answered, At, FilterPlan, Level, level_of_number, level_of_text};
use super::identity::{FileRows, PartTimes, RecordId, RowAt};
use super::open::{self, Opened};
use super::pieces::{FetchPieces, ReadByPieces, Waiting};
use super::query::Direction;
use super::stats::Stats;
use super::wal_scan::WalScan;
use super::workers::{Job, Pool, Taken, Units, in_order, lock, panic_message};
use crate::source::Source;

mod counts;

pub use counts::RowsCounts;
use counts::{Counting, KeptFile, PageCounts};

/// Where a page starts: a place in the order of rows.
///
/// A backward and a forward page from the same time anchor with the same
/// `inclusive` partition the rows around it; from the same id anchor, those
/// with `inclusive` on exactly one of them do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowsAnchor {
    /// The place of this identity, which compares by time, file and rank
    /// whether or not its record still exists. The anchor row is on the page
    /// only when `inclusive`.
    Id { id: RecordId, inclusive: bool },
    /// The place before the rows of instant `ns` (after them when
    /// `inclusive`): backward takes `< ns` and forward `>= ns`, or with
    /// `inclusive` backward `<= ns` and forward `> ns`.
    Time { ns: i64, inclusive: bool },
}

impl RowsAnchor {
    /// The instant that ends the page's side: every row there is before it for
    /// a backward page, and at or after it for a forward one.
    fn bound(self, direction: Direction) -> i64 {
        match (self, direction) {
            (RowsAnchor::Id { id, .. }, Direction::Backward) => id.timestamp_ns.saturating_add(1),
            (RowsAnchor::Id { id, .. }, Direction::Forward) => id.timestamp_ns,
            (RowsAnchor::Time { ns, inclusive }, _) => ns.saturating_add(i64::from(inclusive)),
        }
    }

    /// The whole seconds of `window` that hold the page's side.
    pub fn narrow(self, direction: Direction, window: &Range<u32>) -> Range<u32> {
        let bound = self.bound(direction);
        match direction {
            Direction::Backward => {
                window.start..seconds_ceil(bound).clamp(window.start, window.end)
            }
            Direction::Forward => seconds_floor(bound).clamp(window.start, window.end)..window.end,
        }
    }
}

/// One call of `rows`.
#[derive(Debug, Clone)]
pub struct RowsQuery {
    /// The question's filter.
    pub plan: FilterPlan,
    /// The part of the question's window this call reads, in whole seconds.
    pub window: Range<u32>,
    pub direction: Direction,
    pub anchor: Option<RowsAnchor>,
    /// Continue strictly after this identity in the page's direction: the
    /// last row of the call before (a continuation's `at`). Both it and
    /// `anchor` hold, so the one further along in the page's direction wins
    /// and nothing is repeated.
    pub after: Option<RecordId>,
    /// At least one.
    pub limit: usize,
}

/// What the row's `t` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSource {
    /// The record's own time, or a time the stored data cannot tell from it
    /// (see [`LogRow::time_source`]).
    Record,
    /// The record had no time of its own; its observed time is used.
    Observed,
}

/// The derived level of a row (design 2.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLevel {
    Level(Level),
    /// A severity was sent but is not recognised.
    Unknown,
}

/// A row's instrumentation scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RowScope {
    pub name: Option<String>,
    pub version: Option<String>,
    /// Keys without the `scope.attributes.` prefix.
    pub attributes: Vec<(String, String)>,
}

/// One record as a page returns it. The stored pairs are split by their
/// paths: `resource.attributes.*` into `resource`, `scope.*` into `scope`,
/// the first `severity_text`, `severity_number`, `event_name` and `body`
/// into their members, and every other pair (attributes, the leaves of a map
/// or array body, a repeated value of the named fields) into `fields`, in
/// stored order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRow {
    pub id: RecordId,
    /// Ingest resolves a record's time from `time_unix_nano`, else from
    /// `observed_time_unix_nano`, else from the clock, and stores the
    /// observed time as sent (0 when unset). So a row whose time equals its
    /// set observed time is [`TimeSource::Observed`] (a sender that set both
    /// to the same instant reads so too); every other row is
    /// [`TimeSource::Record`], including one stamped by the clock, which the
    /// stored data cannot tell from a record's own time.
    pub time_source: TimeSource,
    /// `None` when unset.
    pub observed_ns: Option<i64>,
    /// `None` when unset (all zero) or not stored.
    pub trace_id: Option<sfst::TraceId>,
    pub span_id: Option<sfst::SpanId>,
    /// `None` when zero or not stored.
    pub flags: Option<u32>,
    /// `None` when the record has neither `severity_number` nor
    /// `severity_text`.
    pub level: Option<RowLevel>,
    /// Keys without the `resource.attributes.` prefix.
    pub resource: Vec<(String, String)>,
    pub scope: RowScope,
    pub severity_text: Option<String>,
    /// As stored: text.
    pub severity_number: Option<String>,
    pub event_name: Option<String>,
    /// A body that is one value; a map or array body is in `fields`.
    pub body: Option<String>,
    /// The record's other pairs, full stored paths as keys.
    pub fields: Vec<(String, String)>,
}

/// The per-row columns of a row as read; `None` for a column the part does
/// not store.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Columns {
    observed_ns: Option<i64>,
    trace_id: Option<sfst::TraceId>,
    span_id: Option<sfst::SpanId>,
    flags: Option<u32>,
}

const RESOURCE_PREFIX: &str = "resource.attributes.";
const SCOPE_ATTRIBUTES_PREFIX: &str = "scope.attributes.";

impl LogRow {
    pub(super) fn new(id: RecordId, pairs: Vec<(String, String)>, columns: Columns) -> LogRow {
        let mut row = LogRow {
            id,
            time_source: TimeSource::Record,
            observed_ns: columns.observed_ns.filter(|&ns| ns != 0),
            trace_id: columns.trace_id.filter(|id| !id.is_unset()),
            span_id: columns.span_id.filter(|id| !id.is_unset()),
            flags: columns.flags.filter(|&flags| flags != 0),
            level: None,
            resource: Vec::new(),
            scope: RowScope::default(),
            severity_text: None,
            severity_number: None,
            event_name: None,
            body: None,
            fields: Vec::new(),
        };
        if row.observed_ns == Some(id.timestamp_ns) {
            row.time_source = TimeSource::Observed;
        }

        for (key, value) in pairs {
            if let Some(rest) = key.strip_prefix(RESOURCE_PREFIX) {
                row.resource.push((rest.to_string(), value));
                continue;
            }
            if let Some(rest) = key.strip_prefix(SCOPE_ATTRIBUTES_PREFIX) {
                row.scope.attributes.push((rest.to_string(), value));
                continue;
            }
            let slot = match key.as_str() {
                "scope.name" => &mut row.scope.name,
                "scope.version" => &mut row.scope.version,
                "severity_text" => &mut row.severity_text,
                "severity_number" => &mut row.severity_number,
                "event_name" => &mut row.event_name,
                "body" => &mut row.body,
                _ => {
                    row.fields.push((key, value));
                    continue;
                }
            };
            // A second value of a named field (not written by ingest) stays
            // visible among the fields.
            if slot.is_none() {
                *slot = Some(value);
            } else {
                row.fields.push((key, value));
            }
        }

        let by_number = row.severity_number.as_deref().and_then(level_of_number);
        let by_text = row.severity_text.as_deref().and_then(level_of_text);
        row.level = match by_number.or(by_text) {
            Some(level) => Some(RowLevel::Level(level)),
            None if row.severity_number.is_some() || row.severity_text.is_some() => {
                Some(RowLevel::Unknown)
            }
            None => None,
        };
        row
    }
}

/// Why a page could not be read.
#[derive(Debug, thiserror::Error)]
pub enum RowsError {
    #[error("the call was cancelled")]
    Cancelled,
    /// A part chosen for the page could not be read again for its rows.
    #[error("reading the rows of the page failed: {0}")]
    Materialize(String),
}

/// A page, and what part of the call's window it is exact for.
#[derive(Debug)]
pub struct RowsPage {
    /// In page order: newest first for a backward page, oldest first for a
    /// forward one.
    pub rows: Vec<LogRow>,
    /// The part of the call's window every matching row of which, on the
    /// page's side of the anchor, is in `rows` or nearer the anchor than the
    /// first of them: for a backward page from the anchor's second (or the
    /// window's end) down to `covered.start`, for a forward page from the
    /// anchor's second (or the window's start) up to `covered.end`.
    pub covered: Range<u32>,
    /// The window's far end was reached: no row remains.
    pub complete: bool,
    /// How many files can hold rows in the part of the call's window not
    /// covered.
    pub remaining_files: u64,
    /// The walk stopped before every file it needed was read.
    pub budget_stopped: bool,
    /// The file of the id anchor, or of the identity the call continues
    /// after, is not among the files of the window; the page continued from
    /// that identity's place as if it existed.
    pub anchor_gone: bool,
    /// Files that could not be read, by index of description, with the
    /// reason. Their rows are missing from the page.
    pub failed: Vec<(usize, String)>,
    /// Files whose rows on the page could not be read once the walk had
    /// chosen them, by index of description, with the reason: every row of
    /// such a file is left out of the page. Unlike a file of `failed`, one of
    /// these is named by every page whose rows it would have held.
    pub rows_failed: Vec<(usize, String)>,
    /// The identity a continuation starts after: the last row's, or past it
    /// that of a row left out with its file. `None` when the page accounted
    /// for no row.
    pub ends_at: Option<RecordId>,
    /// The identities left out with the files of `rows_failed`, with the
    /// file's index of description.
    dropped: Vec<(RecordId, usize)>,
    /// The conditions and the text that read rows in an indexed part.
    pub searched: Vec<At>,
    /// The files read (not counting those found unable to contribute
    /// before being read).
    pub opened: usize,
    direction: Direction,
    window: Range<u32>,
    /// What a counting walk kept, until [`count`](Self::count) uses it.
    counts: Option<PageCounts>,
}

impl RowsPage {
    /// Keep the first `n` rows (a byte budget ended the page there): the
    /// page then continues after the last row kept.
    pub fn keep(&mut self, n: usize, files: &[FileDesc]) {
        if n >= self.rows.len() {
            return;
        }
        self.rows.truncate(n);
        let Some(last) = self.rows.last() else {
            return;
        };
        let last = last.id;
        self.covered = covered_to_row(self.direction, &self.covered, last.timestamp_ns);
        self.complete = false;
        self.budget_stopped = false;
        self.remaining_files = remaining_files(files, self.direction, &self.window, &self.covered);
        self.ends_at = Some(last);
        // A file stays named only while a row it lost is still on the page's
        // side of its new end.
        let direction = self.direction;
        let before_end = |id: &RecordId| match direction {
            Direction::Backward => *id > last,
            Direction::Forward => *id < last,
        };
        self.dropped.retain(|(id, _)| before_end(id));
        let dropped = &self.dropped;
        self.rows_failed
            .retain(|(file, _)| dropped.iter().any(|(_, f)| f == file));
    }

    /// The counts of the part the page covers, for a walk made with
    /// [`RowsWalk::counting`]: what [`count`](super::count) gives over
    /// `covered` for the files the walk read. `None` for any other walk.
    ///
    /// Call it once, after [`keep`](Self::keep): the counts are of `covered`
    /// as it is then, and what the walk kept for them is used up. A file
    /// that could not be counted is in [`Stats::failed`], by index of
    /// description.
    pub fn count(&mut self, cancel: &CancellationToken) -> Result<Option<Stats>, RowsError> {
        match self.counts.take() {
            Some(counts) => counts.count(self.covered.clone(), cancel).map(Some),
            None => Ok(None),
        }
    }
}

/// The covered part when the page ends at a row of time `t`: the whole
/// seconds on the anchor's side of that row's second.
fn covered_to_row(direction: Direction, covered: &Range<u32>, t: i64) -> Range<u32> {
    let second = seconds_floor(t);
    match direction {
        Direction::Backward => (second + 1).min(covered.end)..covered.end,
        Direction::Forward => covered.start..second.max(covered.start),
    }
}

fn seconds_floor(ns: i64) -> u32 {
    u32::try_from(ns.div_euclid(NS_PER_S)).unwrap_or(if ns < 0 { 0 } else { u32::MAX })
}

fn seconds_ceil(ns: i64) -> u32 {
    let floor = seconds_floor(ns);
    if i64::from(floor) * NS_PER_S == ns {
        floor
    } else {
        floor.saturating_add(1)
    }
}

/// How many files can hold rows in the part of `window` not covered.
fn remaining_files(
    files: &[FileDesc],
    direction: Direction,
    window: &Range<u32>,
    covered: &Range<u32>,
) -> u64 {
    let rest = match direction {
        Direction::Backward => window.start..covered.start,
        Direction::Forward => covered.end..window.end,
    };
    files_in(files, &rest)
}

/// The rows a page can take: the call's window, narrowed by the anchor and
/// by the identity the call continues after.
#[derive(Debug, Clone)]
struct PageSide {
    direction: Direction,
    /// `[lo, hi)` in nanoseconds.
    lo: i64,
    hi: i64,
    /// The identities a row must be past in the page's direction, each with
    /// whether a row equal to it is on the page: an id anchor, and the
    /// identity a continuation starts after (exclusive).
    places: Vec<(RecordId, bool)>,
}

impl PageSide {
    fn new(query: &RowsQuery) -> PageSide {
        let mut lo = i64::from(query.window.start) * NS_PER_S;
        let mut hi = i64::from(query.window.end) * NS_PER_S;
        let mut places = Vec::new();
        if let Some(anchor) = query.anchor {
            match query.direction {
                Direction::Backward => hi = hi.min(anchor.bound(query.direction)),
                Direction::Forward => lo = lo.max(anchor.bound(query.direction)),
            }
            if let RowsAnchor::Id { id, inclusive } = anchor {
                places.push((id, inclusive));
            }
        }
        if let Some(after) = query.after {
            places.push((after, false));
        }
        for (id, _) in &places {
            match query.direction {
                Direction::Backward => hi = hi.min(id.timestamp_ns.saturating_add(1)),
                Direction::Forward => lo = lo.max(id.timestamp_ns),
            }
        }
        PageSide {
            direction: query.direction,
            lo,
            hi,
            places,
        }
    }

    /// Whether `id` is past `place` in the page's direction (or equal to it,
    /// when `inclusive`).
    fn past(&self, id: &RecordId, place: &RecordId, inclusive: bool) -> bool {
        match self.direction {
            Direction::Backward => id < place || (inclusive && id == place),
            Direction::Forward => id > place || (inclusive && id == place),
        }
    }

    /// Whether a row of identity `id` is on the page's side.
    fn holds(&self, id: &RecordId) -> bool {
        if id.timestamp_ns < self.lo || id.timestamp_ns >= self.hi {
            return false;
        }
        // The window's bounds hold a time anchor.
        for (place, inclusive) in &self.places {
            if !self.past(id, place, *inclusive) {
                return false;
            }
        }
        true
    }

    /// Whether `a` is nearer the anchor than `b`.
    fn nearer(&self, a: &RecordId, b: &RecordId) -> bool {
        match self.direction {
            Direction::Backward => a > b,
            Direction::Forward => a < b,
        }
    }

    /// The times `[first, last]` a file can hold on the page's side, from its
    /// second range; `None` when it holds none there.
    fn span(&self, file: &FileDesc) -> Option<(i64, i64)> {
        let first = (i64::from(file.min_s) * NS_PER_S).max(self.lo);
        let last = ((i64::from(file.max_s) + 1) * NS_PER_S - 1).min(self.hi - 1);
        if first > last {
            return None;
        }
        // The identity of the file at those times furthest along in the page's
        // direction: when it is not past a place, no row of the file is.
        let furthest = match self.direction {
            Direction::Backward => RecordId {
                timestamp_ns: first,
                file: file.id,
                rank: 0,
            },
            Direction::Forward => RecordId {
                timestamp_ns: last,
                file: file.id,
                rank: u32::MAX,
            },
        };
        for (place, inclusive) in &self.places {
            if !self.past(&furthest, place, *inclusive) {
                return None;
            }
        }
        Some((first, last))
    }

    /// The identity of a file nearest the anchor it can hold, from its span:
    /// what the walk orders by and tests against the boundary.
    fn key(&self, file: &FileDesc, (first, last): (i64, i64)) -> RecordId {
        match self.direction {
            Direction::Backward => RecordId {
                timestamp_ns: last,
                file: file.id,
                rank: u32::MAX,
            },
            Direction::Forward => RecordId {
                timestamp_ns: first,
                file: file.id,
                rank: 0,
            },
        }
    }

    /// Whether a file whose nearest identity is `key` cannot give a row
    /// nearer the anchor than `boundary`.
    fn beyond(&self, key: &RecordId, boundary: &RecordId) -> bool {
        self.nearer(boundary, key)
    }

    /// The window a part is evaluated over: the page's side, narrowed to the
    /// rows not beyond `boundary`, in whole seconds (a window of whole
    /// seconds is answered from the per-second counts, not the timestamps).
    fn evaluation_window(&self, boundary: Option<RecordId>) -> Range<i64> {
        let (mut lo, mut hi) = (self.lo, self.hi);
        if let Some(boundary) = boundary {
            match self.direction {
                Direction::Backward => lo = lo.max(boundary.timestamp_ns),
                Direction::Forward => hi = hi.min(boundary.timestamp_ns + 1),
            }
        }
        let lo = i64::from(seconds_floor(lo)) * NS_PER_S;
        let hi = i64::from(seconds_ceil(hi)) * NS_PER_S;
        lo..hi
    }
}

/// Where a row of the page is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot {
    /// The index of the file's description.
    file: usize,
    part: usize,
    position: u32,
}

/// What serves the rows of a part that holds a row of the page: the open
/// part, read again for its rows (with its description, for a failure), or
/// the rows of a tail, taken from its scan.
enum Held {
    Indexed(Arc<Opened>, String),
    Tail(HashMap<u32, LogRow>),
}

/// The page as files fold into it: the `limit + 1` identities nearest the
/// anchor, and what serves their rows.
struct RunningPage {
    direction: Direction,
    limit: usize,
    slots: BTreeMap<RecordId, Slot>,
    held: HashMap<(usize, usize), Held>,
}

impl RunningPage {
    fn bound(&self) -> usize {
        self.limit + 1
    }

    /// The `limit`-th nearest identity once the page holds more than `limit`:
    /// no row beyond it can be on the page, and one more row is known.
    fn boundary(&self) -> Option<RecordId> {
        if self.slots.len() <= self.limit {
            return None;
        }
        let nth = match self.direction {
            Direction::Backward => self.slots.keys().nth_back(self.limit - 1),
            Direction::Forward => self.slots.keys().nth(self.limit - 1),
        };
        nth.copied()
    }

    fn add(&mut self, read: FileRead) {
        for (id, slot) in read.candidates {
            self.slots.insert(id, slot);
        }
        while self.slots.len() > self.bound() {
            match self.direction {
                Direction::Backward => self.slots.pop_first(),
                Direction::Forward => self.slots.pop_last(),
            };
        }
        let mut used: HashSet<(usize, usize)> = HashSet::new();
        for slot in self.slots.values() {
            used.insert((slot.file, slot.part));
        }
        for (key, held) in read.held {
            if used.contains(&key) {
                self.held.insert(key, held);
            }
        }
        self.held.retain(|key, _| used.contains(key));
    }

    /// The identities in page order, nearest the anchor first.
    fn in_page_order(&self) -> Vec<(RecordId, Slot)> {
        let mut out = Vec::with_capacity(self.slots.len());
        match self.direction {
            Direction::Backward => {
                for (id, slot) in self.slots.iter().rev() {
                    out.push((*id, *slot));
                }
            }
            Direction::Forward => {
                for (id, slot) in &self.slots {
                    out.push((*id, *slot));
                }
            }
        }
        out
    }
}

/// What reading one file gave.
#[derive(Default)]
struct FileRead {
    candidates: Vec<(RecordId, Slot)>,
    held: Vec<((usize, usize), Held)>,
    searched: Vec<At>,
    /// For a walk that counts: what the file left to count.
    kept: Option<KeptFile>,
}

/// What the walk's workers share.
struct WalkShared {
    side: PageSide,
    plan: FilterPlan,
    limit: usize,
    page: Mutex<RunningPage>,
    opened: AtomicUsize,
    /// For a walk that counts.
    counting: Option<Counting>,
}

/// Where a file of the walk order is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Not read: it may hold rows nearer the anchor than any unread file
    /// after it.
    Pending,
    /// Read, failed, or found unable to contribute.
    Done,
}

/// One call's walk over its files (see the module docs).
pub struct RowsWalk {
    shared: Arc<WalkShared>,
    /// Indices of descriptions in walk order.
    order: Vec<usize>,
    /// Per position of `order`: the file's span on the page's side and its
    /// nearest identity.
    spans: Vec<(i64, i64)>,
    keys: Vec<RecordId>,
    state: Vec<State>,
    /// The positions `0..leading` of `order`: the files whose nearest
    /// identity is in the leading second, the second of the first file.
    leading: usize,
    /// The first position of `order` not yet handed out.
    next: usize,
    /// The positions of the files handed out by the last
    /// [`next_wave`](Self::next_wave), by index of description.
    wave: HashMap<usize, usize>,
    waves: usize,
    failed: Vec<(usize, String)>,
    searched: Vec<At>,
    anchor_gone: bool,
    window: Range<u32>,
    pieces: Option<Arc<dyn FetchPieces>>,
}

impl RowsWalk {
    /// The most files a walk that counts keeps the matches of (see
    /// [`counting`](Self::counting)).
    pub const KEPT_FILES_MAX: usize = counts::KEPT_FILES_MAX;

    /// The walk over `files`, the descriptions of every file of the call's
    /// window.
    pub fn new(files: &[FileDesc], query: RowsQuery) -> RowsWalk {
        RowsWalk::over(files, query, None)
    }

    /// The walk of the default list (newest first from the end of `window`,
    /// no anchor) that also counts `counts` over the part its page covers:
    /// see [`RowsPage::count`]. Only for this list is the covered part one
    /// the files read were evaluated over whole.
    ///
    /// The walk keeps the matches of the files it reads until the page is
    /// counted. Once it keeps those of [`KEPT_FILES_MAX`](Self::KEPT_FILES_MAX)
    /// files it starts no further file, the files of its leading second
    /// apart: the call ends as at its budget, and the counts are of the
    /// smaller part the page then covers.
    pub fn counting(
        files: &[FileDesc],
        plan: FilterPlan,
        window: Range<u32>,
        limit: usize,
        counts: RowsCounts,
    ) -> RowsWalk {
        let query = RowsQuery {
            plan,
            window,
            direction: Direction::Backward,
            anchor: None,
            after: None,
            limit,
        };
        RowsWalk::over(files, query, Some(Counting::new(counts)))
    }

    fn over(files: &[FileDesc], query: RowsQuery, counting: Option<Counting>) -> RowsWalk {
        let side = PageSide::new(&query);

        let mut entries: Vec<(RecordId, usize, (i64, i64))> = Vec::new();
        for (i, file) in files.iter().enumerate() {
            if let Some(span) = side.span(file) {
                entries.push((side.key(file, span), i, span));
            }
        }
        match side.direction {
            Direction::Backward => entries.sort_by_key(|e| std::cmp::Reverse(e.0)),
            Direction::Forward => entries.sort_by_key(|e| e.0),
        }
        let mut order = Vec::with_capacity(entries.len());
        let mut spans = Vec::with_capacity(entries.len());
        let mut keys = Vec::with_capacity(entries.len());
        for (key, i, span) in entries {
            order.push(i);
            spans.push(span);
            keys.push(key);
        }

        // An id anchor or a continuation's identity whose file is not among
        // the window's files: the page continues from its place all the same.
        let mut places = Vec::new();
        if let Some(RowsAnchor::Id { id, .. }) = query.anchor {
            places.push(id);
        }
        if let Some(after) = query.after {
            places.push(after);
        }
        let mut anchor_gone = false;
        for place in places {
            let in_window = place.timestamp_ns >= i64::from(query.window.start) * NS_PER_S
                && place.timestamp_ns < i64::from(query.window.end) * NS_PER_S;
            let mut found = false;
            for file in files {
                if file.id == place.file {
                    found = true;
                    break;
                }
            }
            anchor_gone |= in_window && !found;
        }

        let mut leading = 0;
        if let Some(first) = keys.first() {
            let second = seconds_floor(first.timestamp_ns);
            while leading < keys.len() && seconds_floor(keys[leading].timestamp_ns) == second {
                leading += 1;
            }
        }

        let state = vec![State::Pending; order.len()];
        RowsWalk {
            shared: Arc::new(WalkShared {
                page: Mutex::new(RunningPage {
                    direction: side.direction,
                    limit: query.limit.max(1),
                    slots: BTreeMap::new(),
                    held: HashMap::new(),
                }),
                side,
                plan: query.plan,
                limit: query.limit.max(1),
                opened: AtomicUsize::new(0),
                counting,
            }),
            order,
            spans,
            keys,
            state,
            leading,
            next: 0,
            wave: HashMap::new(),
            waves: 0,
            failed: Vec::new(),
            searched: Vec::new(),
            anchor_gone,
            window: query.window,
            pieces: None,
        }
    }

    /// Read remote files by the pieces that `pieces` gets. A file it cannot
    /// get gives no row, and only `pieces` names it; one that already gave a
    /// row to the page is also in [`RowsPage::rows_failed`], and one whose
    /// matches were to be counted in [`Stats::failed`].
    pub fn with_pieces(mut self, pieces: Arc<dyn FetchPieces>) -> RowsWalk {
        self.pieces = Some(pieces);
        self
    }

    /// The files that can hold a row on the page's side, in walk order.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Whether every file of the leading second is read, failed, or found
    /// unable to contribute. From then on [`finish`](Self::finish) covers
    /// at least that second (or the page is full), so a caller that reads
    /// until then whatever its budget moves the question on with every
    /// call.
    pub fn leading_read(&self) -> bool {
        for state in &self.state[..self.leading] {
            if *state == State::Pending {
                return false;
            }
        }
        true
    }

    /// The next files to read, at most `max`, as indices of descriptions;
    /// empty when the walk has ended (every file handed out, or the rest
    /// cannot change the page).
    ///
    /// A wave takes the files whose spans overlap the span of the files
    /// already in it (they can all hold rows near the anchor), and files
    /// wholly beyond them only up to an allowance: none in the first wave;
    /// later, as many as the rows still missing need at the rate of rows per
    /// file read so far, and `max` when no file read has given a row, so that
    /// a filter that matches rarely is read in parallel. A walk that counts
    /// takes no more files than bring it to the cap on what it keeps, at the
    /// rate so far: what a wave reads beyond the cap is thrown away.
    pub fn next_wave(&mut self, max: usize) -> Vec<usize> {
        self.wave.clear();
        if self.kept_full() {
            return Vec::new();
        }
        let (boundary, found, bound) = {
            let page = lock(&self.shared.page);
            (page.boundary(), page.slots.len(), page.bound())
        };
        let side = &self.shared.side;
        let read = self.shared.opened.load(Ordering::Relaxed);
        let max = match &self.shared.counting {
            Some(counting) => max.min(counting.files_to_full(read)),
            None => max,
        };
        let allowance = if self.waves == 0 {
            1
        } else if found == 0 {
            max
        } else {
            (bound.saturating_sub(found) * read)
                .div_ceil(found)
                .clamp(1, max.max(1))
        };

        let mut wave = Vec::new();
        // Backward: the oldest time of the wave's files; forward: the newest.
        let mut reach: Option<i64> = None;
        while self.next < self.order.len() && wave.len() < max.max(1) {
            let position = self.next;
            if let Some(boundary) = &boundary
                && side.beyond(&self.keys[position], boundary)
            {
                // Every file after it in walk order is beyond the boundary too.
                for state in &mut self.state[position..] {
                    *state = State::Done;
                }
                self.next = self.order.len();
                break;
            }
            let (first, last) = self.spans[position];
            if let Some(reach) = reach {
                let disjoint = match side.direction {
                    Direction::Backward => last < reach,
                    Direction::Forward => first > reach,
                };
                if disjoint && wave.len() >= allowance {
                    break;
                }
            }
            reach = Some(match (side.direction, reach) {
                (Direction::Backward, Some(r)) => r.min(first),
                (Direction::Backward, None) => first,
                (Direction::Forward, Some(r)) => r.max(last),
                (Direction::Forward, None) => last,
            });
            self.wave.insert(self.order[position], position);
            wave.push(self.order[position]);
            self.next += 1;
        }
        if !wave.is_empty() {
            self.waves += 1;
        }
        wave
    }

    /// Of `files`, files of the last wave not read yet, those the page still
    /// needs: a caller that reads a wave in parts asks before it fetches the
    /// next one. The others are done: beyond the page's boundary. None is
    /// needed once the walk keeps as much as it may; those stay pending.
    pub fn still_needed(&mut self, files: &[usize]) -> Vec<usize> {
        if self.kept_full() {
            return Vec::new();
        }
        let boundary = lock(&self.shared.page).boundary();
        let mut needed = Vec::with_capacity(files.len());
        for &i in files {
            let Some(&position) = self.wave.get(&i) else {
                continue;
            };
            if let Some(boundary) = &boundary
                && self.shared.side.beyond(&self.keys[position], boundary)
            {
                self.state[position] = State::Done;
            } else {
                needed.push(i);
            }
        }
        needed
    }

    /// Whether a walk that counts keeps as much as it may: it then reads no
    /// further file, and the files left pending end the page as a budget
    /// does. The files of the leading second are read all the same, so that
    /// every call covers at least that second.
    fn kept_full(&self) -> bool {
        match &self.shared.counting {
            Some(counting) => counting.full() && self.leading_read(),
            None => false,
        }
    }

    /// Read the files of the last wave, or a part of them (a wave may be read
    /// in several calls): `sources` are those made readable, `unread` those
    /// that could not be (the caller reports them). Files are
    /// read on the engine's worker pool; none is started once `deadline` has
    /// passed, and those left unread keep the walk from covering what they
    /// could hold. A remote file read by pieces is read again until it lacks
    /// none or the page no longer needs it. After the deadline those of the
    /// round under way are finished, or the next call would fetch the same
    /// pieces again; those waiting for a later round are left to it.
    /// Returns [`RowsError::Cancelled`] when `cancel` fired.
    pub fn read_wave(
        &mut self,
        sources: Vec<(usize, FileSource)>,
        unread: &[usize],
        deadline: Option<Instant>,
        cancel: &CancellationToken,
    ) -> Result<(), RowsError> {
        for i in unread {
            if let Some(&position) = self.wave.get(i) {
                self.state[position] = State::Done;
            }
        }
        let mut ready = sources;
        let mut waiting = Waiting::new(self.pieces.clone());
        let mut begun = false;
        loop {
            let starts_by = if begun { None } else { deadline };
            let lacking = self.read_once(ready, starts_by, cancel)?;
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                if !begun {
                    return Ok(());
                }
                waiting.retain(|_| false);
            }
            waiting.add(lacking);
            let files: Vec<usize> = waiting.files().collect();
            let needed: HashSet<usize> = self.still_needed(&files).into_iter().collect();
            waiting.retain(|(i, _)| needed.contains(i));
            if waiting.is_empty() {
                return Ok(());
            }
            begun = true;
            let unread;
            (ready, unread) = waiting.fetch();
            for (i, _) in unread {
                if let Some(&position) = self.wave.get(&i) {
                    self.state[position] = State::Done;
                }
            }
        }
    }

    /// Read those of `sources` that lack no piece, and return the others.
    fn read_once(
        &mut self,
        sources: Vec<(usize, FileSource)>,
        deadline: Option<Instant>,
        cancel: &CancellationToken,
    ) -> Result<Vec<(usize, FileSource)>, RowsError> {
        if cancel.is_cancelled() {
            return Err(RowsError::Cancelled);
        }
        if sources.is_empty() {
            return Ok(Vec::new());
        }

        let total = sources.len();
        let job = Arc::new(WaveJob {
            walk: Arc::clone(&self.shared),
            // No file of the leading second is in this wave.
            capped: self.shared.counting.is_some() && self.leading_read(),
            sources: sources.into_iter().map(|s| Mutex::new(Some(s))).collect(),
            done: Mutex::new(Vec::new()),
            lacking: Mutex::new(Vec::new()),
            failed: Mutex::new(Vec::new()),
            searched: Mutex::new(Vec::new()),
            deadline,
            cancel: cancel.clone(),
            stop: cancel.child_token(),
            units: Units::new(total),
        });
        Pool::shared().submit(Arc::clone(&job) as Arc<dyn Job>);
        job.units.wait();
        if cancel.is_cancelled() {
            return Err(RowsError::Cancelled);
        }

        for i in lock(&job.done).iter() {
            if let Some(&position) = self.wave.get(i) {
                self.state[position] = State::Done;
            }
        }
        self.failed.extend(std::mem::take(&mut *lock(&job.failed)));
        for at in std::mem::take(&mut *lock(&job.searched)) {
            if !self.searched.contains(&at) {
                self.searched.push(at);
            }
        }
        Ok(in_order(&job.lacking))
    }

    /// The page: its rows read, and what it covers. `files` are the
    /// descriptions the walk was made from.
    pub fn finish(self, files: &[FileDesc]) -> Result<RowsPage, RowsError> {
        let side = self.shared.side.clone();
        let direction = side.direction;
        let mut first_pending = None;
        for (position, state) in self.state.iter().enumerate() {
            if *state == State::Pending {
                first_pending = Some(position);
                break;
            }
        }
        // Rows nearer the anchor than every unread file's nearest identity are
        // final; whole seconds of them are returned, so that the next call
        // starts at a second.
        let edge = first_pending.map(|position| self.keys[position]);

        let (slots, held, limit) = {
            let mut page = lock(&self.shared.page);
            let held = std::mem::take(&mut page.held);
            (page.in_page_order(), held, page.limit)
        };
        let counts = self
            .shared
            .counting
            .as_ref()
            .map(|counting| counting.page(self.shared.plan.clone(), self.pieces.clone()));
        let opened = self.shared.opened.load(Ordering::Relaxed);
        // The page has a boundary: files beyond it were skipped and the files
        // read were not searched past it.
        let bounded = slots.len() > limit;

        let mut kept: Vec<(RecordId, Slot)> = Vec::with_capacity(slots.len());
        for (id, slot) in slots {
            if let Some(edge) = &edge {
                let edge_second = seconds_floor(edge.timestamp_ns);
                let row_second = seconds_floor(id.timestamp_ns);
                let whole = match direction {
                    Direction::Backward => row_second > edge_second,
                    Direction::Forward => row_second < edge_second,
                };
                if !whole {
                    break;
                }
            }
            kept.push((id, slot));
        }

        let anchor_end = match direction {
            Direction::Backward => seconds_ceil(side.hi).max(self.window.start),
            Direction::Forward => seconds_floor(side.lo).min(self.window.end),
        };
        let whole = match direction {
            Direction::Backward => self.window.start..anchor_end,
            Direction::Forward => anchor_end..self.window.end,
        };
        // A full page ends at its last row. That holds for a walk stopped at
        // its budget too: nothing past the boundary is known, so the part
        // cannot reach the unread file's second.
        let (covered, complete, budget_stopped) = if bounded && kept.len() >= limit {
            kept.truncate(limit);
            let t = kept[limit - 1].0.timestamp_ns;
            (covered_to_row(direction, &whole, t), false, false)
        } else if let Some(edge) = &edge {
            (
                covered_to_row(direction, &whole, edge.timestamp_ns),
                false,
                true,
            )
        } else {
            (whole, true, false)
        };

        let ends_at = kept.last().map(|(id, _)| *id);
        let read = materialize(kept, held, self.pieces)?;
        let remaining_files = remaining_files(files, direction, &self.window, &covered);
        let mut failed = self.failed;
        failed.sort_by_key(|(i, _)| *i);
        let mut searched = self.searched;
        searched.sort();
        Ok(RowsPage {
            rows: read.rows,
            covered,
            complete,
            remaining_files,
            budget_stopped,
            anchor_gone: self.anchor_gone,
            failed,
            rows_failed: read.failed,
            ends_at,
            dropped: read.dropped,
            searched,
            opened,
            direction,
            window: self.window,
            counts,
        })
    }
}

/// One wave of files on the worker pool: a unit per file.
struct WaveJob {
    walk: Arc<WalkShared>,
    /// The cap on what a walk that counts keeps stops this wave.
    capped: bool,
    /// Per unit, until it runs.
    sources: Vec<Mutex<Option<(usize, FileSource)>>>,
    /// The files read, failed, or found unable to contribute.
    done: Mutex<Vec<usize>>,
    /// The files that asked for pieces not in memory, with their units.
    lacking: Mutex<Vec<(usize, (usize, FileSource))>>,
    failed: Mutex<Vec<(usize, String)>>,
    searched: Mutex<Vec<At>>,
    deadline: Option<Instant>,
    cancel: CancellationToken,
    /// Fires with `cancel`, and at the deadline: no unit starts after it.
    stop: CancellationToken,
    units: Units,
}

impl Job for WaveJob {
    fn take(&self) -> Option<Taken> {
        if let Some(deadline) = self.deadline
            && Instant::now() >= deadline
        {
            self.stop.cancel();
        }
        if self.capped
            && let Some(counting) = &self.walk.counting
            && counting.full()
        {
            self.stop.cancel();
        }
        self.units.take(&self.stop)
    }

    fn run(&self, unit: usize, _worker: usize) {
        let file = lock(&self.sources[unit]).take();
        if !self.cancel.is_cancelled()
            && let Some(file) = file
        {
            let (index, source) = &file;
            let read = catch_unwind(AssertUnwindSafe(|| self.read(*index, source)));
            // Whatever the reading returned: a failed read of a piece may
            // have been taken for something else on its way here.
            if file.lacking().is_some() {
                lock(&self.lacking).push((unit, file));
                self.units.finish();
                return;
            }
            if !matches!(read, Ok(Ok(None))) {
                self.walk.opened.fetch_add(1, Ordering::Relaxed);
            }
            match read {
                Ok(Ok(read)) => self.take_in(read),
                Ok(Err(reason)) => lock(&self.failed).push((*index, reason)),
                Err(payload) => lock(&self.failed).push((
                    *index,
                    format!("reading it panicked: {}", panic_message(&*payload)),
                )),
            }
            lock(&self.done).push(*index);
        }
        self.units.finish();
    }
}

impl WaveJob {
    /// What the file gives, `None` for one beyond the page.
    fn read(&self, index: usize, source: &FileSource) -> Result<Option<FileRead>, String> {
        let walk = &self.walk;
        let boundary = lock(&walk.page).boundary();
        if let Some(boundary) = &boundary
            && let Some(span) = walk.side.span(&source.file)
            && walk
                .side
                .beyond(&walk.side.key(&source.file, span), boundary)
        {
            return Ok(None);
        }
        read_file(
            &walk.side,
            &walk.plan,
            walk.limit + 1,
            index,
            source,
            boundary,
            walk.counting.as_ref(),
        )
        .map(Some)
    }

    /// Add to the page what a file gave.
    fn take_in(&self, read: Option<FileRead>) {
        let Some(mut read) = read else {
            return;
        };
        let walk = &self.walk;
        if let Some(counting) = &walk.counting
            && let Some(kept) = read.kept.take()
        {
            counting.keep(kept);
        }
        lock(&self.searched).extend(read.searched.iter().copied());
        lock(&walk.page).add(read);
    }
}

/// Read one file: its matches on the page's side, nearest the anchor first,
/// at most `bound` per part, with their identities; and for a walk that
/// counts, what each part's evaluation left to count.
fn read_file(
    side: &PageSide,
    plan: &FilterPlan,
    bound: usize,
    index: usize,
    source: &FileSource,
    boundary: Option<RecordId>,
    counting: Option<&Counting>,
) -> Result<FileRead, String> {
    let plan = plan.with_window(side.evaluation_window(boundary));
    let mut out = FileRead::default();
    let mut kept = counting.map(|_| KeptFile::new(index, &source.file));
    // A chunk's rank counts the rows of its time in the chunks before it and
    // a tail's in every chunk, so a write-ahead file needs every chunk's
    // times; a sealed file's only when it has a match.
    let all_times = source.indexed.len() > 1 || source.tail.is_some();

    // Per indexed part: its matches, its times when read, and the open part
    // when it has a match.
    let mut matches: Vec<Vec<u32>> = Vec::with_capacity(source.indexed.len());
    let mut times_of: Vec<Option<sfst::TimeColumn>> = Vec::with_capacity(source.indexed.len());
    let mut opens: Vec<Option<(Arc<Opened>, String)>> = Vec::with_capacity(source.indexed.len());
    for part in &source.indexed {
        let describe = || part.source.describe();
        let opened = open::try_open_described(&part.source, describe)?;
        let (matched, times, counted) = opened.with_reader(describe, |reader| {
            let found = plan
                .evaluate_indexed(reader)
                .map_err(|e| format!("{}: {e}", describe()))?;
            for (at, answered) in found.answers() {
                if answered == Answered::Rows {
                    out.searched.push(at);
                }
            }
            let matched = found.matched().to_vec();
            let times = if all_times || !matched.is_empty() {
                let times = reader
                    .time_column()
                    .map_err(|e| format!("{}: {e}", describe()))?;
                Some(times)
            } else {
                None
            };
            let counted = counting.map(|c| c.of_part(found, !matched.is_empty()));
            Ok((matched, times, counted))
        })?;
        let held = !matched.is_empty();
        let counts = matches!(&counted, Some((_, Some(_))));
        let opened = (held || counts).then(|| Arc::new(opened));
        if let Some(kept) = &mut kept
            && let Some((searched, found)) = counted
        {
            let matches = found
                .zip(opened.clone())
                .map(|(found, opened)| (opened, describe().into_owned(), found));
            kept.indexed(&part.summary, searched, matches);
        }
        opens.push(match opened {
            Some(opened) if held => Some((opened, describe().into_owned())),
            _ => None,
        });
        matches.push(matched);
        times_of.push(times);
    }

    let tail = match &source.tail {
        Some(tail) => {
            let scan = tail
                .scan(true)
                .map_err(|e| format!("{}: the write-ahead tail: {e}", tail.path.display()))?;
            let found = plan
                .evaluate_tail(&scan)
                .map_err(|e| format!("{}: the write-ahead tail: {e}", tail.path.display()))?;
            let matched = found.matched().to_vec();
            let times = scan.timestamps();
            // Shared with what a walk that counts keeps of the tail.
            let scan = Arc::new(scan);
            if let Some(kept) = &mut kept
                && let Some(counting) = counting
                && let (_, Some(found)) = counting.of_part(found, !matched.is_empty())
            {
                let description = format!("{}: the write-ahead tail", tail.path.display());
                kept.tail(Arc::clone(&scan), description, found);
            }
            Some((scan, matched, times))
        }
        None => None,
    };

    out.kept = kept;

    let mut any = false;
    for matched in &matches {
        any |= !matched.is_empty();
    }
    if let Some((_, matched, _)) = &tail {
        any |= !matched.is_empty();
    }
    if !any {
        return Ok(out);
    }

    let mut part_times = Vec::with_capacity(matches.len() + 1);
    for times in &times_of {
        match times {
            Some(times) => part_times.push(PartTimes::Indexed(times)),
            // Only a sealed file without a match lacks its times, and it has
            // no row to rank.
            None => return Ok(out),
        }
    }
    if let Some((_, _, times)) = &tail {
        part_times.push(PartTimes::Tail(times));
    }
    let rows = FileRows::new(source.file.id, part_times);

    for (p, matched) in matches.iter().enumerate() {
        // Within a part identities rise with positions: walk from the end
        // nearest the anchor and stop at the first row beyond the boundary.
        let n = matched.len();
        let mut taken = 0;
        for k in 0..n {
            let position = match side.direction {
                Direction::Backward => matched[n - 1 - k],
                Direction::Forward => matched[k],
            };
            let id = rows
                .id(RowAt { part: p, position })
                .map_err(|e| format!("{}: {e}", source.indexed[p].source.describe()))?
                .ok_or_else(|| {
                    format!("a matched row has no identity (part {p}, row {position})")
                })?;
            if !side.holds(&id) {
                continue;
            }
            if let Some(boundary) = &boundary
                && side.nearer(boundary, &id)
            {
                break;
            }
            out.candidates.push((
                id,
                Slot {
                    file: index,
                    part: p,
                    position,
                },
            ));
            taken += 1;
            if taken == bound {
                break;
            }
        }
        if let Some((opened, description)) = opens[p].take() {
            out.held
                .push(((index, p), Held::Indexed(opened, description)));
        }
    }

    if let Some((scan, matched, _)) = &tail {
        let p = matches.len();
        let ids = rows
            .part_ids(p)
            .map_err(|e| format!("{}: the write-ahead tail: {e}", source.file.id.to_stem()))?
            .ok_or_else(|| "the write-ahead tail has no identities".to_string())?;
        let mut found: Vec<(RecordId, u32)> = Vec::new();
        for &position in matched {
            let id = ids[position as usize];
            if !side.holds(&id) {
                continue;
            }
            if let Some(boundary) = &boundary
                && side.nearer(boundary, &id)
            {
                continue;
            }
            found.push((id, position));
        }
        match side.direction {
            Direction::Backward => found.sort_by_key(|e| std::cmp::Reverse(e.0)),
            Direction::Forward => found.sort_by_key(|e| e.0),
        }
        found.truncate(bound);

        let mut positions = Vec::with_capacity(found.len());
        for (_, position) in &found {
            positions.push(*position);
        }
        let materialized = scan.materialize_rows(&positions);
        let mut kept = HashMap::with_capacity(found.len());
        for ((id, position), row) in found.into_iter().zip(materialized) {
            let columns = tail_columns(scan, position);
            kept.insert(position, LogRow::new(id, row.fields, columns));
            out.candidates.push((
                id,
                Slot {
                    file: index,
                    part: p,
                    position,
                },
            ));
        }
        if !kept.is_empty() {
            out.held.push(((index, p), Held::Tail(kept)));
        }
    }
    Ok(out)
}

/// The rows of an indexed part to read: identity and position.
type PartRows = Vec<(RecordId, u32)>;

/// The rows of a page as read: those of the files whose rows could be read,
/// and the files whose rows could not, with the identities they lost.
struct ReadRows {
    rows: Vec<LogRow>,
    failed: Vec<(usize, String)>,
    dropped: Vec<(RecordId, usize)>,
}

/// The rows of `kept`, in its order, from what serves them. A file a part
/// of which cannot be read loses every row of the page.
fn materialize(
    kept: Vec<(RecordId, Slot)>,
    mut held: HashMap<(usize, usize), Held>,
    pieces: Option<Arc<dyn FetchPieces>>,
) -> Result<ReadRows, RowsError> {
    // The rows of each indexed part, read at once on the pool.
    let mut groups: Vec<((usize, usize), PartRows)> = Vec::new();
    let mut group_of: HashMap<(usize, usize), usize> = HashMap::new();
    for (id, slot) in &kept {
        let key = (slot.file, slot.part);
        if let Some(Held::Indexed(..)) = held.get(&key) {
            let g = *group_of.entry(key).or_insert_with(|| {
                groups.push((key, Vec::new()));
                groups.len() - 1
            });
            groups[g].1.push((*id, slot.position));
        }
    }
    let mut jobs = Vec::with_capacity(groups.len());
    for (key, rows) in groups {
        let Some(Held::Indexed(opened, description)) = held.remove(&key) else {
            continue;
        };
        jobs.push(PartJob {
            file: key.0,
            // What a walk that counts kept is of the same source.
            opened: opened.apart(),
            description,
            rows,
        });
    }
    let read = read_parts(jobs, pieces);

    let mut failed: Vec<(usize, String)> = Vec::new();
    let mut by_id: HashMap<RecordId, LogRow> = HashMap::with_capacity(kept.len());
    for (file, part) in read {
        match part {
            Ok(rows) => {
                for row in rows {
                    by_id.insert(row.id, row);
                }
            }
            Err(reason) => {
                if !failed.iter().any(|(f, _)| *f == file) {
                    failed.push((file, reason));
                }
            }
        }
    }
    failed.sort_by_key(|(file, _)| *file);

    let mut rows = Vec::with_capacity(kept.len());
    let mut dropped = Vec::new();
    for (id, slot) in kept {
        if failed.iter().any(|(f, _)| *f == slot.file) {
            dropped.push((id, slot.file));
            continue;
        }
        let row = match by_id.remove(&id) {
            Some(row) => row,
            None => match held.get_mut(&(slot.file, slot.part)) {
                Some(Held::Tail(tail)) => tail.remove(&slot.position).ok_or_else(|| {
                    RowsError::Materialize(format!("a tail row of the page was not kept: {id:?}"))
                })?,
                _ => {
                    return Err(RowsError::Materialize(format!(
                        "a row of the page has no part to read it from: {id:?}"
                    )));
                }
            },
        };
        rows.push(row);
    }
    Ok(ReadRows {
        rows,
        failed,
        dropped,
    })
}

/// One indexed part whose rows a page holds.
struct PartJob {
    /// The index of the file's description.
    file: usize,
    opened: Arc<Opened>,
    description: String,
    rows: PartRows,
}

/// The rows of one part, or why they could not be read.
type PartRead = Result<Vec<LogRow>, String>;

impl ReadByPieces for PartJob {
    fn file(&self) -> usize {
        self.file
    }

    fn lacking(&self) -> Option<Arc<chunk_file::Held>> {
        self.opened.lacking()
    }

    fn read_from(&mut self, source: Source) -> std::io::Result<()> {
        self.opened = Arc::new(open::try_open(&source)?);
        Ok(())
    }
}

/// Per part, in no order: its file and its rows, or why they could not be
/// read.
fn read_parts(parts: Vec<PartJob>, pieces: Option<Arc<dyn FetchPieces>>) -> Vec<(usize, PartRead)> {
    let mut read = Vec::with_capacity(parts.len());
    let mut ready = parts;
    let mut waiting = Waiting::new(pieces);
    loop {
        waiting.add(ReadJob::run(ready, &mut read));
        if waiting.is_empty() {
            return read;
        }
        let unread;
        (ready, unread) = waiting.fetch();
        for part in unread {
            let reason = "its rows could not be fetched from the remote store";
            read.push((part.file, Err(format!("{}: {reason}", part.description))));
        }
    }
}

/// The rows of the page's indexed parts, read on the worker pool: a unit per
/// part.
struct ReadJob {
    /// Per unit, until it runs.
    parts: Vec<Mutex<Option<PartJob>>>,
    read: Mutex<Vec<(usize, PartRead)>>,
    /// The parts that asked for pieces not in memory, with their units.
    lacking: Mutex<Vec<(usize, PartJob)>>,
    cancel: CancellationToken,
    units: Units,
}

impl ReadJob {
    /// Add to `read` the rows of those of `parts` that lack no piece, and
    /// return the others.
    fn run(parts: Vec<PartJob>, read: &mut Vec<(usize, PartRead)>) -> Vec<PartJob> {
        if parts.is_empty() {
            return Vec::new();
        }
        let total = parts.len();
        let job = Arc::new(ReadJob {
            parts: parts.into_iter().map(|p| Mutex::new(Some(p))).collect(),
            read: Mutex::new(Vec::with_capacity(total)),
            lacking: Mutex::new(Vec::new()),
            cancel: CancellationToken::new(),
            units: Units::new(total),
        });
        Pool::shared().submit(Arc::clone(&job) as Arc<dyn Job>);
        job.units.wait();
        read.append(&mut lock(&job.read));
        in_order(&job.lacking)
    }
}

impl Job for ReadJob {
    fn take(&self) -> Option<Taken> {
        self.units.take(&self.cancel)
    }

    fn run(&self, unit: usize, _worker: usize) {
        if let Some(part) = lock(&self.parts[unit]).take() {
            let result =
                match catch_unwind(AssertUnwindSafe(|| read_rows(&part.opened, &part.rows))) {
                    Ok(result) => result.map_err(|e| e.to_string()),
                    Err(payload) => Err(format!(
                        "reading the rows panicked: {}",
                        panic_message(&*payload)
                    )),
                };
            if part.lacking().is_some() {
                lock(&self.lacking).push((unit, part));
            } else {
                let result =
                    result.map_err(|e| format!("{}: cannot read its rows: {e}", part.description));
                lock(&self.read).push((part.file, result));
            }
        }
        self.units.finish();
    }
}

/// The per-row columns of row `position` of a tail, when its scan kept them.
pub(super) fn tail_columns(scan: &WalScan, position: u32) -> Columns {
    match scan.row_columns(position) {
        Some(c) => Columns {
            observed_ns: Some(c.observed_ns),
            trace_id: Some(c.trace_id),
            span_id: Some(c.span_id),
            flags: Some(c.flags),
        },
        None => Columns::default(),
    }
}

/// The rows at `rows` (identity and position) of an indexed part, with their
/// per-row columns.
pub(super) fn read_rows(
    opened: &Opened,
    rows: &[(RecordId, u32)],
) -> Result<Vec<LogRow>, sfst::Error> {
    let contents = opened.read()?;
    let reader = sfst::IndexReader::open_bytes(contents.bytes())?;
    let mut at = Vec::with_capacity(rows.len());
    for (id, position) in rows {
        at.push((*position, id.timestamp_ns));
    }
    // Everything is asked for before anything fails, so that one reading over
    // the pieces of a remote file names all it can.
    let materialized = reader.materialize_rows_at(&at);
    let table = reader.columns_table();
    let observed = table
        .contains(sfst::ObservedTimestamps::NAME)
        .then(|| reader.observed_timestamps())
        .transpose();
    let trace_ids = table
        .contains(sfst::TraceIds::NAME)
        .then(|| reader.trace_ids())
        .transpose();
    let span_ids = table
        .contains(sfst::SpanIds::NAME)
        .then(|| reader.span_ids())
        .transpose();
    let flags = table
        .contains(sfst::Flags::NAME)
        .then(|| reader.flags())
        .transpose();
    let materialized = materialized?;
    let (observed, trace_ids, span_ids, flags) = (observed?, trace_ids?, span_ids?, flags?);

    let mut out = Vec::with_capacity(rows.len());
    for ((id, position), row) in rows.iter().zip(materialized) {
        let p = *position as usize;
        let columns = Columns {
            observed_ns: observed.as_ref().and_then(|c| c.0.get(p).copied()),
            trace_id: trace_ids
                .as_ref()
                .and_then(|c| (p < c.len()).then(|| c.get(p))),
            span_id: span_ids
                .as_ref()
                .and_then(|c| (p < c.len()).then(|| c.get(p))),
            flags: flags.as_ref().and_then(|c| c.0.get(p).copied()),
        };
        out.push(LogRow::new(*id, row.fields, columns));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
