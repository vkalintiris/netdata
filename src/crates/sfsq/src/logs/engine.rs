//! Composition: the all-in-one local query.
//!
//! [`run`] ties the two steps together for the local case: it evaluates
//! each source once, folding its statistics (step 1, see
//! [`aggregate`](super::aggregate)) and its page candidates (step 2, see
//! [`page`](super::page)) into running accumulators as the source finishes,
//! then materializes the page and assembles a single [`LogsData`].
//!
//! The sources are evaluated on the process-wide worker pool
//! ([`workers`](super::workers)), one source per worker at a time, taking
//! turns with the other running queries; the calling thread waits. The
//! workers of one query share a [`QueryJob`]: the next-source counter, the
//! running page behind its own lock (taken to read the page boundary and to
//! fold a source's page candidates), the progress counter and the
//! cancellation token. The statistics are not shared: each worker folds its
//! sources into its own accumulator of the query, and the accumulators are
//! merged once every source has finished, so folding a source never waits
//! for another worker's fold.
//!
//! A source's statistics and page candidates come from one open of one
//! mapping (`evaluate.rs`), so both see the same bytes; the mapping is
//! dropped when the evaluation ends unless the source owns a cursor of the
//! running page, and a source that owns page rows stays mapped until they
//! are materialized — an SFST unlinked by retention mid-query still serves
//! its rows. A source that fails to map is logged and contributes nothing
//! ([`mmap`](super::mmap)). What a query holds therefore does not grow with
//! its source count beyond the statistics accumulators (one per worker)
//! and at most `limit + 1` mappings.
//!
//! # Why the result does not depend on which worker finishes first
//!
//! - Counts, facet values and timeline buckets are sums, and the facet cap
//!   applies once, to the complete sums. Which worker folded which source
//!   changes only how the sums are grouped.
//! - The field table unions names, takes the max cardinality and ORs
//!   high-card; the one choice that depends on order, the tier of a field
//!   high-card nowhere, is the tier in the lowest *source index* that has
//!   it, not the first source to finish ([`StatsAcc`]).
//! - The running page keeps the `limit + 1` cursors nearest the anchor of
//!   all those folded and ORs `has_opposite`; a cursor dropped at one fold
//!   is beaten by that many nearer cursors the final merge also holds, so
//!   the final merge is the same for any fold order.
//! - The skip rules drop only page work that cannot change it: a source
//!   with no match has no candidate; a source wholly on the far side of the
//!   anchor has only an opposite match, reported from its matched count; a
//!   source wholly beyond the boundary has no cursor nearer than `limit`
//!   cursors already held and none on the opposite side, and the boundary,
//!   read at any moment, is never nearer the anchor than the final one.
//! - The retained mappings are exactly those of the sources owning a cursor
//!   in the merge, so the rows materialized are the same.
//!
//! Consumers: the ledger's logs Function handler (the agent's query
//! surface) and sfsq-cli discovery (offline scans). The traces engine has
//! its own parallel modules — this is the logs one.
//!
//! The caller supplies a fully-specified [`LogsQuery`] — including the
//! histogram [`grid`](LogsQuery::grid), whose span is the query window —
//! and preselects the sources whose time range overlaps it. The work is
//! synchronous and I/O-bound; [`run`]'s doc holds the thread-placement,
//! cancellation, and progress contract.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use tokio_util::sync::CancellationToken;

use super::aggregate::StatsAcc;
use super::cursor::{Cursor, Part};
use super::evaluate::{self, PageWork};
use super::page::{RunningPage, evaluation_order};
use super::query::{Anchor, LogsQuery};
use super::result::LogsData;
use super::workers::{Job, Pool, Taken, lock, panic_message};

// The bytes-provenance type is signal-neutral and shared with the traces
// engine; re-exported here so `sfsq::logs::Source` stays a valid path for
// existing consumers (otel-ledger, sfsq-cli).
pub use crate::source::Source;

/// A query candidate: an SFST whose time range overlaps the request
/// window — either a sealed on-disk file or an in-memory chunk indexed
/// from an active WAL's durable prefix. Owned, so the caller can release
/// any lock on the file source before the query does I/O.
///
/// `file_seq` and `part` together place this candidate's rows in the
/// pagination cursor's total order (see [`Cursor`](super::cursor::Cursor)).
pub struct SfstCandidate {
    /// The file's cheap summary ([`sfst::Summary`]) — time span, record
    /// count, opaque content metadata. Its `[min, max]` second range is
    /// what overlapped the request window to make this a candidate, and
    /// what step 2 uses to skip files past the page boundary.
    pub summary: sfst::Summary,
    /// Globally-unique sequence of the underlying file — the sealed
    /// SFST's own seq, or the active WAL's seq for an in-memory chunk
    /// (so all chunks of one WAL share it). The cursor's second key
    /// ([`Cursor::file_seq`](super::cursor::Cursor::file_seq)).
    pub file_seq: u64,
    /// Which indexed sub-source of `file_seq` this is — always a
    /// [`Part::Indexed`]: `Indexed(0)` for a sealed SFST, or
    /// `Indexed(chunk index)` for an in-memory chunk. The cursor's third
    /// key, breaking ties at equal `(timestamp_ns, file_seq)`. (An SFST
    /// candidate is never [`Part::Tail`]; that is the row-scanned
    /// [`WalTail`].)
    pub part: Part,
    /// Where the candidate's bytes come from — [`Source::File`] for a
    /// sealed index, [`Source::Memory`] for an in-memory WAL chunk.
    pub source: Source,
}

/// A signal-neutral [`file_registry::SelectedFile`] (the substrate's selection
/// result) becomes a sealed-SFST candidate at the engine boundary: always read
/// from its path, always the single indexed part (`Indexed(0)`). The active-WAL
/// in-memory chunk path builds `SfstCandidate` directly and is not covered here.
impl From<file_registry::SelectedFile> for SfstCandidate {
    fn from(f: file_registry::SelectedFile) -> Self {
        SfstCandidate {
            summary: f.summary,
            file_seq: f.id.seq,
            part: Part::Indexed(0),
            source: Source::File(f.path),
        }
    }
}

/// A byte range of an active WAL whose log records have not been indexed
/// into an SFST — the sub-chunk *tail*. Evaluated by a row scan
/// ([`WalScan`](super::WalScan)) rather than the SFST engine. Bounded (< one chunk) by
/// construction, so re-scanning it per query is affordable.
pub struct WalTail {
    /// The active WAL's sequence — the same globally-unique id the
    /// pagination cursor orders by as `file_seq`. The tail's rows sort
    /// under it with [`Part::Tail`](super::cursor::Part::Tail), after
    /// every chunk of the same `file_seq`.
    pub file_seq: u64,
    /// Path to the active WAL file to scan.
    pub path: PathBuf,
    /// The un-indexed byte range to scan — from the end of the last
    /// indexed chunk (or `HEADER_SIZE` if none) to the WAL's durable bound
    /// (`valid_up_to`). Both ends are frame boundaries; the half-open
    /// `[start, end)` rule means a torn trailing frame past the bound is
    /// never read. See [`wal::FrameRange`].
    pub range: wal::FrameRange,
}

/// A source of log rows for a query: an SFST — a sealed on-disk file or
/// an in-memory chunk of an active WAL, evaluated through the indexed
/// engine — or an active WAL's row-scanned [`tail`](WalTail). [`run`]
/// folds every source into the same merged result, so the caller passes
/// one mixed list rather than pre-bucketing by kind.
pub enum LogSource {
    /// An indexed source evaluated through the SFST engine. The name
    /// tracks the inner [`SfstCandidate`] type, not on-disk storage: the
    /// bytes are a sealed on-disk file *or* an in-memory chunk of an active
    /// WAL ([`Source`]) — both are queried as SFSTs.
    Sfst(SfstCandidate),
    /// An active WAL's un-indexed tail, evaluated by a row scan.
    Tail(WalTail),
}

/// Run the merged query over the query's log sources.
///
/// Evaluates each source once into its statistics and its page
/// candidates, folding both into running accumulators as it finishes,
/// then materializes the page and assembles the [`LogsData`]. The grid's
/// span is the window every count and the materialized page clip to.
///
/// Per-source errors (corrupt file, missing field, unreadable WAL tail,
/// etc.) are logged and that source (or the part of it the error hit) is
/// skipped — others still contribute. An empty source set (or one where
/// everything fails) yields an empty `LogsData` aligned to the grid (the
/// monoid identity) — and an empty set does no I/O at all: nothing is
/// mapped, scanned, or opened.
///
/// Statistics (matched, facets, histogram, field table) and the row
/// table both reflect **every** source — sealed SFSTs, in-memory chunks
/// of active WALs, and the WAL tails — interleaved under the unified
/// cursor order `(timestamp_ns, file_seq, part, position)`, where
/// `part` distinguishes the sub-sources of one active WAL that share a `seq`.
///
/// Statistics and page candidates of a source come from one open of one
/// mapping, and a source that owns page rows stays mapped until they are
/// materialized. The sources are evaluated on the process-wide worker
/// pool, several at once; the result does not depend on the order they
/// finish in (see the module docs).
///
/// A blocking call — the calling thread waits for the pool's workers and
/// then materializes the page — so the caller is expected to invoke it off
/// any async runtime thread. The pool is what limits how much query work
/// runs at once; callers need no admission limit of their own. A panic
/// while evaluating a source is caught and logged, and that source is
/// skipped like a failed one.
///
/// **Cancellation** is cooperative, polled before each source (a single
/// in-flight source still runs to completion). Once `cancel` fires, no
/// further source is evaluated and `run` returns whatever was assembled so
/// far. The caller racing the call against the token (the bridge's cancel
/// `select!`) discards that partial result — its only purpose is to stop
/// burning CPU/IO promptly. Callers that don't cancel pass
/// `CancellationToken::new()`.
///
/// **Progress**: `progress` is incremented by one as each source's
/// evaluation completes (or fails); the caller advertises the total
/// (`sources.len()`) out of band. Callers that don't report pass a
/// fresh `Arc::new(AtomicUsize::new(0))`.
pub fn run(
    sources: Vec<LogSource>,
    query: LogsQuery,
    cancel: CancellationToken,
    progress: Arc<AtomicUsize>,
) -> LogsData {
    run_on(Pool::shared(), sources, query, cancel, progress)
}

/// [`run`] on a given pool.
pub(super) fn run_on(
    pool: &Pool,
    mut sources: Vec<LogSource>,
    query: LogsQuery,
    cancel: CancellationToken,
    progress: Arc<AtomicUsize>,
) -> LogsData {
    // Each WAL must contribute at most one tail: tail cursors are routed by
    // `file_seq` alone, so a duplicate would double-count the statistics
    // and misroute rows at materialize. The caller guarantees uniqueness (a
    // WAL with an un-indexable chunk is refused whole rather than split
    // into per-range tails); a violation is dropped loudly here, at the
    // single entry.
    let mut tail_seqs = std::collections::HashSet::new();
    sources.retain(|source| match source {
        LogSource::Tail(tail) => {
            let first = tail_seqs.insert(tail.file_seq);
            if !first {
                tracing::warn!(
                    "sfsq: duplicate WAL tail for file_seq={}, skipping (one tail per WAL)",
                    tail.file_seq
                );
            }
            first
        }
        LogSource::Sfst(_) => true,
    });

    let order = evaluation_order(&sources, query.direction);
    let total = order.len();
    let job = Arc::new(QueryJob {
        anchor: query.anchor.map(Anchor::to_cursor),
        // limit + 1: one extra candidate past the page so finalize can set
        // the has-more flags.
        bound: query.limit.saturating_add(1),
        sources,
        order,
        query,
        cancel,
        progress,
        stats: partials(pool.threads()),
        page: Mutex::new(RunningPage::default()),
        counters: Mutex::new(Counters::default()),
        done: Condvar::new(),
    });

    if total > 0 {
        pool.submit(Arc::clone(&job) as Arc<dyn Job>);
        let mut counters = lock(&job.counters);
        while counters.finished < total {
            counters = job
                .done
                .wait(counters)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    // Every source has finished, so no worker touches the accumulators
    // again.
    let mut stats = StatsAcc::default();
    for partial in &job.stats {
        stats.merge(std::mem::take(&mut *lock(&partial.0)));
    }
    let stats = stats.finish();
    let query = &job.query;

    // `available_fields` is the merged table with high-card fields
    // dropped — the offerable facet / histogram set — while `columns`
    // keeps the full name set, all tiers. The high-card drop happens
    // here, once, at the root.
    let available_fields: sfst::FieldTable = stats
        .fields
        .iter()
        .filter(|field| !field.is_high_card())
        .cloned()
        .collect();
    let columns: Vec<String> = stats.fields.names().map(str::to_owned).collect();
    let histogram = stats
        .timeline
        .unwrap_or_else(|| sfst::Timeline::empty(query.grid));

    let page = std::mem::take(&mut *lock(&job.page)).finish(query);

    LogsData {
        matched: stats.matched,
        facets: stats.facets,
        histogram_field: query.histogram_field.clone(),
        histogram,
        available_fields,
        columns,
        rows: page.rows,
        has_newer: page.has_newer,
        has_older: page.has_older,
    }
}

/// One query's work on the pool: its sources, taken one at a time in
/// evaluation order, and the state its workers share.
struct QueryJob {
    sources: Vec<LogSource>,
    // Indexes into `sources`, in the order they are handed out.
    order: Vec<usize>,
    query: LogsQuery,
    anchor: Option<Cursor>,
    bound: usize,
    cancel: CancellationToken,
    progress: Arc<AtomicUsize>,
    // One statistics accumulator per worker of the pool, indexed by the
    // worker: only that worker folds into it while the query runs.
    stats: Vec<Partial>,
    // Shared, because the skip rules read its boundary.
    page: Mutex<RunningPage>,
    counters: Mutex<Counters>,
    // Signalled when the last source finishes.
    done: Condvar,
}

/// One worker's statistics accumulator of a query. The lock is only ever
/// taken by its worker, and by the calling thread once every source has
/// finished, so it is never contended; the alignment keeps the
/// accumulators of different workers off each other's cache lines.
#[derive(Default)]
#[repr(align(128))]
struct Partial(Mutex<StatsAcc>);

fn partials(workers: usize) -> Vec<Partial> {
    let mut partials = Vec::with_capacity(workers);
    for _ in 0..workers {
        partials.push(Partial::default());
    }
    partials
}

#[derive(Default)]
struct Counters {
    // The next position of `order` to hand out.
    next: usize,
    // Sources evaluated, failed, or never started because of cancellation.
    finished: usize,
}

impl Job for QueryJob {
    fn take(&self) -> Option<Taken> {
        let total = self.order.len();
        let mut counters = lock(&self.counters);
        // Cancellation is polled before each source: a cancelled query
        // hands out nothing more, and what it never started is finished.
        if self.cancel.is_cancelled() && counters.next < total {
            counters.finished += total - counters.next;
            counters.next = total;
            if counters.finished == total {
                self.done.notify_all();
            }
        }
        if counters.next == total {
            return None;
        }
        let unit = counters.next;
        counters.next += 1;
        Some(Taken {
            unit,
            more: counters.next < total,
        })
    }

    fn run(&self, unit: usize, worker: usize) {
        let index = self.order[unit];
        if !self.cancel.is_cancelled() {
            // A panic is this source's failure, not the query's or the
            // worker's: the source contributes what it folded before the
            // panic (nothing, unless the fold itself panicked), and the query
            // still finishes.
            let evaluated = catch_unwind(AssertUnwindSafe(|| self.evaluate(index, worker)));
            if let Err(payload) = evaluated {
                tracing::error!(
                    "sfsq: evaluating logs source {index} panicked ({}); skipping it",
                    panic_message(&*payload)
                );
            }
            self.progress.fetch_add(1, Ordering::Relaxed);
        }
        let mut counters = lock(&self.counters);
        counters.finished += 1;
        if counters.finished == self.order.len() {
            self.done.notify_all();
        }
    }
}

impl QueryJob {
    /// Evaluate source `index` without holding a lock, then fold its
    /// statistics into the accumulator of `worker` and its page candidates
    /// into the running page.
    fn evaluate(&self, index: usize, worker: usize) {
        let source = &self.sources[index];
        #[cfg(test)]
        if let LogSource::Sfst(candidate) = source
            && candidate.file_seq == PANICKING_FILE_SEQ
        {
            panic!("injected panic");
        }

        let boundary = || lock(&self.page).boundary(self.query.limit);
        let work = PageWork {
            anchor: self.anchor,
            bound: self.bound,
            boundary: &boundary,
        };
        let evaluated = evaluate::source(source, &self.query, Some(&work));

        // The source's index, not its place in the evaluation order: the
        // field table's tier rule is defined over source order.
        lock(&self.stats[worker].0).add(index, evaluated.shard);
        if let Some(candidates) = evaluated.page {
            lock(&self.page).add(candidates, self.query.direction, self.bound);
        }
    }
}

/// An SFST with this `file_seq` panics when evaluated (tests only).
#[cfg(test)]
pub(super) const PANICKING_FILE_SEQ: u64 = u64::MAX - 1;

#[cfg(test)]
mod tests;
