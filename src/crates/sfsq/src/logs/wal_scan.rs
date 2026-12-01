//! Query-time row scan over a WAL file — the second evaluator.
//!
//! [`WalScan`] answers a [`LogsQuery`] over WAL-resident data without
//! indexing it: it decodes the file's ng-flatten frames into rows
//! once ([`scan_flattened`](WalScan::scan_flattened)) and computes the
//! statistics with plain per-row loops ([`evaluate`](WalScan::evaluate)).
//! It exists for data the indexer hasn't reached yet — the sub-chunk
//! *tail* of an active WAL file, bounded to less than one chunk by
//! construction, which is what makes re-scanning it per query affordable.
//!
//! Consumers: [`run`](super::run) scans a `LogSource::Tail` once with
//! [`scan_flattened_range`](WalScan::scan_flattened_range), takes its
//! statistics with [`evaluate`](WalScan::evaluate) and its page candidates
//! with [`page_shard`](WalScan::page_shard) from that scan, and keeps only
//! the rows of those candidates ([`keep_rows`](WalScan::keep_rows)) while
//! one of its cursors is in the page. The whole-file
//! [`scan_flattened`](WalScan::scan_flattened) is the equivalence
//! harness's entry point (tests/ng_wal_equivalence.rs).
//!
//! # Semantic equality with the SFST engine
//!
//! This is a deliberate second implementation of the query semantics,
//! and it must agree with [`LogsShard::evaluate`] over an SFST
//! indexed from the same frames — the shared guarantees:
//!
//! - the *rows* are identical by construction: the tail and the sealed
//!   `ng-index` indexing render every row from the **same** ng-flatten
//!   frame through the **same** `ng_flatten::build_kv` renderer,
//!   timestamped by the **same** stored `Record.ts`;
//! - filter patterns anchor identically: both compile through
//!   `sfst::compile_pattern` / `sfst::compile_query`;
//! - field tables classify identically: same distinct-pair cardinality
//!   rule, same `sfst::DEFAULT_CARDINALITY_THRESHOLD`.
//!
//! What this module re-implements — and what the equivalence tests must
//! hold against the SFST engine — is the *evaluation*: OR-within-field /
//! AND-across-fields matching, the own-selection exclusion for facets
//! (the histogram applies the full filter, own selection included),
//! per-row value dedup (a row carrying one pair twice counts once; a row
//! carrying two values of a field counts in both), the histogram's exact
//! `unset`, and lexicographic value ordering.
//!
//! [`LogsShard::evaluate`]: super::aggregate::LogsShard::evaluate

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::path::Path;

use rustc_hash::{FxBuildHasher, FxHashMap};

use sfst::{FacetResult, FieldEntry, FieldTable, FieldTier, Grid, Matcher, Timeline};

use super::aggregate::{LogsShard, eligible_facet_fields};
use super::cursor::{Cursor, Part};
use super::page::PageShard;
use super::query::LogsQuery;

/// A failure decoding a *flattened-frame* (ng-flatten) WAL during
/// [`WalScan::scan_flattened`]. ng-flatten frames are bincode
/// `FlattenedLogRequest` payloads. Scanning is all-or-nothing — a torn or
/// corrupt frame fails the scan rather than silently truncating the row
/// set (the caller decides whether to degrade, mirroring the per-file
/// policy in [`run`](super::run)).
#[derive(Debug, thiserror::Error)]
pub enum FlattenedScanError {
    /// The WAL container could not be read (open or frame iteration).
    /// Transparent: the display comes from the source error, and chaining
    /// it as well would print it twice in anyhow chains.
    #[error(transparent)]
    Wal(#[from] wal::Error),
    /// The WAL header names a frame codec other than the ng-flatten logs
    /// format this scan implements — refuse before decoding any frame.
    #[error(
        "WAL payload format {found} is not the expected {expected}; \
         refusing to decode frames written by a different codec"
    )]
    PayloadFormat { found: u16, expected: u16 },
    /// A frame's bincode `FlattenedLogRequest` payload failed to decode.
    #[error("frame {frame}: flattened-frame decode failed: {msg}")]
    Decode { frame: u64, msg: String },
}

/// One distinct `key=value` pair seen during the scan.
struct Pair {
    /// The full `key=value` string, exactly as interned by the indexer.
    kv: String,
    /// Byte offset of the `=` separator: field is `kv[..eq]`, value is
    /// `kv[eq + 1..]` (empty when `eq == kv.len()`). First-`=` split —
    /// the indexer interner's rule too. The no-separator case cannot
    /// arise (`ng_flatten::build_kv` always emits one) but is handled
    /// defensively.
    eq: usize,
}

impl Pair {
    fn field(&self) -> &str {
        &self.kv[..self.eq]
    }

    fn value(&self) -> &str {
        if self.eq < self.kv.len() {
            &self.kv[self.eq + 1..]
        } else {
            ""
        }
    }
}

/// One decoded log row: timestamp plus its pair tokens in stream order
/// (duplicates preserved, exactly as the indexer stores them). The tokens
/// are `tokens[start..end]` of the scan's one token buffer.
struct Row {
    ts_ns: i64,
    start: u32,
    end: u32,
}

/// The decoded rows of one WAL file, ready to evaluate queries against.
///
/// Build once with [`scan_flattened`](Self::scan_flattened) or
/// [`scan_flattened_range`](Self::scan_flattened_range), then evaluate any
/// number of queries: [`evaluate`](Self::evaluate) for statistics,
/// [`page_shard`](Self::page_shard) +
/// [`materialize_rows`](Self::materialize_rows) for pagination. Each
/// distinct pair is deduplicated by full string and assigned a dense
/// `u32` token, so per-row storage and all evaluation loops work on
/// small integers.
pub struct WalScan {
    pairs: Vec<Pair>,
    /// Full `key=value` string → token. Retained for exact-matcher
    /// resolution at evaluation time.
    dedup: PairIndex,
    /// Every row's tokens, back to back; a [`Row`] holds its range.
    tokens: Vec<u32>,
    rows: Vec<Row>,
    /// Field name → tokens of its distinct values. Insertion order is
    /// scan order; evaluation sorts where ordering matters.
    field_tokens: FxHashMap<String, Vec<u32>>,
    /// The field table, built with the same cardinality rule the
    /// indexer applies (distinct pairs per field vs. the threshold).
    fields: FieldTable,
    /// Each row's per-row columns, parallel to `rows`, when the scan was
    /// asked to keep them ([`scan_flattened_range_with_ids`](Self::scan_flattened_range_with_ids)).
    columns: Option<Vec<RowColumns>>,
}

/// The per-row columns of one tail row, as the frame stores them: what a
/// sealed file keeps in `TRCE`, `SPAN`, `OBTS` and `FLAG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowColumns {
    pub trace_id: sfst::TraceId,
    pub span_id: sfst::SpanId,
    /// The raw `observed_time_unix_nano`, 0 when the sender left it unset.
    pub observed_ns: i64,
    pub flags: u32,
}

impl WalScan {
    /// Decode every frame of a *flattened-frame* WAL (ng-flatten payloads, as
    /// written by the production logs ingestor / `ng-ingest`) into rows.
    ///
    /// Reads the whole file. To scan only the durable, not-yet-indexed tail of
    /// an active file, use [`scan_flattened_range`](Self::scan_flattened_range).
    ///
    /// Renders each typed entry to its canonical `key=value` via
    /// `ng_flatten::build_kv` and uses `Record.ts` as the row timestamp,
    /// mirroring `ng-index`'s indexing (`index_logs_dir`) exactly — same
    /// resource→scope→record token assembly, same per-occurrence rendering —
    /// so a scan and an SFST indexed from the same frames agree by
    /// construction.
    pub fn scan_flattened(path: &Path) -> Result<WalScan, FlattenedScanError> {
        Self::drain_flattened(wal::Reader::open(path)?, false)
    }

    /// Range counterpart of [`scan_flattened`](Self::scan_flattened):
    /// decodes only `[start, end)`. Production queries pass the active-WAL
    /// tail — the end of the last indexed chunk to the durable bound, both
    /// frame-aligned (see `wal::FrameRange` / `wal::Reader::open_range`
    /// and `wal::prefix::tail_start`). An empty range yields a zero-row
    /// scan.
    pub fn scan_flattened_range(
        path: &Path,
        range: wal::FrameRange,
    ) -> Result<WalScan, FlattenedScanError> {
        Self::drain_flattened(wal::Reader::open_range(path, range)?, false)
    }

    /// [`scan_flattened_range`](Self::scan_flattened_range) that also keeps
    /// each row's per-row columns: the trace and span id, which the logs
    /// filter plan reads ([`row_ids`](Self::row_ids)), and the observed time
    /// and flags a returned row carries ([`row_columns`](Self::row_columns)).
    pub fn scan_flattened_range_with_ids(
        path: &Path,
        range: wal::FrameRange,
    ) -> Result<WalScan, FlattenedScanError> {
        Self::drain_flattened(wal::Reader::open_range(path, range)?, true)
    }

    /// [`scan_flattened_range`](Self::scan_flattened_range) over a file
    /// already open (read from its start, whatever its cursor), keeping the
    /// per-row columns when `keep_ids`: the scan of a tail whose file was
    /// opened while it was still registered, which an unlink cannot fail.
    pub fn scan_flattened_range_file(
        file: std::fs::File,
        range: wal::FrameRange,
        keep_ids: bool,
    ) -> Result<WalScan, FlattenedScanError> {
        Self::drain_flattened(wal::Reader::open_range_file(file, range)?, keep_ids)
    }

    /// Drive the shared [`ScanSink`] from a flattened-frame WAL reader.
    /// Mirrors `ng_index::index_logs_dir`'s row construction — per record, the
    /// resource ++ scope ++ record token assembly with `Record.ts` as the
    /// timestamp — so the rows fed here are the rows the sealed builder
    /// indexes.
    fn drain_flattened(
        mut reader: wal::Reader,
        keep_ids: bool,
    ) -> Result<WalScan, FlattenedScanError> {
        let found = reader.header().payload_format;
        if found != ng_flatten::LOG_FRAME_PAYLOAD_FORMAT {
            return Err(FlattenedScanError::PayloadFormat {
                found,
                expected: ng_flatten::LOG_FRAME_PAYLOAD_FORMAT,
            });
        }
        let mut sink = ScanSink::default();
        if keep_ids {
            sink.columns = Some(Vec::new());
        }
        let mut kv = String::new();
        let mut resource_tokens: Vec<u32> = Vec::new();
        let mut scope_tokens: Vec<u32> = Vec::new();
        let mut frame_no = 0u64;
        while let Some(frame) = reader.next_frame()? {
            frame_no += 1;
            let flattened = ng_flatten::decode_log_frame(frame.data).map_err(|e| {
                FlattenedScanError::Decode {
                    frame: frame_no,
                    msg: e.to_string(),
                }
            })?;
            let tree = &flattened.tree;
            // Resolve each node's path once per frame (records reuse the nodes).
            let paths: Vec<String> = (0..tree.len() as ng_flatten::NodeId)
                .map(|id| tree.path(id))
                .collect();

            // Interned in stream order (resource, scope, then each record),
            // which is what numbers the tokens in first-seen order.
            for rg in &flattened.resources {
                resource_tokens.clear();
                intern_flattened(
                    &mut sink,
                    &rg.resource,
                    &paths,
                    &mut kv,
                    &mut resource_tokens,
                );
                for sg in &rg.scopes {
                    scope_tokens.clear();
                    intern_flattened(&mut sink, &sg.scope, &paths, &mut kv, &mut scope_tokens);
                    for record in &sg.records {
                        let start = sink.tokens.len();
                        sink.tokens.extend_from_slice(&resource_tokens);
                        sink.tokens.extend_from_slice(&scope_tokens);
                        for e in &record.entries {
                            ng_flatten::build_kv(&paths[e.node as usize], &e.value, &mut kv);
                            let t = sink.intern(&kv);
                            sink.tokens.push(t);
                        }
                        // `ts` was normalized at ingest (time → observed →
                        // clock); a concrete value here, used as-is.
                        sink.end_row(record.ts, start);
                        if let Some(columns) = sink.columns.as_mut() {
                            columns.push(RowColumns {
                                trace_id: sfst::TraceId::from(*record.trace_id.as_bytes()),
                                span_id: sfst::SpanId::from(*record.span_id.as_bytes()),
                                observed_ns: record.observed_ts,
                                flags: record.flags,
                            });
                        }
                    }
                }
            }
        }
        Ok(sink.finish())
    }

    /// Number of decoded log rows.
    pub fn num_rows(&self) -> usize {
        self.rows.len()
    }

    /// The rows' timestamps by insertion index, which is arrival order: what
    /// a record's identity ranks the rows of one time by
    /// ([`PartTimes::Tail`](super::PartTimes::Tail)).
    pub fn timestamps(&self) -> Vec<i64> {
        let mut timestamps = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            timestamps.push(row.ts_ns);
        }
        timestamps
    }

    fn row_tokens(&self, row: &Row) -> &[u32] {
        &self.tokens[row.start as usize..row.end as usize]
    }

    /// The fields of the scanned rows with their tiers, by the cardinality
    /// rule the indexer applies: what an indexed file's field table would
    /// say of the same rows.
    pub fn field_table(&self) -> &FieldTable {
        &self.fields
    }

    /// The distinct values of `field` in the scanned rows, in scan order;
    /// `None` when no row carries it.
    pub fn field_values(&self, field: &str) -> Option<Vec<&str>> {
        let tokens = self.field_tokens.get(field)?;
        let mut values = Vec::with_capacity(tokens.len());
        for &t in tokens {
            values.push(self.pairs[t as usize].value());
        }
        Some(values)
    }

    /// The trace and span id of row `position`, or `None` when the scan did
    /// not keep them or the row does not exist.
    pub fn row_ids(&self, position: u32) -> Option<(sfst::TraceId, sfst::SpanId)> {
        let columns = self.row_columns(position)?;
        Some((columns.trace_id, columns.span_id))
    }

    /// The per-row columns of row `position`, or `None` when the scan did not
    /// keep them or the row does not exist.
    pub fn row_columns(&self, position: u32) -> Option<RowColumns> {
        self.columns.as_ref()?.get(position as usize).copied()
    }

    /// The tokens of row `position` (its pairs, in stored order).
    pub(super) fn tokens_of_row(&self, position: usize) -> &[u32] {
        self.row_tokens(&self.rows[position])
    }

    /// The time of row `position`.
    pub(super) fn time_of_row(&self, position: usize) -> i64 {
        self.rows[position].ts_ns
    }

    /// The tokens of the distinct values of `field`, empty when absent.
    pub(super) fn tokens_of_field(&self, field: &str) -> &[u32] {
        match self.field_tokens.get(field) {
            Some(tokens) => tokens,
            None => &[],
        }
    }

    /// The number of distinct pairs (tokens are below it).
    pub(super) fn num_pairs(&self) -> usize {
        self.pairs.len()
    }

    /// The field and the value of pair `token`.
    pub(super) fn pair(&self, token: u32) -> (&str, &str) {
        let pair = &self.pairs[token as usize];
        (pair.field(), pair.value())
    }

    /// Page candidates for the tail — the row-scan counterpart of
    /// [`PageShard::evaluate`]. Every row matching the filter within the
    /// window becomes a [`Cursor`] tagged [`Part::Tail`] (the tail sorts
    /// after all chunks of the same `seq`) with `position` the row's
    /// **insertion index** in this scan — stable while the row stays in
    /// the tail. Unlike an SFST's rows the tail isn't time-ordered (rows
    /// come in stream order), so the cursors are sorted explicitly before
    /// [`PageShard::from_cursors`] applies direction, anchor, and bound.
    pub fn page_shard(
        &self,
        seq: u64,
        query: &LogsQuery,
        anchor: Option<Cursor>,
        bound: Option<usize>,
    ) -> Result<PageShard, sfst::Error> {
        let compiled = self.compile(query)?;
        let window = query.grid.range_ns();
        let mut conjuncts = RowMatch::default();
        let mut cursors: Vec<Cursor> = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            compiled.match_row_into(self.row_tokens(row), &mut conjuncts);
            if conjuncts.full && window.contains(&row.ts_ns) {
                cursors.push(Cursor {
                    timestamp_ns: row.ts_ns,
                    file_seq: seq,
                    part: Part::Tail,
                    position: i as u32,
                });
            }
        }
        cursors.sort_unstable();
        Ok(PageShard::from_cursors(
            cursors,
            query.direction,
            anchor,
            bound,
        ))
    }

    /// Materialize tail rows by insertion index — the row-scan
    /// counterpart of `IndexReader::materialize_rows`. Each row's pairs
    /// are emitted in stored (stream) order, duplicates kept, to match
    /// the SFST path.
    pub fn materialize_rows(&self, positions: &[u32]) -> Vec<sfst::MaterializedRow> {
        positions
            .iter()
            .map(|&pos| {
                // Positions are insertion indices this scan produced via
                // `page_shard`, so they are always in range. Index
                // directly (not `get`): a silent drop would misalign the
                // caller's `zip(positions, rows)` and corrupt the page —
                // fail fast instead.
                let row = &self.rows[pos as usize];
                materialize_row(&self.pairs, &self.tokens, row)
            })
            .collect()
    }

    /// Keep the rows at `positions` (insertion indices of this scan) with
    /// only the pairs they carry, so that the scan can be dropped and the
    /// rows still materialized ([`TailRows::materialize_rows`]). What is
    /// kept follows the number of positions, not the length of the tail.
    pub(super) fn keep_rows(&self, positions: &[u32]) -> TailRows {
        let mut kept_positions = positions.to_vec();
        kept_positions.sort_unstable();
        kept_positions.dedup();

        let mut pairs: Vec<Pair> = Vec::new();
        let mut tokens: Vec<u32> = Vec::new();
        let mut rows: Vec<Row> = Vec::with_capacity(kept_positions.len());
        // Scan token -> token of the kept pairs.
        let mut renumbered: FxHashMap<u32, u32> = FxHashMap::default();
        for &pos in &kept_positions {
            let row = &self.rows[pos as usize];
            let start = tokens.len() as u32;
            for &t in self.row_tokens(row) {
                let kept = *renumbered.entry(t).or_insert_with(|| {
                    let pair = &self.pairs[t as usize];
                    pairs.push(Pair {
                        kv: pair.kv.clone(),
                        eq: pair.eq,
                    });
                    (pairs.len() - 1) as u32
                });
                tokens.push(kept);
            }
            rows.push(Row {
                ts_ns: row.ts_ns,
                start,
                end: tokens.len() as u32,
            });
        }
        TailRows {
            positions: kept_positions,
            pairs,
            tokens,
            rows,
        }
    }

    /// Evaluate `query` into a [`LogsShard`] — the row-scan counterpart
    /// of [`LogsShard::evaluate`] over an SFST candidate, with the same
    /// degrade-gracefully shape: an unresolvable filter contributes the
    /// field table but no counts; a high-cardinality (or invalid-grid)
    /// histogram contributes no timeline.
    ///
    /// [`LogsShard::evaluate`]: super::aggregate::LogsShard::evaluate
    pub fn evaluate(&self, query: &LogsQuery) -> LogsShard {
        let fields = self.fields.clone();

        // Resolve the filter to per-field token sets once (the row-scan
        // analogue of `IndexReader::compile_filter`). A malformed
        // pattern degrades exactly like the SFST path: field table only.
        let compiled = match self.compile(query) {
            Ok(compiled) => compiled,
            Err(e) => {
                tracing::warn!("wal_scan: compile filter failed: {e}");
                return LogsShard {
                    matched: 0,
                    facets: Vec::new(),
                    timeline: None,
                    fields,
                };
            }
        };

        let grid = query.grid;
        let window = grid.range_ns();

        // Facet fields usable here: present and not high-card — the same
        // per-file rule `LogsShard::evaluate` applies before calling the
        // reader.
        let facet_fields = eligible_facet_fields(&query.facet_fields, &fields);
        let mut facets = FacetAcc::new(&facet_fields);

        let mut timeline = TimelineAcc::new(&query.histogram_field, grid, &fields, self);

        let mut matched: u64 = 0;
        let mut scratch: Vec<u32> = Vec::new();
        // Per token, the last row (numbered from 1) that carried it: dedups
        // a row's tokens in one pass, where rows carry tens of tokens.
        let mut last_row: Vec<u32> = vec![0; self.pairs.len()];
        let mut conjuncts = RowMatch::default();
        for (row_no, row) in (1u32..).zip(&self.rows) {
            let tokens = self.row_tokens(row);
            // Which filter conjuncts this row satisfies, plus the
            // full-text query term. `full` is their AND — identical to
            // the bitmap path's `filter.full()` membership.
            compiled.match_row_into(tokens, &mut conjuncts);
            let in_window = window.contains(&row.ts_ns);

            if in_window && conjuncts.full {
                matched += 1;
            }

            // Distinct tokens of this row (bitmap semantics: a row
            // carrying the same pair twice counts once per value).
            scratch.clear();
            for &t in tokens {
                let last = &mut last_row[t as usize];
                if *last != row_no {
                    *last = row_no;
                    scratch.push(t);
                }
            }

            if in_window {
                facets.accumulate(&compiled, &conjuncts, &scratch, self);
            }
            timeline.accumulate(row.ts_ns, &conjuncts, &scratch);
        }

        LogsShard {
            matched,
            facets: facets.finish(self),
            timeline: timeline.finish(),
            fields,
        }
    }

    /// Resolve the query's filter and full-text term against the pair
    /// table (the row-scan analogue of `compile_filter`).
    fn compile(&self, query: &LogsQuery) -> Result<CompiledFilter, sfst::Error> {
        let mut per_field: Vec<(String, TokenSet)> = Vec::new();
        for (field, matchers) in query.filter.iter() {
            per_field.push((field.clone(), self.field_matches(field, matchers)?));
        }

        let query_set = match query.query() {
            Some(src) => {
                let regex = sfst::compile_query(src)?;
                let mut set = TokenSet::new(self.pairs.len());
                for (t, pair) in self.pairs.iter().enumerate() {
                    if regex.is_match(pair.kv.as_bytes()) {
                        set.insert(t as u32);
                    }
                }
                Some(set)
            }
            None => None,
        };

        Ok(CompiledFilter {
            per_field,
            query: query_set,
        })
    }

    /// The tokens of `field` whose value matches any of `matchers` —
    /// the row-scan analogue of `field_values_or`: exact values resolve
    /// by full-string lookup, patterns anchor via
    /// `sfst::compile_pattern` and test the value bytes of each of the
    /// field's distinct values. An absent field yields the empty set
    /// (so its conjunct matches nothing).
    fn field_matches(&self, field: &str, matchers: &[Matcher]) -> Result<TokenSet, sfst::Error> {
        let mut set = TokenSet::new(self.pairs.len());

        // Absent field → empty set, before any pattern compiles — the
        // same gate order as the SFST path: `field_values_or` returns
        // empty on a `locate_field` miss without touching the matchers,
        // so a malformed pattern on an absent field is not an error
        // there, and must not be one here.
        //
        // The gate also makes the exact-match lookup below sound: field
        // names never contain `=` (extraction splits on the first one),
        // so for a field that passes the gate, `"{field}={value}"`
        // re-splits at the intended boundary. Without it, a filter on
        // field `a=b` with exact value `c` would build `a=b=c` and
        // false-match that stored pair — whose field is `a` — where the
        // SFST path matches nothing.
        if !self.field_tokens.contains_key(field) {
            return Ok(set);
        }

        let mut patterns: Vec<regex::bytes::Regex> = Vec::new();
        for matcher in matchers {
            match matcher {
                Matcher::Exact(value) => {
                    let kv = format!("{field}={value}");
                    if let Some(t) = self.dedup.get(&self.pairs, &kv) {
                        set.insert(t);
                    }
                }
                Matcher::Pattern(src) => patterns.push(sfst::compile_pattern(src)?),
            }
        }

        if !patterns.is_empty() {
            if let Some(tokens) = self.field_tokens.get(field) {
                for &t in tokens {
                    let value = self.pairs[t as usize].value();
                    if patterns.iter().any(|re| re.is_match(value.as_bytes())) {
                        set.insert(t);
                    }
                }
            }
        }

        Ok(set)
    }
}

/// Some rows of a [`WalScan`] and the pairs they carry, addressed by their
/// insertion index in the scan ([`WalScan::keep_rows`]).
pub(super) struct TailRows {
    /// The kept rows' insertion indices in the scan, ascending; `rows[i]`
    /// is the row at `positions[i]`.
    positions: Vec<u32>,
    pairs: Vec<Pair>,
    tokens: Vec<u32>,
    rows: Vec<Row>,
}

impl TailRows {
    /// Materialize kept rows by their insertion index in the scan, exactly
    /// as [`WalScan::materialize_rows`] does over the whole scan.
    pub(super) fn materialize_rows(&self, positions: &[u32]) -> Vec<sfst::MaterializedRow> {
        let mut rows = Vec::with_capacity(positions.len());
        for &pos in positions {
            // Fail fast like `WalScan::materialize_rows`: skipping a row
            // would misalign the caller's `zip(positions, rows)`.
            let Ok(at) = self.positions.binary_search(&pos) else {
                panic!("tail row {pos} was not kept for the page");
            };
            rows.push(materialize_row(&self.pairs, &self.tokens, &self.rows[at]));
        }
        rows
    }
}

/// A row's pairs in stored (stream) order, duplicates kept, to match the
/// SFST path.
fn materialize_row(pairs: &[Pair], tokens: &[u32], row: &Row) -> sfst::MaterializedRow {
    let row_tokens = &tokens[row.start as usize..row.end as usize];
    let mut fields = Vec::with_capacity(row_tokens.len());
    for &t in row_tokens {
        let pair = &pairs[t as usize];
        fields.push((pair.field().to_string(), pair.value().to_string()));
    }
    sfst::MaterializedRow {
        timestamp_ns: row.ts_ns,
        fields,
    }
}

// ---------------------------------------------------------------------------
// Scan sink
// ---------------------------------------------------------------------------

/// The row sink that accumulates a [`WalScan`]: the pair table, the
/// string → token dedup map, and the decoded rows. Tokens are dense
/// indexes into the pair table; dedup compares the full `key=value`
/// string, so results never depend on hash uniqueness.
#[derive(Default)]
struct ScanSink {
    pairs: Vec<Pair>,
    dedup: PairIndex,
    tokens: Vec<u32>,
    rows: Vec<Row>,
    columns: Option<Vec<RowColumns>>,
}

impl ScanSink {
    /// Intern a rendered `key=value` pair to a dense token, deduplicating by
    /// the full string.
    fn intern(&mut self, kv: &str) -> u32 {
        self.dedup.intern(&mut self.pairs, kv)
    }

    /// Close the row whose tokens were pushed since `start`.
    fn end_row(&mut self, ts_ns: i64, start: usize) {
        let offset = |at: usize| u32::try_from(at).expect("a scan holds under 2^32 tokens");
        self.rows.push(Row {
            ts_ns,
            start: offset(start),
            end: offset(self.tokens.len()),
        });
    }

    #[cfg(test)]
    fn row(&mut self, ts_ns: i64, tokens: &[u32]) {
        let start = self.tokens.len();
        self.tokens.extend_from_slice(tokens);
        self.end_row(ts_ns, start);
    }
}

/// The string → token map over a pair table. Each string is stored once, in
/// the pair table; the index holds only tokens, compared by their full string.
#[derive(Default)]
struct PairIndex {
    tokens: hashbrown::HashTable<u32>,
    hasher: FxBuildHasher,
}

impl PairIndex {
    fn get(&self, pairs: &[Pair], kv: &str) -> Option<u32> {
        let hash = self.hasher.hash_one(kv);
        self.tokens
            .find(hash, |&t| pairs[t as usize].kv == kv)
            .copied()
    }

    /// The token of `kv`, appending it to `pairs` when new.
    fn intern(&mut self, pairs: &mut Vec<Pair>, kv: &str) -> u32 {
        let hash = self.hasher.hash_one(kv);
        if let Some(&t) = self.tokens.find(hash, |&t| pairs[t as usize].kv == kv) {
            return t;
        }
        let t = pairs.len() as u32;
        pairs.push(Pair {
            kv: kv.to_string(),
            eq: kv.find('=').unwrap_or(kv.len()),
        });
        let hasher = &self.hasher;
        self.tokens
            .insert_unique(hash, t, |&t| hasher.hash_one(pairs[t as usize].kv.as_str()));
        t
    }
}

impl ScanSink {
    /// Derive the per-field token lists and the field table, completing
    /// the scan. Cardinality is the number of distinct pairs per field
    /// and tiers use the indexer's default threshold — the same rule
    /// `KeyValueInterner` applies, so an SFST indexed from these frames
    /// carries an identical table.
    fn finish(self) -> WalScan {
        let mut field_tokens: FxHashMap<String, Vec<u32>> = FxHashMap::default();
        for (t, pair) in self.pairs.iter().enumerate() {
            match field_tokens.get_mut(pair.field()) {
                Some(tokens) => tokens.push(t as u32),
                None => {
                    field_tokens.insert(pair.field().to_string(), vec![t as u32]);
                }
            }
        }

        let threshold = sfst::DEFAULT_CARDINALITY_THRESHOLD as usize;
        let tier_of = |cardinality: usize| -> FieldTier {
            if cardinality < threshold {
                FieldTier::Low
            } else if cardinality < threshold * 10 {
                FieldTier::Mid
            } else {
                FieldTier::High
            }
        };

        // Table order matches the indexer's: low → mid → high, each tier
        // sorted by field name.
        let mut by_tier: [Vec<FieldEntry>; 3] = Default::default();
        for (name, tokens) in &field_tokens {
            let tier = tier_of(tokens.len());
            by_tier[match tier {
                FieldTier::Low => 0,
                FieldTier::Mid => 1,
                FieldTier::High => 2,
            }]
            .push(FieldEntry {
                name: name.clone(),
                cardinality: tokens.len() as u32,
                tier,
            });
        }
        for tier in &mut by_tier {
            tier.sort_by(|a, b| a.name.cmp(&b.name));
        }
        let fields: FieldTable = by_tier.into_iter().flatten().collect();

        WalScan {
            pairs: self.pairs,
            dedup: self.dedup,
            tokens: self.tokens,
            rows: self.rows,
            field_tokens,
            fields,
            columns: self.columns,
        }
    }
}

/// Intern a flattened-frame entry slice into [`ScanSink`] tokens appended to
/// `out`, rendering each entry's `key=value` via `ng_flatten::build_kv` — the
/// same renderer `ng-index` indexing uses, which is what makes the pair strings
/// (and thus the query results) match. [`ScanSink`] dedups by full string, so
/// the entry's pre-computed hash is not needed here (unlike the builder's
/// `lookup_hash` fast path).
fn intern_flattened(
    sink: &mut ScanSink,
    entries: &[ng_flatten::Entry],
    paths: &[String],
    kv: &mut String,
    out: &mut Vec<u32>,
) {
    for e in entries {
        ng_flatten::build_kv(&paths[e.node as usize], &e.value, kv);
        out.push(sink.intern(kv));
    }
}

// ---------------------------------------------------------------------------
// Compiled filter
// ---------------------------------------------------------------------------

/// A dense bitset over pair tokens.
struct TokenSet {
    bits: Vec<u64>,
}

impl TokenSet {
    fn new(num_tokens: usize) -> Self {
        Self {
            bits: vec![0u64; num_tokens.div_ceil(64)],
        }
    }

    fn insert(&mut self, t: u32) {
        self.bits[(t / 64) as usize] |= 1u64 << (t % 64);
    }

    fn contains(&self, t: u32) -> bool {
        (self.bits[(t / 64) as usize] >> (t % 64)) & 1 == 1
    }
}

/// The query's filter resolved against one [`WalScan`]'s pair table —
/// the row-scan analogue of `BitmapFilter`: one matched-token set per
/// filter field, plus the full-text query's set.
struct CompiledFilter {
    per_field: Vec<(String, TokenSet)>,
    query: Option<TokenSet>,
}

/// Which parts of the filter one row satisfies. Reused across rows
/// (the `fields` buffer is refilled in place by
/// [`CompiledFilter::match_row_into`]).
#[derive(Default)]
struct RowMatch {
    /// Per filter-field conjunct, parallel to `CompiledFilter::per_field`.
    fields: Vec<bool>,
    /// The full-text query term (`true` when no query was given).
    query: bool,
    /// AND of every conjunct and the query — the full filter.
    full: bool,
}

impl CompiledFilter {
    fn match_row_into(&self, tokens: &[u32], m: &mut RowMatch) {
        m.fields.clear();
        m.fields.extend(
            self.per_field
                .iter()
                .map(|(_, set)| tokens.iter().any(|&t| set.contains(t))),
        );
        m.query = match &self.query {
            Some(set) => tokens.iter().any(|&t| set.contains(t)),
            None => true,
        };
        m.full = m.query && m.fields.iter().all(|&ok| ok);
    }

    /// Whether the row satisfies every conjunct *except* `field`'s own
    /// selection (plus the query) — the row-scan analogue of
    /// `BitmapFilter::without`, used to scope a facet so a field's own
    /// selection doesn't collapse its breakdown. The timeline uses
    /// [`RowMatch::full`] instead (the full filter applies to the chart).
    fn matches_without(&self, m: &RowMatch, field: &str) -> bool {
        m.query
            && self
                .per_field
                .iter()
                .zip(&m.fields)
                .all(|((name, _), &ok)| ok || name == field)
    }
}

// ---------------------------------------------------------------------------
// Facet accumulation
// ---------------------------------------------------------------------------

/// Per-facet-field counters over the row loop.
struct FacetAcc<'q> {
    /// `(field, token → count)` per eligible facet field, in request
    /// order (the order `IndexReader::facets` emits results).
    per_field: Vec<(&'q str, HashMap<u32, u32>)>,
}

impl<'q> FacetAcc<'q> {
    fn new(facet_fields: &'q [String]) -> Self {
        Self {
            per_field: facet_fields
                .iter()
                .map(|f| (f.as_str(), HashMap::new()))
                .collect(),
        }
    }

    /// Count this row's distinct values of each facet field whose scope
    /// (the filter minus the field's own selection, plus the query) the
    /// row satisfies. The caller has already applied the window clip.
    fn accumulate(
        &mut self,
        compiled: &CompiledFilter,
        conjuncts: &RowMatch,
        distinct_tokens: &[u32],
        scan: &WalScan,
    ) {
        for (field, counts) in &mut self.per_field {
            // Scope check is per facet field; recomputing it from the
            // precomputed conjunct booleans is O(filter fields).
            if !compiled.matches_without(conjuncts, field) {
                continue;
            }
            for &t in distinct_tokens {
                if scan.pairs[t as usize].field() == *field {
                    *counts.entry(t).or_insert(0) += 1;
                }
            }
        }
    }

    fn finish(self, scan: &WalScan) -> Vec<FacetResult> {
        self.per_field
            .into_iter()
            .map(|(field, counts)| {
                let mut values: Vec<(String, u32)> = counts
                    .into_iter()
                    .map(|(t, count)| (scan.pairs[t as usize].value().to_string(), count))
                    .collect();
                // Lexicographic by value — FST iteration order in the
                // SFST path (`field=` prefix is shared, so ordering by
                // value equals ordering by full key).
                values.sort_by(|a, b| a.0.cmp(&b.0));
                FacetResult {
                    field: field.to_string(),
                    values,
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Timeline accumulation
// ---------------------------------------------------------------------------

/// The histogram accumulator over the row loop — the row-scan analogue
/// of `IndexReader::timeline`, including its exact-`unset` rule.
struct TimelineAcc {
    /// `None` when the field is high-card here or the grid is invalid —
    /// the cases where the SFST path errors and `evaluate` degrades the
    /// shard's timeline to `None`.
    state: Option<TimelineState>,
}

struct TimelineState {
    grid: Grid,
    /// Dimension labels: every distinct value of the field in the file
    /// (not just matching rows), lexicographic — FST enumeration order.
    dimensions: Vec<String>,
    /// token → dimension index, `None` for the other fields' tokens.
    dim_of: Vec<Option<usize>>,
    /// `counts[dim][bucket]`, transposed at finish.
    dim_counts: Vec<Vec<u64>>,
    /// Rows matching the full filter, per bucket.
    bucket_total: Vec<u64>,
    /// Of those, rows carrying at least one value of the field.
    with_field: Vec<u64>,
}

impl TimelineAcc {
    fn new(field: &str, grid: Grid, fields: &FieldTable, scan: &WalScan) -> Self {
        // Mirror the SFST error paths that `evaluate` turns into a
        // `None` timeline: an invalid bucket width, or a field that is
        // high-cardinality in this file.
        if grid.bucket_width_ns <= 0 {
            tracing::warn!("wal_scan: timeline failed: invalid bucket width");
            return Self { state: None };
        }
        if fields.get(field).is_some_and(|f| f.is_high_card()) {
            tracing::warn!("wal_scan: timeline failed: high-cardinality field {field}");
            return Self { state: None };
        }

        // Dimensions: the field's distinct values across the whole
        // file, sorted lexicographically. An absent field yields no
        // dimensions — every matching row lands in `unset`.
        let mut tokens: Vec<u32> = scan.field_tokens.get(field).cloned().unwrap_or_default();
        tokens.sort_by(|&a, &b| {
            scan.pairs[a as usize]
                .value()
                .cmp(scan.pairs[b as usize].value())
        });
        let dimensions: Vec<String> = tokens
            .iter()
            .map(|&t| scan.pairs[t as usize].value().to_string())
            .collect();
        let mut dim_of: Vec<Option<usize>> = vec![None; scan.pairs.len()];
        for (i, &t) in tokens.iter().enumerate() {
            dim_of[t as usize] = Some(i);
        }

        Self {
            state: Some(TimelineState {
                grid,
                dim_counts: vec![vec![0; grid.num_buckets]; dimensions.len()],
                bucket_total: vec![0; grid.num_buckets],
                with_field: vec![0; grid.num_buckets],
                dimensions,
                dim_of,
            }),
        }
    }

    /// Fold one row into its bucket if it matches the full filter; a
    /// degraded timeline (`state: None`) or a row outside the grid
    /// contributes nothing.
    fn accumulate(&mut self, ts_ns: i64, conjuncts: &RowMatch, distinct_tokens: &[u32]) {
        let Some(state) = &mut self.state else { return };
        let grid = state.grid;
        if !grid.range_ns().contains(&ts_ns) {
            return;
        }
        // The full filter applies — including the histogram field's own
        // selection (unlike facets): the chart shows exactly the matched
        // rows, mirroring `IndexReader::timeline`.
        if !conjuncts.full {
            return;
        }
        let bucket = ((ts_ns - grid.bucket_start_ns) / grid.bucket_width_ns) as usize;

        state.bucket_total[bucket] += 1;
        let mut has_field = false;
        for &t in distinct_tokens {
            if let Some(dim) = state.dim_of[t as usize] {
                state.dim_counts[dim][bucket] += 1;
                has_field = true;
            }
        }
        if has_field {
            state.with_field[bucket] += 1;
        }
    }

    /// Transpose the accumulators into per-bucket `sfst::Bucket`s — a
    /// bucket's `unset` is its full-filter matches that carried none of
    /// the field's values (`bucket_total - with_field`).
    fn finish(self) -> Option<Timeline> {
        let state = self.state?;
        let buckets = (0..state.grid.num_buckets)
            .map(|b| sfst::Bucket {
                counts: state.dim_counts.iter().map(|dc| dc[b]).collect(),
                unset: state.bucket_total[b].saturating_sub(state.with_field[b]),
            })
            .collect();
        Some(Timeline {
            grid: state.grid,
            dimensions: state.dimensions,
            buckets,
        })
    }
}

#[cfg(test)]
mod tests;
