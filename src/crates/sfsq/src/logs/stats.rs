//! The statistics of the `stats` operation: the matches over time and the
//! values of keys, in one pass over a call's files.
//!
//! A call covers a part of the question's window (`StatsQuery::part`, chosen
//! by [`select_newest`](super::select_newest) so that the call's files are
//! exactly those that can hold records in it). Each file is read once, on the
//! engine's worker pool: every part of it (a sealed file, an indexed chunk, a
//! tail) is evaluated with the filter plan narrowed to the call's part, and
//! its matches are counted:
//!
//! - **timeline**: per slot of the grid `[origin + k·step, ...)` clipped to
//!   the part, the count of matches; with `by`, per slot the count per value
//!   of the field (or of `level`), the records without it, and the records
//!   of parts where the field is of high class (`uncounted`, kept in the
//!   count);
//! - **values**: per key, the count per value under the query without the
//!   conditions on that key ([`PartMatch::matched_without`]), the records
//!   without the key, and the count of all those records.
//!
//! Counts are of positions inside the part, never of whole files, so they
//! add exactly across calls, including for a file that spans a call's edge.
//! The existing request's engine (`engine.rs`, `evaluate.rs`) is not used: it
//! counts under its own filter type; what is shared is below it (the worker
//! pool, the opening of sources, the readers, the tail scan, the plan).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use super::cursor::NS_PER_S;
use super::fileset::FileSource;
use super::filter::{
    Answered, At, FilterPlan, PartMatch, level_sets_indexed, level_sets_tail, level_value_name,
};
use super::open;
use super::pieces::{FetchPieces, ReadByPieces, Waiting};
use super::wal_scan::WalScan;
use super::workers::{Job, Pool, Taken, Units, in_order, lock, panic_message};

/// The derived key `level`.
const LEVEL: &str = "level";

/// What one call counts.
#[derive(Debug, Clone)]
pub struct StatsQuery {
    /// The query; its window is replaced by `part`.
    pub plan: FilterPlan,
    /// The call's part of the window, in whole seconds: what every count is
    /// of.
    pub part: Range<u32>,
    pub timeline: Option<TimelineAsk>,
    /// The keys whose values are counted.
    pub values: Vec<String>,
    /// The most values of `timeline.by` listed; the counts of the others are
    /// summed per slot as `unlisted`.
    pub by_limit: usize,
    /// The most values listed per key of `values`; beyond, the list is
    /// truncated.
    pub values_limit: usize,
}

/// The grid of the timeline and its breakdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineAsk {
    /// Seconds, at least one.
    pub step: u32,
    /// Seconds since the epoch: slot `k` starts at `origin + k·step`.
    pub origin: i64,
    /// A stored field or `level`.
    pub by: Option<String>,
}

/// The counts of one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    pub timeline: Option<TimelineCounts>,
    /// Per key of [`StatsQuery::values`], in its order.
    pub values: Vec<KeyValues>,
    /// Files that could not be read, by index of the sources given, with
    /// why; none of their records is counted.
    pub failed: Vec<(usize, String)>,
    /// The conditions and the text that an indexed part answered by reading
    /// rows.
    pub searched: Vec<At>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineCounts {
    /// With `by`: the listed values, most matches in the call first, then by
    /// value; then `None` when a slot holds records without the field. A
    /// value longer than [`crate::suggest::DISPLAY_MAX_BYTES`] is cut there,
    /// and values sharing a cut text are one series, counted together.
    pub series: Vec<Option<String>>,
    /// The indices in `series` of cut texts.
    pub cut_series: Vec<usize>,
    /// The slots with a match, in time order.
    pub buckets: Vec<BucketCounts>,
    /// `by` had more values than `by_limit`: the buckets carry `unlisted`.
    pub cut: bool,
    /// The records of parts where the `by` field could not be counted.
    pub uncounted: Option<Uncounted>,
}

/// One slot of the grid, clipped to the call's part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketCounts {
    /// Seconds: `[start, end)`.
    pub start: u32,
    pub end: u32,
    pub count: u64,
    /// With `by`: the series with a match here, by index in
    /// [`TimelineCounts::series`], in its order.
    pub by: Vec<(usize, u64)>,
    /// The records of parts where the `by` field could not be counted.
    pub uncounted: u64,
    /// The summed counts of the values not listed.
    pub unlisted: u64,
}

/// Records that matched but could not be given a value of a key, and the
/// files they are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uncounted {
    pub records: u64,
    pub files: u64,
}

/// The values of one key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyValues {
    Counted {
        key: String,
        /// The records that match the query without the conditions on the
        /// key, `uncounted` ones included.
        matches: u64,
        /// Those of them without the key.
        null: u64,
        /// Most first, then by value; at most `values_limit`. A value longer
        /// than [`crate::suggest::DISPLAY_MAX_BYTES`] is cut there, and values
        /// sharing a cut text are one entry, counted together.
        values: Vec<(String, u64)>,
        /// The indices in `values` of cut texts.
        cut: Vec<usize>,
        truncated: bool,
        uncounted: Option<Uncounted>,
    },
    /// Every part with a match holds the key at high class.
    NotCountable {
        key: String,
        /// The most distinct values one of those files holds.
        distinct_at_least: u64,
        uncounted: Uncounted,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum StatsError {
    #[error("the call was cancelled")]
    Cancelled,
}

/// How many files the first call of a question takes: two per worker, so
/// that it is read in two rounds of the pool whatever the files cost.
pub fn first_call_files() -> usize {
    Pool::shared().threads() * 2
}

/// The counting of one `stats` call over its files, handed over in parts: a
/// call may have more remote files than the download cache holds together.
pub struct StatsRun {
    query: StatsQuery,
    shared: Arc<Shared>,
    acc: Acc,
    pieces: Option<Arc<dyn FetchPieces>>,
}

impl StatsRun {
    pub fn new(query: StatsQuery) -> StatsRun {
        let shared = Arc::new(Shared::new(&query));
        let acc = Acc::new(shared.keys.len());
        StatsRun {
            query,
            shared,
            acc,
            pieces: None,
        }
    }

    /// Read remote files by the pieces that `pieces` gets. Those it cannot
    /// get are not counted, and only it names them.
    pub fn with_pieces(mut self, pieces: Arc<dyn FetchPieces>) -> StatsRun {
        self.pieces = Some(pieces);
        self
    }

    /// Count `sources` too, on the engine's worker pool: files made readable,
    /// each with its index among the call's descriptions, each handed over
    /// once. Blocking.
    pub fn read(
        &mut self,
        sources: Vec<(usize, FileSource)>,
        cancel: &CancellationToken,
    ) -> Result<(), StatsError> {
        let mut ready = sources;
        let mut waiting = Waiting::new(self.pieces.clone());
        loop {
            waiting.add(self.read_once(ready, cancel)?);
            if waiting.is_empty() {
                return Ok(());
            }
            (ready, _) = waiting.fetch();
        }
    }

    /// Count those of `sources` that lack no piece, and return the others.
    fn read_once(
        &mut self,
        sources: Vec<(usize, FileSource)>,
        cancel: &CancellationToken,
    ) -> Result<Vec<(usize, FileSource)>, StatsError> {
        if cancel.is_cancelled() {
            return Err(StatsError::Cancelled);
        }
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let shared = &self.shared;
        let threads = Pool::shared().threads();
        let mut accs = Vec::with_capacity(threads);
        for _ in 0..threads {
            accs.push(Mutex::new(Acc::new(shared.keys.len())));
        }
        let total = sources.len();
        let job = Arc::new(StatsJob {
            shared: Arc::clone(shared),
            sources: sources.into_iter().map(|s| Mutex::new(Some(s))).collect(),
            accs,
            lacking: Mutex::new(Vec::new()),
            cancel: cancel.clone(),
            units: Units::new(total),
        });
        Pool::shared().submit(Arc::clone(&job) as Arc<dyn Job>);
        job.units.wait();
        if cancel.is_cancelled() {
            return Err(StatsError::Cancelled);
        }
        for worker in &job.accs {
            self.acc.merge(std::mem::replace(
                &mut *lock(worker),
                Acc::new(shared.keys.len()),
            ));
        }
        Ok(in_order(&job.lacking))
    }

    /// The statistics of every file read.
    pub fn finish(self) -> Stats {
        finish(self.acc, &self.query, &self.shared)
    }
}

/// What every unit of a call reads. The modules beside this one can count
/// parts they evaluated themselves: each with [`count_part`] into an
/// [`Acc`], then [`finish`].
pub(super) struct Shared {
    /// The query's plan over the call's part.
    plan: FilterPlan,
    slots: Option<Slots>,
    by: Option<String>,
    keys: Vec<String>,
}

impl Shared {
    pub(super) fn new(query: &StatsQuery) -> Shared {
        let part = query.part.clone();
        Shared {
            plan: query
                .plan
                .with_window(i64::from(part.start) * NS_PER_S..i64::from(part.end) * NS_PER_S),
            slots: query
                .timeline
                .as_ref()
                .map(|t| Slots::new(part.clone(), t.step, t.origin)),
            by: query.timeline.as_ref().and_then(|t| t.by.clone()),
            keys: query.values.clone(),
        }
    }
}

/// The slots of the grid that hold seconds of the call's part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Slots {
    part: Range<u32>,
    origin: i128,
    step: i128,
    /// The grid index `k` of slot 0.
    first: i128,
    len: usize,
}

impl Slots {
    pub(super) fn new(part: Range<u32>, step: u32, origin: i64) -> Slots {
        let step = i128::from(step.max(1));
        let origin = i128::from(origin);
        if part.start >= part.end {
            return Slots {
                part,
                origin,
                step,
                first: 0,
                len: 0,
            };
        }
        let first = (i128::from(part.start) - origin).div_euclid(step);
        let last = (i128::from(part.end - 1) - origin).div_euclid(step);
        Slots {
            part,
            origin,
            step,
            first,
            len: usize::try_from(last - first + 1).expect("the slots of a part fit"),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// The seconds `[start, end)` of slot `i`, clipped to the part.
    pub(super) fn bounds(&self, i: usize) -> (u32, u32) {
        let start = self.origin + (self.first + i as i128) * self.step;
        let end = start + self.step;
        let start = start.max(i128::from(self.part.start));
        let end = end.min(i128::from(self.part.end));
        (
            u32::try_from(start).expect("inside the part"),
            u32::try_from(end).expect("inside the part"),
        )
    }

    /// The slot holding second `s`, when `s` is in the part.
    pub(super) fn of_second(&self, s: u32) -> Option<usize> {
        if !self.part.contains(&s) {
            return None;
        }
        let k = (i128::from(s) - self.origin).div_euclid(self.step);
        Some(usize::try_from(k - self.first).expect("a slot of the part"))
    }

    /// The slots holding any second of `[lo, hi]` that is in the part.
    pub(super) fn covering(&self, lo: u32, hi: u32) -> Range<usize> {
        let lo = lo.max(self.part.start);
        let hi = hi.min(self.part.end.saturating_sub(1));
        match (self.of_second(lo), self.of_second(hi)) {
            (Some(a), Some(b)) if lo <= hi => a..b + 1,
            _ => 0..0,
        }
    }
}

/// The second of a time in nanoseconds, when it is one a part can hold.
fn second_of(ns: i64) -> Option<u32> {
    u32::try_from(ns.div_euclid(NS_PER_S)).ok()
}

/// Counts per slot, sparse.
type PerSlot = BTreeMap<usize, u64>;

fn add_slots(map: &mut PerSlot, first: usize, counts: &[u64]) {
    for (i, &count) in counts.iter().enumerate() {
        if count > 0 {
            *map.entry(first + i).or_insert(0) += count;
        }
    }
}

/// Per slot, the records of `counts` that are not of `with`.
fn add_without(map: &mut PerSlot, first: usize, counts: &[u64], with: &[u64]) {
    let mut without = Vec::with_capacity(with.len());
    for (count, with) in counts.iter().zip(with) {
        without.push(count - with);
    }
    add_slots(map, first, &without);
}

fn merge_slots(into: &mut PerSlot, from: PerSlot) {
    for (slot, count) in from {
        *into.entry(slot).or_insert(0) += count;
    }
}

/// The counts gathered by a worker, or from one file.
pub(super) struct Acc {
    counts: PerSlot,
    series: HashMap<String, PerSlot>,
    null: PerSlot,
    uncounted: PerSlot,
    uncounted_files: BTreeSet<usize>,
    values: Vec<ValuesAcc>,
    failed: Vec<(usize, String)>,
    searched: Vec<At>,
}

#[derive(Default)]
struct ValuesAcc {
    counts: HashMap<String, u64>,
    matches: u64,
    null: u64,
    /// A part with a match counted the key.
    counted: bool,
    uncounted_records: u64,
    uncounted_files: BTreeSet<usize>,
    distinct_at_least: u64,
}

impl Acc {
    pub(super) fn new(keys: usize) -> Acc {
        let mut values = Vec::with_capacity(keys);
        for _ in 0..keys {
            values.push(ValuesAcc::default());
        }
        Acc {
            counts: PerSlot::new(),
            series: HashMap::new(),
            null: PerSlot::new(),
            uncounted: PerSlot::new(),
            uncounted_files: BTreeSet::new(),
            values,
            failed: Vec::new(),
            searched: Vec::new(),
        }
    }

    pub(super) fn merge(&mut self, other: Acc) {
        merge_slots(&mut self.counts, other.counts);
        for (value, slots) in other.series {
            merge_slots(self.series.entry(value).or_default(), slots);
        }
        merge_slots(&mut self.null, other.null);
        merge_slots(&mut self.uncounted, other.uncounted);
        self.uncounted_files.extend(other.uncounted_files);
        for (mine, theirs) in self.values.iter_mut().zip(other.values) {
            for (value, count) in theirs.counts {
                *mine.counts.entry(value).or_insert(0) += count;
            }
            mine.matches += theirs.matches;
            mine.null += theirs.null;
            mine.counted |= theirs.counted;
            mine.uncounted_records += theirs.uncounted_records;
            mine.uncounted_files.extend(theirs.uncounted_files);
            mine.distinct_at_least = mine.distinct_at_least.max(theirs.distinct_at_least);
        }
        self.failed.extend(other.failed);
        for at in other.searched {
            self.searched(at);
        }
    }

    /// Note that an indexed part answered `at` by reading rows.
    pub(super) fn searched(&mut self, at: At) {
        if !self.searched.contains(&at) {
            self.searched.push(at);
        }
    }

    /// Note that `file` could not be read, with why.
    pub(super) fn failed(&mut self, file: usize, reason: String) {
        self.failed.push((file, reason));
    }
}

/// One call's files on the worker pool: a unit per file.
struct StatsJob {
    shared: Arc<Shared>,
    /// Per unit, until it runs.
    sources: Vec<Mutex<Option<(usize, FileSource)>>>,
    /// Per worker: what its units counted.
    accs: Vec<Mutex<Acc>>,
    /// The files that asked for pieces not in memory, with their units.
    lacking: Mutex<Vec<(usize, (usize, FileSource))>>,
    cancel: CancellationToken,
    units: Units,
}

impl Job for StatsJob {
    fn take(&self) -> Option<Taken> {
        self.units.take(&self.cancel)
    }

    fn run(&self, unit: usize, worker: usize) {
        let file = lock(&self.sources[unit]).take();
        if !self.cancel.is_cancelled()
            && let Some(file) = file
        {
            let (index, source) = &file;
            // A file counts whole or not at all: its parts are gathered
            // apart and added only once every part is read.
            let mut counted = Acc::new(self.shared.keys.len());
            let read = catch_unwind(AssertUnwindSafe(|| {
                read_file(&mut counted, *index, source, &self.shared)
            }));
            // Whatever the reading returned: a failed read of a piece may
            // have been taken for something else on its way here.
            if file.lacking().is_some() {
                lock(&self.lacking).push((unit, file));
                self.units.finish();
                return;
            }
            let mut acc = lock(&self.accs[worker]);
            match read {
                Ok(Ok(())) => acc.merge(counted),
                Ok(Err(reason)) => acc.failed(*index, reason),
                Err(payload) => acc.failed(
                    *index,
                    format!("reading it panicked: {}", panic_message(&*payload)),
                ),
            }
        }
        self.units.finish();
    }
}

/// Whether a chunk of the whole seconds `min_s..=max_s` lies wholly outside
/// `window`, the call's part in nanoseconds: it holds nothing to count.
/// The search counts use the same rule, so that they equal `stats`.
pub(super) fn outside(min_s: u32, max_s: u32, window: &Range<i64>) -> bool {
    let min_ns = i64::from(min_s) * NS_PER_S;
    let max_ns = (i64::from(max_s) + 1) * NS_PER_S;
    max_ns <= window.start || min_ns >= window.end
}

/// Count every part of one file into `acc`.
fn read_file(
    acc: &mut Acc,
    index: usize,
    source: &FileSource,
    shared: &Shared,
) -> Result<(), String> {
    let window = shared.plan.window_ns();
    for part in &source.indexed {
        if outside(
            part.summary.min_timestamp_s,
            part.summary.max_timestamp_s,
            &window,
        ) {
            continue;
        }
        let describe = || part.source.describe();
        let opened = open::try_open_described(&part.source, describe)?;
        opened.with_reader(describe, |reader| {
            let found = shared
                .plan
                .evaluate_indexed(reader)
                .map_err(|e| format!("{}: {e}", describe()))?;
            for (at, answered) in found.answers() {
                if answered == Answered::Rows {
                    acc.searched(at);
                }
            }
            count_part(acc, index, &Part::Indexed(reader), &found, shared)
                .map_err(|e| format!("{}: {e}", describe()))
        })?;
    }
    if let Some(tail) = &source.tail {
        let describe = || format!("{}: the write-ahead tail", tail.path.display());
        let scan = tail
            .scan(true)
            .map_err(|e| format!("{}: {e}", describe()))?;
        let found = shared
            .plan
            .evaluate_tail(&scan)
            .map_err(|e| format!("{}: {e}", describe()))?;
        count_part(acc, index, &Part::Tail(&scan), &found, shared)
            .map_err(|e| format!("{}: {e}", describe()))?;
    }
    Ok(())
}

/// A part of a file as the counting reads it.
pub(super) enum Part<'p, 'r> {
    Indexed(&'p sfst::IndexReader<'r>),
    Tail(&'p WalScan),
}

/// Where a part's positions fall among the slots counted.
enum Grid {
    /// An indexed part: per slot from `first`, its position range.
    Ranges {
        first: usize,
        ranges: Vec<(u32, u32)>,
    },
    /// A tail: per row its slot counted from `first`, of `len`.
    Rows {
        first: usize,
        len: usize,
        slot_of: Vec<Option<u32>>,
    },
}

impl Grid {
    fn first(&self) -> usize {
        match self {
            Grid::Ranges { first, .. } | Grid::Rows { first, .. } => *first,
        }
    }

    fn len(&self) -> usize {
        match self {
            Grid::Ranges { ranges, .. } => ranges.len(),
            Grid::Rows { len, .. } => *len,
        }
    }

    /// The positions of `set` per slot.
    fn counts(&self, set: &sfst::PositionSet) -> Vec<u64> {
        match self {
            Grid::Ranges { ranges, .. } => set.range_counts(ranges),
            Grid::Rows { len, slot_of, .. } => {
                let mut counts = vec![0; *len];
                for position in set.to_vec() {
                    if let Some(slot) = slot_of[position as usize] {
                        counts[slot as usize] += 1;
                    }
                }
                counts
            }
        }
    }
}

impl Part<'_, '_> {
    fn universe(&self) -> u32 {
        match self {
            Part::Indexed(reader) => reader.summary().record_count,
            Part::Tail(scan) => {
                u32::try_from(scan.num_rows()).expect("a tail holds under 2^32 rows")
            }
        }
    }

    /// The slots of `slots` this part's records can fall in.
    fn grid(&self, slots: &Slots) -> Result<Grid, String> {
        match self {
            Part::Indexed(reader) => {
                let summary = reader.summary();
                let held = slots.covering(summary.min_timestamp_s, summary.max_timestamp_s);
                if held.is_empty() {
                    return Ok(Grid::Ranges {
                        first: 0,
                        ranges: Vec::new(),
                    });
                }
                let mut edges = Vec::with_capacity(held.len() + 1);
                for i in held.clone() {
                    edges.push(i64::from(slots.bounds(i).0) * NS_PER_S);
                }
                edges.push(i64::from(slots.bounds(held.end - 1).1) * NS_PER_S);
                let bounds = reader.positions_before(&edges).map_err(|e| e.to_string())?;
                let mut ranges = Vec::with_capacity(held.len());
                for pair in bounds.windows(2) {
                    ranges.push((pair[0], pair[1]));
                }
                Ok(Grid::Ranges {
                    first: held.start,
                    ranges,
                })
            }
            Part::Tail(scan) => {
                let rows = scan.num_rows();
                let mut global = Vec::with_capacity(rows);
                let mut held: Option<(usize, usize)> = None;
                for position in 0..rows {
                    let slot =
                        second_of(scan.time_of_row(position)).and_then(|s| slots.of_second(s));
                    if let Some(slot) = slot {
                        held = Some(match held {
                            Some((lo, hi)) => (lo.min(slot), hi.max(slot)),
                            None => (slot, slot),
                        });
                    }
                    global.push(slot);
                }
                let Some((lo, hi)) = held else {
                    return Ok(Grid::Rows {
                        first: 0,
                        len: 0,
                        slot_of: vec![None; rows],
                    });
                };
                let mut slot_of = Vec::with_capacity(rows);
                for slot in global {
                    slot_of.push(slot.map(|s| (s - lo) as u32));
                }
                Ok(Grid::Rows {
                    first: lo,
                    len: hi - lo + 1,
                    slot_of,
                })
            }
        }
    }

    /// One slot holding every position of `window_ns`: what the values of a
    /// key are counted in. An indexed part counts over the window's position
    /// range, so that a scope holding all of it is seen to be unconstrained
    /// ([`sfst::IndexReader::count_values`]).
    fn whole(&self, window_ns: Range<i64>) -> Result<Grid, String> {
        match self {
            Part::Indexed(reader) => {
                let (lo, hi) = reader
                    .range_positions(window_ns)
                    .map_err(|e| e.to_string())?;
                Ok(Grid::Ranges {
                    first: 0,
                    ranges: vec![(lo, hi)],
                })
            }
            Part::Tail(_) => Ok(Grid::Rows {
                first: 0,
                len: 1,
                slot_of: vec![Some(0); self.universe() as usize],
            }),
        }
    }

    fn level_sets(&self, scope: &sfst::PositionSet) -> Result<Vec<sfst::PositionSet>, String> {
        let sets = match self {
            Part::Indexed(reader) => level_sets_indexed(reader, scope),
            Part::Tail(scan) => level_sets_tail(scan, scope),
        };
        sets.map_err(|e| e.to_string())
    }

    /// The values of `field` counted under `set`, per slot of `grid`.
    fn field_counts(
        &self,
        field: &str,
        set: &sfst::PositionSet,
        grid: &Grid,
    ) -> Result<Counted, String> {
        match (self, grid) {
            (Part::Indexed(reader), Grid::Ranges { ranges, .. }) => reader
                .count_values(field, set, ranges)
                .map(Counted::File)
                .map_err(|e| e.to_string()),
            (Part::Tail(scan), Grid::Rows { len, slot_of, .. }) => {
                Ok(Counted::Tail(tail_counts(scan, field, set, *len, slot_of)))
            }
            _ => unreachable!("a part's grid is of its kind"),
        }
    }
}

/// The values of one field of one part, counted per slot of its grid.
enum Counted {
    File(sfst::FieldCounts),
    Tail(TailCounts),
}

/// What [`sfst::ValueCounts`] is for a tail. A tail can hold thousands of
/// values, each in a few slots, so only those slots are kept.
struct TailCounts {
    values: Vec<String>,
    /// (index in `values`, slot, records), in this order.
    counts: Vec<(usize, usize, u64)>,
    /// Per slot, the records that hold any value.
    with_field: Vec<u64>,
}

impl TailCounts {
    /// The counts of each value that has a record, by value.
    fn by_value(&self) -> impl Iterator<Item = (&str, &[(usize, usize, u64)])> {
        self.counts
            .chunk_by(|a, b| a.0 == b.0)
            .map(|run| (self.values[run[0].0].as_str(), run))
    }
}

/// [`sfst::IndexReader::count_values`] for a tail, by its rows: a tail is
/// always counted, whatever the number of values.
fn tail_counts(
    scan: &WalScan,
    field: &str,
    set: &sfst::PositionSet,
    len: usize,
    slot_of: &[Option<u32>],
) -> TailCounts {
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut values: Vec<String> = Vec::new();
    let mut value_of: HashMap<u32, usize> = HashMap::new();
    for &token in scan.tokens_of_field(field) {
        let value = scan.pair(token).1;
        let next = values.len();
        let v = *index.entry(value).or_insert_with(|| {
            values.push(value.to_string());
            next
        });
        value_of.insert(token, v);
    }

    let mut hits: Vec<(usize, usize)> = Vec::new();
    let mut with_field = vec![0u64; len];
    let mut seen: Vec<usize> = Vec::new();
    for position in set.to_vec() {
        let Some(slot) = slot_of[position as usize] else {
            continue;
        };
        let slot = slot as usize;
        // A record with a value twice counts once for it, as in a bitmap.
        seen.clear();
        for token in scan.tokens_of_row(position as usize) {
            if let Some(&v) = value_of.get(token)
                && !seen.contains(&v)
            {
                seen.push(v);
                hits.push((v, slot));
            }
        }
        if !seen.is_empty() {
            with_field[slot] += 1;
        }
    }

    hits.sort_unstable();
    let mut counts = Vec::new();
    for run in hits.chunk_by(|a, b| a == b) {
        let (v, slot) = run[0];
        counts.push((v, slot, run.len() as u64));
    }
    TailCounts {
        values,
        counts,
        with_field,
    }
}

/// The level sets of a part, computed on first use.
fn levels<'c>(
    cache: &'c mut Option<Vec<sfst::PositionSet>>,
    part: &Part<'_, '_>,
    found: &PartMatch,
) -> Result<&'c [sfst::PositionSet], String> {
    if cache.is_none() {
        *cache = Some(part.level_sets(found.scope())?);
    }
    Ok(cache.as_deref().expect("filled above"))
}

/// Count one part's matches into `acc`; `file` is the file's index. `found`
/// must be the part's matches over the window of `shared`'s plan, evaluated
/// over it or narrowed to it ([`PartMatch::narrow_indexed`],
/// [`PartMatch::narrow_tail`]): the values of a key and the files named as
/// uncounted are of every position of `found`, also one outside that window.
pub(super) fn count_part(
    acc: &mut Acc,
    file: usize,
    part: &Part<'_, '_>,
    found: &PartMatch,
    shared: &Shared,
) -> Result<(), String> {
    let matched = found.matched();
    let mut level_cache = None;
    let mut whole = None;

    if let Some(slots) = &shared.slots
        && !matched.is_empty()
    {
        let grid = part.grid(slots)?;
        let first = grid.first();
        let counts = grid.counts(&matched);
        add_slots(&mut acc.counts, first, &counts);
        match shared.by.as_deref() {
            None => {}
            Some(LEVEL) => {
                for (i, set) in levels(&mut level_cache, part, found)?.iter().enumerate() {
                    let mut set = set.clone();
                    set.and_assign(&matched);
                    if set.is_empty() {
                        continue;
                    }
                    let level_counts = grid.counts(&set);
                    match level_value_name(i) {
                        Some(name) => add_slots(
                            acc.series.entry(name.to_string()).or_default(),
                            first,
                            &level_counts,
                        ),
                        None => add_slots(&mut acc.null, first, &level_counts),
                    }
                }
            }
            Some(field) => match part.field_counts(field, &matched, &grid)? {
                Counted::File(sfst::FieldCounts::Counted(found_values)) => {
                    let n = grid.len();
                    for (v, value) in found_values.values.into_iter().enumerate() {
                        add_slots(
                            acc.series.entry(value).or_default(),
                            first,
                            &found_values.counts[v * n..(v + 1) * n],
                        );
                    }
                    add_without(&mut acc.null, first, &counts, &found_values.with_field);
                }
                Counted::Tail(found) => {
                    for (value, slots) in found.by_value() {
                        let series = acc.series.entry(value.to_string()).or_default();
                        for &(_, slot, count) in slots {
                            *series.entry(first + slot).or_insert(0) += count;
                        }
                    }
                    add_without(&mut acc.null, first, &counts, &found.with_field);
                }
                Counted::File(sfst::FieldCounts::Uncountable { .. }) => {
                    add_slots(&mut acc.uncounted, first, &counts);
                    acc.uncounted_files.insert(file);
                }
            },
        }
    }

    for (k, key) in shared.keys.iter().enumerate() {
        let scope = found.matched_without(key);
        let n = scope.len();
        if n == 0 {
            continue;
        }
        if key == LEVEL {
            let sets = levels(&mut level_cache, part, found)?;
            let values = &mut acc.values[k];
            values.matches += n;
            values.counted = true;
            for (i, set) in sets.iter().enumerate() {
                let mut set = set.clone();
                set.and_assign(&scope);
                let count = set.len();
                if count == 0 {
                    continue;
                }
                match level_value_name(i) {
                    Some(name) => *values.counts.entry(name.to_string()).or_insert(0) += count,
                    None => values.null += count,
                }
            }
            continue;
        }
        if whole.is_none() {
            whole = Some(part.whole(shared.plan.window_ns())?);
        }
        let grid = whole.as_ref().expect("filled above");
        let counted = part.field_counts(key, &scope, grid)?;
        let values = &mut acc.values[k];
        values.matches += n;
        match counted {
            Counted::File(sfst::FieldCounts::Counted(found_values)) => {
                values.counted = true;
                for (value, count) in found_values.values.into_iter().zip(found_values.counts) {
                    *values.counts.entry(value).or_insert(0) += count;
                }
                values.null += n - found_values.with_field[0];
            }
            Counted::Tail(found) => {
                values.counted = true;
                for (value, slots) in found.by_value() {
                    let count: u64 = slots.iter().map(|&(_, _, count)| count).sum();
                    *values.counts.entry(value.to_string()).or_insert(0) += count;
                }
                values.null += n - found.with_field[0];
            }
            Counted::File(sfst::FieldCounts::Uncountable { distinct }) => {
                values.uncounted_records += n;
                values.uncounted_files.insert(file);
                values.distinct_at_least = values.distinct_at_least.max(distinct);
            }
        }
    }
    Ok(())
}

/// Most first, then by value.
fn by_count_then_value(a: &(String, u64), b: &(String, u64)) -> std::cmp::Ordering {
    b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))
}

/// The texts an answer shows of `values`: each cut at
/// [`crate::suggest::DISPLAY_MAX_BYTES`], those sharing a text merged by
/// `merge`, with whether any of them was cut.
fn shown<T>(values: HashMap<String, T>, merge: impl Fn(&mut T, T)) -> HashMap<String, (T, bool)> {
    let mut out: HashMap<String, (T, bool)> = HashMap::with_capacity(values.len());
    for (value, counts) in values {
        let (text, cut) = crate::suggest::display_text(&value);
        match out.get_mut(text) {
            Some((into, was_cut)) => {
                merge(into, counts);
                *was_cut |= cut;
            }
            None => {
                out.insert(text.to_string(), (counts, cut));
            }
        }
    }
    out
}

/// The answer from what the workers counted.
pub(super) fn finish(acc: Acc, query: &StatsQuery, shared: &Shared) -> Stats {
    let timeline = shared.slots.as_ref().map(|slots| {
        let series = shown(acc.series, merge_slots);
        // The listed values: the most matches in this call, then by value.
        let mut totals: Vec<(String, u64)> = Vec::with_capacity(series.len());
        for (value, (per_slot, _)) in &series {
            totals.push((value.clone(), per_slot.values().sum()));
        }
        totals.sort_by(by_count_then_value);
        let cut = totals.len() > query.by_limit;
        let mut unlisted = PerSlot::new();
        for (value, _) in totals.iter().skip(query.by_limit) {
            merge_slots(&mut unlisted, series[value].0.clone());
        }
        totals.truncate(query.by_limit);

        let mut listed = Vec::with_capacity(totals.len() + 1);
        let mut cut_series = Vec::new();
        for (value, _) in &totals {
            if series[value].1 {
                cut_series.push(listed.len());
            }
            listed.push(Some(value.clone()));
        }
        let null_series = listed.len();
        if !acc.null.is_empty() {
            listed.push(None);
        }

        let mut buckets = Vec::new();
        for (&slot, &count) in &acc.counts {
            let (start, end) = slots.bounds(slot);
            let mut by = Vec::new();
            for (i, (value, _)) in totals.iter().enumerate() {
                if let Some(&c) = series[value].0.get(&slot) {
                    by.push((i, c));
                }
            }
            if let Some(&c) = acc.null.get(&slot) {
                by.push((null_series, c));
            }
            buckets.push(BucketCounts {
                start,
                end,
                count,
                by,
                uncounted: acc.uncounted.get(&slot).copied().unwrap_or(0),
                unlisted: unlisted.get(&slot).copied().unwrap_or(0),
            });
        }
        let uncounted = (!acc.uncounted_files.is_empty()).then(|| Uncounted {
            records: acc.uncounted.values().sum(),
            files: acc.uncounted_files.len() as u64,
        });
        TimelineCounts {
            series: listed,
            cut_series,
            buckets,
            cut,
            uncounted,
        }
    });

    let mut values = Vec::with_capacity(shared.keys.len());
    for (key, found) in shared.keys.iter().zip(acc.values) {
        let uncounted = Uncounted {
            records: found.uncounted_records,
            files: found.uncounted_files.len() as u64,
        };
        if !found.counted && !found.uncounted_files.is_empty() {
            values.push(KeyValues::NotCountable {
                key: key.clone(),
                distinct_at_least: found.distinct_at_least,
                uncounted,
            });
            continue;
        }
        let counts = shown(found.counts, |into, n| *into += n);
        let mut list: Vec<(String, u64)> = Vec::with_capacity(counts.len());
        for (value, (n, _)) in &counts {
            list.push((value.clone(), *n));
        }
        list.sort_by(by_count_then_value);
        let truncated = list.len() > query.values_limit;
        list.truncate(query.values_limit);
        let mut cut = Vec::new();
        for (i, (value, _)) in list.iter().enumerate() {
            if counts[value].1 {
                cut.push(i);
            }
        }
        values.push(KeyValues::Counted {
            key: key.clone(),
            matches: found.matches,
            null: found.null,
            values: list,
            cut,
            truncated,
            uncounted: (!found.uncounted_files.is_empty()).then_some(uncounted),
        });
    }

    let mut failed = acc.failed;
    failed.sort_by_key(|(i, _)| *i);
    let mut searched = acc.searched;
    searched.sort();
    Stats {
        timeline,
        values,
        failed,
        searched,
    }
}

#[cfg(test)]
mod tests;
