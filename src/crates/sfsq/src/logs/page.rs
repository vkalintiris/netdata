//! Step 2: row materialization (select-then-fetch).
//!
//! Returning a page of rows needs a global order over cursors
//! `(timestamp_ns, file_seq, part, position)` across files, so — unlike step 1 —
//! it isn't a plain fold. It decomposes into seams a cross-node fan-out
//! reuses:
//!
//! - [`PageShard::evaluate`] (map: one file -> its page candidates),
//! - [`PageShard::merge`] (reduce: combine candidate sets — associative),
//! - [`finalize_page`] (root: pick the page + the has-more flags),
//! - [`PageFetch`] (fetch: chosen cursors -> row bodies, one source at a
//!   time).
//!
//! Locally, [`run`](super::engine::run) computes each source's candidates
//! in the same evaluation as its statistics (`evaluate.rs`) and folds them
//! into a [`RunningPage`] as each source finishes; the running page keeps
//! the bounded merge, the page boundary the skip rules read, and the open
//! files of the sources that still own a cursor, then finalizes; `run`
//! materializes the page's sources on the worker pool. A distributed parent
//! would run `merge`/`finalize_page` on candidate sets received from
//! children and route each source's fetch back to the file's owning node by
//! `file_seq`. otel-ledger's logs adapter turns the has-more flags into the
//! wire's `before`/`after` (`src/crates/otel-ledger/src/ledger/rpc/logs/adapter.rs`).
//!
//! The page is the same whatever order the sources are folded in: the
//! merge keeps the `limit + 1` cursors nearest the anchor of all those
//! folded (a cursor dropped at one fold is beaten by that many nearer ones
//! the final merge also holds), `has_opposite` is an OR, and the skip
//! rules only drop sources that cannot change either (see `evaluate.rs`).

use std::collections::{HashMap, HashSet};

use super::cursor::{Cursor, NS_PER_S, Part};
use super::engine::LogSource;
use super::evaluate::Candidates;
use super::open::Opened;
use super::query::{Direction, LogsQuery};
use super::wal_scan::TailRows;

/// One file's (or one node's) page candidates: the window-matching
/// cursors on the requested side of the anchor, ordered closest-to-anchor
/// first, plus whether the file has any match on the *opposite* side
/// (which becomes the opposite direction's has-more flag).
///
/// [`PageShard::evaluate`] produces one per file; [`PageShard::merge`] folds
/// them. The candidate list may be bounded (callers pass roughly the page
/// size — all a fan-out needs to ship) or unbounded.
///
/// The merge needs only the order of the candidates (`C`), so what folds
/// them can carry more than the cursor: the running page carries the source
/// of each ([`Placed`]).
#[derive(Debug)]
pub struct PageShard<C = Cursor> {
    /// Candidate cursors, ordered closest-to-anchor first — the order
    /// [`merge`](PageShard::merge) and `finalize_page` take a prefix of.
    pub cursors: Vec<C>,
    /// Whether this shard has any match on the side of the anchor *away*
    /// from the page direction (the source of the opposite has-more flag).
    pub has_opposite: bool,
}

impl<C> Default for PageShard<C> {
    fn default() -> Self {
        PageShard {
            cursors: Vec::new(),
            has_opposite: false,
        }
    }
}

impl<C: Ord> PageShard<C> {
    /// Reduce: combine page-candidate shards into one.
    ///
    /// Pools the candidates, re-orders them closest-to-anchor first for
    /// `direction`, optionally keeps only the nearest `bound`, and ORs
    /// `has_opposite`. Associative, so a node can merge the files it owns
    /// and a parent can merge the node-shards the same way.
    pub fn merge(shards: Vec<Self>, direction: Direction, bound: Option<usize>) -> Self {
        let mut cursors: Vec<C> = Vec::new();
        let mut has_opposite = false;
        for shard in shards {
            cursors.extend(shard.cursors);
            has_opposite |= shard.has_opposite;
        }
        order_by_closeness(&mut cursors, direction);
        if let Some(bound) = bound {
            cursors.truncate(bound);
        }
        PageShard {
            cursors,
            has_opposite,
        }
    }

    /// Fold `other` into `self` in place — the incremental form of
    /// [`merge`](PageShard::merge) used to combine sources one at a time.
    /// Same per-step semantics as `merge(vec![take(self), other], …)`
    /// (re-order and re-bound after each fold), without the intermediate
    /// `Vec`.
    pub fn merge_into(&mut self, other: Self, direction: Direction, bound: Option<usize>) {
        self.cursors.extend(other.cursors);
        self.has_opposite |= other.has_opposite;
        order_by_closeness(&mut self.cursors, direction);
        if let Some(bound) = bound {
            self.cursors.truncate(bound);
        }
    }
}

impl PageShard {
    /// Map: evaluate one file's page candidates against the query.
    ///
    /// Intersects the filter with the window and splits the matches at
    /// `anchor` (exclusive), as [`Cursor`]s: the candidates
    /// are the matches on `query.direction`'s side, ordered closest-to-anchor
    /// first and optionally truncated to `bound`; `has_opposite` records
    /// whether any match falls on the other side. `anchor == None` starts at
    /// the edge — every match is a candidate and there is no opposite side.
    pub fn evaluate(
        file: sfst::FileQuery<'_, '_, '_>,
        seq: u64,
        part: Part,
        query: &LogsQuery,
        anchor: Option<Cursor>,
        bound: Option<usize>,
    ) -> Result<PageShard, sfst::Error> {
        let filter = file.compile_filter(&query.filter, query.query())?;
        Self::evaluate_compiled(file, &filter, seq, part, query, anchor, bound)
    }

    /// [`evaluate`](Self::evaluate) with the query's filter already
    /// compiled against this file, as the statistics of the same
    /// evaluation compiled it.
    pub(super) fn evaluate_compiled(
        file: sfst::FileQuery<'_, '_, '_>,
        filter: &sfst::BitmapFilter,
        seq: u64,
        part: Part,
        query: &LogsQuery,
        anchor: Option<Cursor>,
        bound: Option<usize>,
    ) -> Result<PageShard, sfst::Error> {
        let matched = file.matched_positions(filter, query.grid.range_ns())?;
        let timestamps = file.timestamps()?;

        // A matched position with no timestamp would mean the file's chunks
        // disagree (corrupt SFST); fail so the caller skips this source
        // rather than emitting a bogus epoch-0 cursor. Only the positions
        // read are checked: with a bound, those the anchor search probes and
        // the candidates kept.
        //
        // Defensive — unreachable today: `matched_positions` clamps the match
        // set to `[lo, hi)` with `hi <= timestamps.len()` (the window is
        // resolved against this same timestamps chunk via `range_positions`),
        // so every matched position is in range. Kept as a guard against a
        // future `matched_positions` that stops clamping.
        let cursor_at = |position: u32| {
            let timestamp_ns = timestamps.at(position).ok_or_else(|| {
                sfst::Error::CorruptIndex(format!(
                    "matched position {position} has no timestamp \
                     (file_seq={seq}, part={part:?})"
                ))
            })?;
            Ok(Cursor {
                timestamp_ns,
                file_seq: seq,
                part,
                position,
            })
        };

        Self::from_ascending_positions(&matched, cursor_at, query.direction, anchor, bound)
    }

    /// [`from_cursors`](Self::from_cursors) over the cursors of `matched`,
    /// building only those the result holds. `matched` must be ascending and
    /// `cursor_at` must map it to ascending cursors: within one SFST position
    /// order is cursor order (timestamps are chronological and `seq`/`part`
    /// are constant). The anchor is found by binary search over the
    /// positions with the predicate `from_cursors` partitions by, and only
    /// the `bound` matches nearest it on the page side become cursors, so
    /// the cost follows the page size rather than the file's matches.
    /// Without a bound every match is a candidate and all are built.
    fn from_ascending_positions(
        matched: &[u32],
        cursor_at: impl Fn(u32) -> Result<Cursor, sfst::Error>,
        direction: Direction,
        anchor: Option<Cursor>,
        bound: Option<usize>,
    ) -> Result<PageShard, sfst::Error> {
        let Some(bound) = bound else {
            let ascending = matched
                .iter()
                .map(|&position| cursor_at(position))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Self::from_cursors(ascending, direction, anchor, None));
        };

        // The page side as the index range `[lo, hi)` of `matched`, split as
        // in `from_cursors`: backward keeps `< anchor`, forward `> anchor`.
        let (lo, hi, has_opposite) = match (anchor, direction) {
            (None, _) => (0, matched.len(), false),
            (Some(a), Direction::Backward) => {
                let split = try_partition_point(matched, &cursor_at, |c| *c < a)?;
                (0, split, split < matched.len())
            }
            (Some(a), Direction::Forward) => {
                let split = try_partition_point(matched, &cursor_at, |c| *c <= a)?;
                (split, matched.len(), split > 0)
            }
        };

        // Closest to the anchor first: backward from the top of the range
        // down, forward from its bottom up.
        let kept = bound.min(hi - lo);
        let mut cursors = Vec::with_capacity(kept);
        match direction {
            Direction::Backward => {
                for &position in matched[hi - kept..hi].iter().rev() {
                    cursors.push(cursor_at(position)?);
                }
            }
            Direction::Forward => {
                for &position in &matched[lo..lo + kept] {
                    cursors.push(cursor_at(position)?);
                }
            }
        }

        Ok(PageShard {
            cursors,
            has_opposite,
        })
    }

    /// Build a shard from this source's cursors, already sorted ascending
    /// by [`Cursor`] order. Splits at `anchor` (exclusive), keeps the
    /// page side ordered closest-to-anchor first, and bounds it. Used by
    /// the WAL-tail row scan (whose cursors must be sorted first, since the
    /// tail isn't time-ordered) and by the SFST path without a bound; with
    /// a bound the SFST path computes the same shard without building every
    /// cursor (`from_ascending_positions`).
    pub fn from_cursors(
        mut ascending: Vec<Cursor>,
        direction: Direction,
        anchor: Option<Cursor>,
        bound: Option<usize>,
    ) -> PageShard {
        debug_assert!(
            ascending.is_sorted(),
            "from_cursors requires ascending-by-cursor input"
        );
        // Split at the anchor (exclusive). Backward's page side is `< anchor`
        // (opposite `>= anchor`); forward's is `> anchor` (opposite `<= anchor`).
        let (mut cursors, has_opposite) = match (anchor, direction) {
            (None, _) => (std::mem::take(&mut ascending), false),
            (Some(a), Direction::Backward) => {
                let split = ascending.partition_point(|c| *c < a);
                let has_opposite = split < ascending.len();
                ascending.truncate(split);
                (ascending, has_opposite)
            }
            (Some(a), Direction::Forward) => {
                let split = ascending.partition_point(|c| *c <= a);
                let has_opposite = split > 0;
                (ascending.split_off(split), has_opposite)
            }
        };

        order_by_closeness(&mut cursors, direction);
        if let Some(bound) = bound {
            cursors.truncate(bound);
        }

        PageShard {
            cursors,
            has_opposite,
        }
    }
}

/// `partition_point` over the cursors of `matched` with a cursor lookup that
/// can fail: the number of leading positions whose cursor satisfies `pred`,
/// which must hold for a prefix and fail for the rest.
fn try_partition_point(
    matched: &[u32],
    cursor_at: &impl Fn(u32) -> Result<Cursor, sfst::Error>,
    pred: impl Fn(&Cursor) -> bool,
) -> Result<usize, sfst::Error> {
    let (mut lo, mut hi) = (0, matched.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if pred(&cursor_at(matched[mid])?) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

/// Order cursors closest-to-anchor first for `direction`: backward walks
/// toward older rows, so the largest (newest) cursors come first;
/// forward walks toward newer rows, so the smallest (oldest) come first.
fn order_by_closeness<C: Ord>(cursors: &mut [C], direction: Direction) {
    match direction {
        Direction::Backward => cursors.sort_unstable_by(|a, b| b.cmp(a)),
        Direction::Forward => cursors.sort_unstable(),
    }
}

/// The chosen page: cursors newest-first, plus the has-more flags a
/// consumer uses to gate infinite scroll in each direction.
struct SelectedPage<C> {
    /// Cursors newest-first (`cursors[0]` is the newest).
    cursors: Vec<C>,
    /// A newer row exists beyond the page (consumer "scroll up").
    has_newer: bool,
    /// An older row exists beyond the page (consumer "scroll down").
    has_older: bool,
}

/// Root: pick the page from the merged candidates.
///
/// The nearest `limit` cursors form the page; one more candidate beyond
/// them means there are more rows in `direction`, and `merged.has_opposite`
/// means more on the other side. The page is returned newest-first
/// regardless of direction.
fn finalize_page<C>(merged: PageShard<C>, direction: Direction, limit: usize) -> SelectedPage<C> {
    let has_more_in_direction = merged.cursors.len() > limit;
    let mut cursors = merged.cursors;
    cursors.truncate(limit);
    // `cursors` is closest-to-anchor first: backward (toward older) is
    // already newest-first; forward (toward newer) is oldest-first, so
    // reverse it to present newest-first like the other direction.
    if direction == Direction::Forward {
        cursors.reverse();
    }
    let (has_newer, has_older) = match direction {
        Direction::Backward => (merged.has_opposite, has_more_in_direction),
        Direction::Forward => (has_more_in_direction, merged.has_opposite),
    };
    SelectedPage {
        cursors,
        has_newer,
        has_older,
    }
}

/// A candidate cursor and the source it is of, by the source's index in the
/// query. The cursor cannot tell the source: files of different process
/// instances can share a `file_seq` and both be sealed (a machine that lost
/// its data directory numbers its files from 1 again, and remote storage
/// still has the earlier ones). The index also orders equal cursors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Placed {
    cursor: Cursor,
    source: usize,
}

/// What serves the rows of a source that owns a cursor in the running
/// page: an open SFST (read again at materialize) or the rows of a tail's
/// page candidates, kept from its scan.
pub(super) enum RowSource {
    Sfst(Opened),
    Tail(TailRows),
}

/// Fetch: the chosen cursors, grouped by their owning source, and what
/// serves each source's rows. Each source is one unit of work,
/// materialized on its own ([`materialize`](Self::materialize): one read of
/// the source for all its cursors), so the sources can be read at once;
/// [`assemble`](Self::assemble) puts the rows back in the page's
/// newest-first order. Locally the sources are the retained open files,
/// each read again here (at most `limit` of them); a cross-node fetch would
/// route each source's cursors to its owning node.
pub(super) struct PageFetch {
    has_newer: bool,
    has_older: bool,
    // The page's rows, newest first: the position in `sources` of the source
    // of each. Within a source, its cursors are in this order too.
    order: Vec<usize>,
    // In the order of their first cursor in the page.
    sources: Vec<SourceRows>,
}

/// One source's cursors of the page, in page order, and what serves their
/// rows.
struct SourceRows {
    cursors: Vec<Cursor>,
    rows: RowSource,
}

impl PageFetch {
    /// The number of sources the page's rows come from.
    pub(super) fn sources(&self) -> usize {
        self.sources.len()
    }

    /// The `file_seq` of source `unit` (tests only).
    #[cfg(test)]
    pub(super) fn file_seq(&self, unit: usize) -> u64 {
        self.sources[unit].cursors[0].file_seq
    }

    /// The rows of source `unit`'s cursors, in their order.
    pub(super) fn materialize(
        &self,
        unit: usize,
    ) -> Result<Vec<sfst::MaterializedRow>, sfst::Error> {
        let source = &self.sources[unit];
        match &source.rows {
            RowSource::Tail(rows) => {
                let mut positions = Vec::with_capacity(source.cursors.len());
                for cursor in &source.cursors {
                    positions.push(cursor.position);
                }
                Ok(rows.materialize_rows(&positions))
            }
            RowSource::Sfst(opened) => materialize_sfst(opened, &source.cursors),
        }
    }

    /// The page from every source's rows, `rows[unit]` being what
    /// [`materialize`](Self::materialize) returned for `unit`.
    pub(super) fn assemble(&self, rows: Vec<Vec<sfst::MaterializedRow>>) -> Page {
        let mut sources = Vec::with_capacity(rows.len());
        for (source, rows) in self.sources.iter().zip(rows) {
            sources.push(source.cursors.iter().copied().zip(rows));
        }
        let mut page = Vec::with_capacity(self.order.len());
        for &unit in &self.order {
            page.extend(sources[unit].next());
        }
        Page {
            rows: page,
            has_newer: self.has_newer,
            has_older: self.has_older,
        }
    }
}

/// Read a retained SFST again and materialize the rows of `cursors`. Each
/// cursor's timestamp was read from this file's timestamps when the
/// cursor was made, so the file's timestamps are not decoded again.
fn materialize_sfst(
    opened: &Opened,
    cursors: &[Cursor],
) -> Result<Vec<sfst::MaterializedRow>, sfst::Error> {
    let contents = opened.read()?;
    let reader = sfst::IndexReader::open_bytes(contents.bytes())?;
    let mut rows = Vec::with_capacity(cursors.len());
    for cursor in cursors {
        rows.push((cursor.position, cursor.timestamp_ns));
    }
    reader.materialize_rows_at(&rows)
}

/// A materialized page: rows newest-first plus the has-more flags.
#[derive(Default)]
pub(super) struct Page {
    pub(super) rows: Vec<(Cursor, sfst::MaterializedRow)>,
    pub(super) has_newer: bool,
    pub(super) has_older: bool,
}

/// The page as sources fold into it: the bounded merge of their
/// candidates, and the row sources of exactly those sources that own a
/// cursor in it.
///
/// Holding a source's open file until its rows are materialized keeps an
/// SFST unlinked by retention mid-query readable; dropping it as soon as
/// its last cursor is pushed out of the merge keeps at most `limit + 1`
/// files open, however many sources the query has. A tail's kept rows are
/// dropped by the same rule.
#[derive(Default)]
pub(super) struct RunningPage {
    merged: PageShard<Placed>,
    // By the source's index in the query.
    retained: HashMap<usize, RowSource>,
}

impl RunningPage {
    /// The farthest-from-anchor cursor of the page so far — the `limit`-th
    /// nearest — once the merge holds more than `limit` cursors; `None`
    /// before that, or when `limit` is 0. A source wholly beyond it can't
    /// contribute (see [`beyond_boundary`]). It only moves toward the
    /// anchor as sources fold in, so a boundary read at any moment is never
    /// nearer the anchor than the final one.
    pub(super) fn boundary(&self, limit: usize) -> Option<Cursor> {
        if limit > 0 && self.merged.cursors.len() > limit {
            Some(self.merged.cursors[limit - 1].cursor)
        } else {
            None
        }
    }

    /// Fold the candidates of the query's source `source`, keep its row source if one of its
    /// cursors made the merge, and drop the row sources of every source
    /// left with none.
    pub(super) fn add(
        &mut self,
        source: usize,
        candidates: Candidates,
        direction: Direction,
        bound: usize,
    ) {
        let Candidates { shard, rows } = candidates;
        let mut placed = Vec::with_capacity(shard.cursors.len());
        for cursor in shard.cursors {
            placed.push(Placed { cursor, source });
        }
        let shard = PageShard {
            cursors: placed,
            has_opposite: shard.has_opposite,
        };
        self.merged.merge_into(shard, direction, Some(bound));
        let owners: HashSet<usize> = self.merged.cursors.iter().map(|p| p.source).collect();
        self.retained.insert(source, rows);
        self.retained.retain(|source, _| owners.contains(source));
    }

    /// Finalize the merge into a page and group its cursors by source for
    /// the fetch. The row sources of sources with no cursor in the page
    /// (the one past it, which only sets a has-more flag) are dropped here.
    pub(super) fn fetch(self, query: &LogsQuery) -> PageFetch {
        let selected = finalize_page(self.merged, query.direction, query.limit);
        let mut retained = self.retained;
        let mut unit_of: HashMap<usize, usize> = HashMap::new();
        let mut sources: Vec<SourceRows> = Vec::new();
        let mut order = Vec::with_capacity(selected.cursors.len());
        for Placed { cursor, source } in selected.cursors {
            let unit = match unit_of.get(&source) {
                Some(&unit) => unit,
                None => {
                    // Every page cursor's source is retained (`add`).
                    let Some(rows) = retained.remove(&source) else {
                        debug_assert!(false, "page cursor without a retained source: {source}");
                        continue;
                    };
                    unit_of.insert(source, sources.len());
                    sources.push(SourceRows {
                        cursors: Vec::new(),
                        rows,
                    });
                    sources.len() - 1
                }
            };
            sources[unit].cursors.push(cursor);
            order.push(unit);
        }
        PageFetch {
            has_newer: selected.has_newer,
            has_older: selected.has_older,
            order,
            sources,
        }
    }
}

/// The order a query evaluates its sources in, as indexes into `sources`:
/// the WAL tails first (they usually hold the cursors nearest the
/// anchor), then the SFSTs nearest the page's starting edge first
/// (backward: newest `max` first; forward: oldest `min` first; ties keep
/// source order). Folding near sources first tightens the page boundary
/// early, so later sources skip their page work; the result does not
/// depend on this order.
pub(super) fn evaluation_order(sources: &[LogSource], direction: Direction) -> Vec<usize> {
    let mut tails = Vec::new();
    let mut sfsts = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        match source {
            LogSource::Tail(_) => tails.push(index),
            LogSource::Sfst(candidate) => sfsts.push((index, &candidate.summary)),
        }
    }
    match direction {
        Direction::Backward => {
            sfsts.sort_by_key(|(_, summary)| std::cmp::Reverse(summary.max_timestamp_s));
        }
        Direction::Forward => sfsts.sort_by_key(|(_, summary)| summary.min_timestamp_s),
    }
    let mut order = tails;
    for (index, _) in sfsts {
        order.push(index);
    }
    order
}

/// Whether a candidate with second-granular range `[min_ts_s, max_ts_s]`
/// lies entirely beyond the page boundary — so it cannot contribute a
/// cursor nearer the anchor. `boundary` is the page's farthest-from-anchor
/// cursor (the L-th, [`RunningPage::boundary`]).
///
/// Conservative across the second→nanosecond gap: a file is skipped only
/// when its *entire* second-range is past the boundary, so a file that
/// could still hold a contributing cursor is never skipped.
pub(super) fn beyond_boundary(
    direction: Direction,
    boundary: Cursor,
    min_ts_s: u32,
    max_ts_s: u32,
) -> bool {
    match direction {
        // Backward: the file's newest possible cursor is `< (max_ts_s + 1)·s`.
        // If that's at or below the boundary, no cursor can sit nearer the
        // anchor (a larger cursor) than the boundary.
        Direction::Backward => (i64::from(max_ts_s) + 1) * NS_PER_S <= boundary.timestamp_ns,
        // Forward: the file's oldest possible cursor is `>= min_ts_s·s`. If
        // that's beyond the boundary, no cursor can sit nearer the anchor (a
        // smaller cursor) than the boundary.
        Direction::Forward => i64::from(min_ts_s) * NS_PER_S > boundary.timestamp_ns,
    }
}

/// Whether a candidate with second-granular range `[min_ts_s, max_ts_s]`
/// lies entirely on the far side of the anchor: every cursor it could hold
/// is on the side away from the page direction, so it has no candidate and
/// any match it has is an opposite-side match.
///
/// Conservative across the second→nanosecond gap like [`beyond_boundary`].
pub(super) fn beyond_anchor(
    direction: Direction,
    anchor: Cursor,
    min_ts_s: u32,
    max_ts_s: u32,
) -> bool {
    match direction {
        // Backward's far side is `>= anchor`. The file's oldest possible
        // cursor is `>= min_ts_s·s`; strictly past the anchor's instant, it
        // is above the anchor whatever the anchor's tie-break keys.
        Direction::Backward => i64::from(min_ts_s) * NS_PER_S > anchor.timestamp_ns,
        // Forward's far side is `<= anchor`. The file's newest possible
        // cursor is `< (max_ts_s + 1)·s`; at or below the anchor's instant,
        // it is below the anchor whatever the anchor's tie-break keys.
        Direction::Forward => (i64::from(max_ts_s) + 1) * NS_PER_S <= anchor.timestamp_ns,
    }
}

#[cfg(test)]
mod tests;
