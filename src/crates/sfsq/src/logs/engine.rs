//! Composition: the all-in-one local query.
//!
//! [`run`] ties the two steps together for the local case: it evaluates
//! each source once, folding its statistics (step 1, see
//! [`aggregate`](super::aggregate)) and its page candidates (step 2, see
//! [`page`](super::page)) into running accumulators as the source finishes,
//! then materializes the page and assembles a single [`LogsData`].
//!
//! A source's statistics and page candidates come from one open of one
//! mapping (`evaluate.rs`), so both see the same bytes; the mapping is
//! dropped when the evaluation ends unless the source owns a cursor of the
//! running page, and a source that owns page rows stays mapped until they
//! are materialized — an SFST unlinked by retention mid-query still serves
//! its rows. A source that fails to map is logged and contributes nothing
//! ([`mmap`](super::mmap)). What a query holds therefore does not grow with
//! its source count beyond the statistics accumulator and at most
//! `limit + 1` mappings.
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

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio_util::sync::CancellationToken;

use super::aggregate::StatsAcc;
use super::cursor::Part;
use super::evaluate::{self, PageWork};
use super::page::{RunningPage, evaluation_order};
use super::query::{Anchor, LogsQuery};
use super::result::LogsData;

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
/// materialized. The result does not depend on the order the sources are
/// evaluated in (see the `merge` and `page` modules).
///
/// Pure sync — no I/O scheduling, no locks, no geometry policy — but
/// since it reads and decompresses files the caller is expected to invoke
/// it off any async runtime thread.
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
/// evaluation completes; the caller advertises the total
/// (`sources.len()`) out of band. Callers that don't report pass a
/// fresh `Arc::new(AtomicUsize::new(0))`.
pub fn run(
    mut sources: Vec<LogSource>,
    query: LogsQuery,
    cancel: CancellationToken,
    progress: Arc<AtomicUsize>,
) -> LogsData {
    let grid = query.grid;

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

    let anchor = query.anchor.map(Anchor::to_cursor);
    // limit + 1: one extra candidate past the page so finalize can set the
    // has-more flags.
    let bound = query.limit.saturating_add(1);
    let mut stats = StatsAcc::default();
    let mut page = RunningPage::default();

    for index in evaluation_order(&sources, query.direction) {
        if cancel.is_cancelled() {
            break;
        }
        let evaluated = {
            let boundary = || page.boundary(query.limit);
            let work = PageWork {
                anchor,
                bound,
                boundary: &boundary,
            };
            evaluate::source(&sources[index], &query, Some(&work))
        };
        progress.fetch_add(1, Ordering::Relaxed);
        // The source's index, not its place in the evaluation order: the
        // field table's tier rule is defined over source order.
        stats.add(index, evaluated.shard);
        if let Some(candidates) = evaluated.page {
            page.add(candidates, query.direction, bound);
        }
    }

    let stats = stats.finish();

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
        .unwrap_or_else(|| sfst::Timeline::empty(grid));

    let page = page.finish(&query);

    LogsData {
        matched: stats.matched,
        facets: stats.facets,
        histogram_field: query.histogram_field,
        histogram,
        available_fields,
        columns,
        rows: page.rows,
        has_newer: page.has_newer,
        has_older: page.has_older,
    }
}

#[cfg(test)]
mod tests;
