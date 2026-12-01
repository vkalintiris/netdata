//! One evaluation of one source: its statistics and its page candidates.
//!
//! An SFST is opened and read once (see [`open`](super::open)), its filter
//! compiled once, and the statistics and the page candidates read through
//! one [`sfst::DecodedChunks`]; then the reader, the decoded chunks and what
//! was read are dropped. A WAL tail is row-scanned once and the same scan
//! gives both. The open file (or the candidates' rows, kept from the scan)
//! leaves with the candidates, and the running page
//! ([`RunningPage`](super::page::RunningPage)) keeps it only while one of
//! the source's cursors is in the page.
//!
//! The page work is skipped where it cannot change the page:
//!
//! - a source with no match in the window: page candidates are matched
//!   positions in the window, so it has no cursor and no opposite match;
//! - a source wholly on the far side of the anchor: every match it has is
//!   on the opposite side, so it has no cursor and `has_opposite` is its
//!   matched count being non-zero (no timestamp is decoded for that);
//! - a source wholly beyond the running page's boundary (see
//!   [`beyond_boundary`]): every cursor it could have is farther from the
//!   anchor than `limit` cursors already held, and none is on the opposite
//!   side, so it can set neither a row nor a flag.
//!
//! The first two use the source's own statistics, so they skip work that
//! used to run: a decode error only that work would have hit no longer
//! happens. The far-side and boundary rules read the summary's whole-second
//! range and are conservative across the second-to-nanosecond gap.

use super::aggregate::{LogsShard, eligible_facet_fields};
use super::cursor::{Cursor, Part};
use super::engine::{LogSource, SfstCandidate, WalTail};
use super::open;
use super::page::{PageShard, RowSource, SourceKey, beyond_anchor, beyond_boundary};
use super::query::{Direction, LogsQuery};
use super::wal_scan::WalScan;

/// What a source's page work needs besides the query.
pub(super) struct PageWork<'a> {
    pub(super) anchor: Option<Cursor>,
    /// How many candidates a source contributes at most: `limit + 1`.
    pub(super) bound: usize,
    /// The running page's boundary at the moment the source's statistics
    /// are done (see [`RunningPage::boundary`](super::page::RunningPage::boundary)).
    pub(super) boundary: &'a dyn Fn() -> Option<Cursor>,
}

/// A source's evaluation: its statistics shard and, when it has any, its
/// page candidates.
pub(super) struct Evaluated {
    pub(super) shard: LogsShard,
    pub(super) page: Option<Candidates>,
}

impl Evaluated {
    fn empty() -> Evaluated {
        Evaluated {
            shard: LogsShard::default(),
            page: None,
        }
    }
}

/// One source's page candidates and what serves its rows, should one of
/// its cursors make the page.
pub(super) struct Candidates {
    pub(super) shard: PageShard,
    pub(super) key: SourceKey,
    pub(super) rows: RowSource,
}

/// Evaluate one source; with `page` also its page candidates. Every
/// failure is logged and degrades only the part it hits (see [`sfst`] and
/// [`tail`]).
pub(super) fn source(source: &LogSource, query: &LogsQuery, page: Option<&PageWork>) -> Evaluated {
    match source {
        LogSource::Sfst(candidate) => sfst(candidate, query, page),
        LogSource::Tail(wal_tail) => tail(wal_tail, query, page),
    }
}

/// Evaluate an SFST. A source that fails to open, read or parse contributes
/// nothing; a filter that fails to compile leaves the field table and no
/// counts or candidates; a failed matched count is 0, failed facets are
/// empty, a failed timeline is `None`, and a failure while computing page
/// candidates skips the candidates.
pub(super) fn sfst(
    candidate: &SfstCandidate,
    query: &LogsQuery,
    page: Option<&PageWork>,
) -> Evaluated {
    let Some(opened) = open::open(&candidate.source) else {
        return Evaluated::empty();
    };
    let contents = match opened.read() {
        Ok(contents) => contents,
        Err(e) => {
            tracing::warn!("sfsq: failed to read {}: {e}", candidate.source.describe());
            return Evaluated::empty();
        }
    };
    let reader = match sfst::IndexReader::open_bytes(contents.bytes()) {
        Ok(reader) => reader,
        Err(e) => {
            tracing::warn!("sfsq: failed to parse {}: {e}", candidate.source.describe());
            return Evaluated::empty();
        }
    };

    let grid = query.grid;
    // `matched`/`facets` clip to the window; the timeline needs the grid.
    let window = grid.range_ns();

    // The statistics and the page work read the timestamps and the mid-card
    // field chunks again and again; each decodes once and is freed when
    // this evaluation ends.
    let chunks = sfst::DecodedChunks::new();
    let file = reader.with_chunks(&chunks);

    // Resolve the filter to per-field bitmaps once; everything below
    // reuses it. A failure here means the filter can't be resolved against
    // this file, so the shard keeps its field table but no counts.
    let (stats, candidates) = match file.compile_filter(&query.filter, query.query()) {
        Err(e) => {
            tracing::warn!(
                "sfsq: compile filter failed for {}: {e}",
                candidate.source.describe()
            );
            ((0, Vec::new(), None), None)
        }
        Ok(filter) => {
            let matched = match file.matched_count(&filter, window.clone()) {
                Ok(count) => Some(count),
                Err(e) => {
                    tracing::warn!(
                        "sfsq: matched count failed for {}: {e}",
                        candidate.source.describe()
                    );
                    None
                }
            };

            // Facets: of the query's facet fields, keep only those usable
            // in *this* file — present and not high-card here (an unknown
            // field would make `facets()` error and cost the whole file; a
            // high-card one is dropped across files later, in the merge).
            let facet_fields = eligible_facet_fields(&query.facet_fields, reader.field_table());
            let facets = match file.facets(&facet_fields, &filter, window) {
                Ok(facets) => facets,
                Err(e) => {
                    tracing::warn!(
                        "sfsq: facets failed for {}: {e}",
                        candidate.source.describe()
                    );
                    Vec::new()
                }
            };

            // Histogram: a file lacking the field yields a dimensionless
            // timeline whose matching logs all land in `unset`; only a
            // high-card field errors, in which case the file contributes no
            // timeline.
            let timeline = match file.timeline(&query.histogram_field, &filter, grid) {
                Ok(timeline) => Some(timeline),
                Err(e) => {
                    tracing::warn!(
                        "sfsq: timeline failed for {}: {e}",
                        candidate.source.describe()
                    );
                    None
                }
            };

            let candidates = match page {
                Some(work) => sfst_candidates(file, &filter, candidate, matched, query, work),
                None => None,
            };
            ((matched.unwrap_or(0), facets, timeline), candidates)
        }
    };

    // The shard takes the reader's field table rather than a copy of it;
    // what was read is freed before the open file moves to the page.
    drop(chunks);
    let (matched, facets, timeline) = stats;
    let shard = LogsShard {
        matched,
        facets,
        timeline,
        fields: reader.into_field_table(),
    };
    drop(contents);

    Evaluated {
        shard,
        page: candidates.map(|shard| Candidates {
            shard,
            key: SourceKey {
                file_seq: candidate.file_seq,
                part: candidate.part,
            },
            rows: RowSource::Sfst(opened),
        }),
    }
}

/// An SFST's page candidates, or `None` when it contributes none (see the
/// module docs for the skip rules). `matched` is `None` when the matched
/// count failed: the rules that rest on it are not applied then, and the
/// candidates are computed as for any other source.
fn sfst_candidates(
    file: sfst::FileQuery<'_, '_, '_>,
    filter: &sfst::BitmapFilter,
    candidate: &SfstCandidate,
    matched: Option<u64>,
    query: &LogsQuery,
    work: &PageWork,
) -> Option<PageShard> {
    let summary = &candidate.summary;
    if let Some(matched) = matched {
        if matched == 0 {
            return None;
        }
        if let Some(anchor) = work.anchor
            && beyond_anchor(
                query.direction,
                anchor,
                summary.min_timestamp_s,
                summary.max_timestamp_s,
            )
        {
            return Some(PageShard {
                cursors: Vec::new(),
                has_opposite: true,
            });
        }
    }
    if let Some(boundary) = (work.boundary)()
        && beyond_boundary(
            query.direction,
            boundary,
            summary.min_timestamp_s,
            summary.max_timestamp_s,
        )
    {
        return None;
    }
    match PageShard::evaluate_compiled(
        file,
        filter,
        candidate.file_seq,
        candidate.part,
        query,
        work.anchor,
        Some(work.bound),
    ) {
        Ok(shard) => Some(shard),
        Err(e) => {
            tracing::warn!(
                "sfsq: page candidates failed for {}: {e}",
                candidate.source.describe()
            );
            None
        }
    }
}

/// Evaluate a WAL tail: one row scan gives its statistics and its page
/// candidates, and the rows of those candidates, kept from the scan, serve
/// the page if one makes it. A scan that fails contributes nothing; a
/// failure computing the candidates skips them. A tail has no summary to
/// place it in time, so only the no-match rule applies to it.
fn tail(tail: &WalTail, query: &LogsQuery, page: Option<&PageWork>) -> Evaluated {
    let scan = match WalScan::scan_flattened_range(&tail.path, tail.range) {
        Ok(scan) => scan,
        Err(e) => {
            tracing::warn!(
                "sfsq: WAL tail scan failed for {} [{}..{}]: {e}",
                tail.path.display(),
                tail.range.start(),
                tail.range.end()
            );
            return Evaluated::empty();
        }
    };
    let shard = scan.evaluate(query);

    let Some(work) = page else {
        return Evaluated { shard, page: None };
    };
    if shard.matched == 0 {
        return Evaluated { shard, page: None };
    }
    let candidates = match scan.page_shard(tail.file_seq, query, work.anchor, Some(work.bound)) {
        Ok(candidates) => candidates,
        Err(e) => {
            tracing::warn!(
                "sfsq: tail page candidates failed (file_seq={}): {e}",
                tail.file_seq
            );
            return Evaluated { shard, page: None };
        }
    };
    // The page can take only rows of these candidates: keep those and
    // drop the scan here, so a query does not hold whole tails while its
    // page fills. A candidate farther from the anchor than the running
    // page's boundary has `limit` nearer cursors already, and the boundary
    // only moves nearer, so it can never be a row of the page: its row is
    // not kept. The candidates themselves are all folded, as they may still
    // set the has-more flag.
    let boundary = (work.boundary)();
    let mut positions = Vec::with_capacity(candidates.cursors.len());
    for cursor in &candidates.cursors {
        let beyond = match (boundary, query.direction) {
            (None, _) => false,
            (Some(b), Direction::Backward) => *cursor < b,
            (Some(b), Direction::Forward) => *cursor > b,
        };
        // Closest to the anchor first: the rest are beyond too.
        if beyond {
            break;
        }
        positions.push(cursor.position);
    }
    let rows = scan.keep_rows(&positions);
    Evaluated {
        shard,
        page: Some(Candidates {
            shard: candidates,
            key: SourceKey {
                file_seq: tail.file_seq,
                part: Part::Tail,
            },
            rows: RowSource::Tail(rows),
        }),
    }
}
