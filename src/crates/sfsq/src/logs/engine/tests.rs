//! Unit tests for `run` (the parent `engine` module): the progress and
//! cancellation contract, and whole queries over a mixed source set
//! checked against a reference evaluation.
//!
//! Pins:
//!
//! - progress ticks once per source; a pre-cancelled query evaluates no
//!   source and still returns a well-formed result;
//! - `run` answers every query of a matrix exactly as the reference does:
//!   the statistics of `LogsShard::merge` over every source in source
//!   order, and the page from every source's unbounded candidates, without
//!   any skipping. The fixture has sealed files, in-memory chunks, a WAL
//!   tail with an out-of-order row, a source that fails to parse, equal
//!   timestamps across files, and a field whose tier differs by file; the
//!   matrix has no-match and rare filters, small and large limits, and
//!   timestamp and cursor anchors inside a file, between files and on a
//!   file's edge in both directions, so that the zero-match, far-side and
//!   beyond-boundary skips all occur;
//! - over several WAL tails whose rows interleave in time, the page built
//!   from the rows each tail keeps for its candidates is the page built
//!   from whole scans;
//! - the same queries give the same complete result with one worker and
//!   with several, run many times, and when several queries share a pool;
//! - a panic while evaluating a source skips that source (the result is
//!   the one without it, progress still reaches the total) and the pool
//!   keeps serving;
//! - the page's sources are read on the pool: one that fails empties the
//!   page and keeps the statistics, a panic in one is raised from `run`
//!   and the pool keeps serving, and a query cancelled while its page is
//!   read returns its statistics with no rows.

use std::path::Path;

use bumpalo::Bump;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};

use super::*;
use crate::logs::cursor::Cursor;
use crate::logs::page::PageShard;
use crate::logs::query::Direction;
use crate::logs::wal_scan::WalScan;
use crate::logs::workers::Pool;
use crate::logs::{LogsQueryBuilder, LogsShard};

/// Sources whose bytes are garbage: each one degrades to an empty
/// shard, but `run` still walks it — which is exactly what the
/// progress/cancel contract is about (one tick per source visited).
fn garbage_sources(n: usize) -> Vec<LogSource> {
    (0..n)
        .map(|i| {
            LogSource::Sfst(SfstCandidate {
                summary: sfst::Summary {
                    min_timestamp_s: 0,
                    max_timestamp_s: 10,
                    record_count: 0,
                    content_meta: Vec::new(),
                },
                file_seq: i as u64 + 1,
                part: Part::Indexed(0),
                source: Source::Memory(Arc::new(vec![0u8; 4])),
            })
        })
        .collect()
}

fn query() -> LogsQuery {
    LogsQueryBuilder::new(sfst::Grid::new(0, 10_000_000_000, 1)).build()
}

#[test]
fn progress_reaches_total_on_normal_run() {
    let progress = Arc::new(AtomicUsize::new(0));
    let data = run(
        garbage_sources(5),
        query(),
        CancellationToken::new(),
        Arc::clone(&progress),
    );
    assert_eq!(progress.load(Ordering::Relaxed), 5);
    assert_eq!(data.matched, 0);
}

#[test]
fn pre_cancelled_token_evaluates_no_source_and_still_returns() {
    let progress = Arc::new(AtomicUsize::new(0));
    let cancel = CancellationToken::new();
    cancel.cancel();
    // Returns a well-formed (empty, grid-aligned) LogsData without
    // evaluating (or mapping) any source — the caller discards it.
    let data = run(garbage_sources(5), query(), cancel, Arc::clone(&progress));
    assert_eq!(progress.load(Ordering::Relaxed), 0);
    assert_eq!(data.matched, 0);
    assert_eq!(data.rows.len(), 0);
    assert_eq!(data.histogram.buckets.len(), 1);
}

// ---------------------------------------------------------------------------
// Fixture: a mixed source set
// ---------------------------------------------------------------------------

const NS: i64 = 1_000_000_000;
const BASE_S: i64 = 1_700_000_000;

/// The instant `second` seconds (plus `nanos`) after the fixture's base.
fn at(second: i64, nanos: i64) -> i64 {
    (BASE_S + second) * NS + nanos
}

/// The pairs of fixture row `i` of the file `name`: `level` cycles
/// info/info/info/warn/error (with `fatal` instead where `fatal` says),
/// `host` takes `hosts` values, `row` is unique.
fn pairs(name: &str, i: usize, hosts: usize, fatal: bool) -> Vec<String> {
    let level = if fatal {
        "fatal"
    } else {
        ["info", "info", "info", "warn", "error"][i % 5]
    };
    vec![
        format!("attributes.level={level}"),
        format!("attributes.host=h{:02}", i % hosts),
        format!("attributes.row={name}{i:04}"),
    ]
}

/// SFST bytes for `per_second` rows in each second of `[from, to)`, at a
/// cardinality threshold of 10: `host` is low-card with 5 hosts and
/// mid-card with 20, `row` is high-card from 100 rows on.
fn sfst_bytes(name: &str, from: i64, to: i64, per_second: i64, hosts: usize) -> Vec<u8> {
    let arena = Bump::new();
    let mut rows = sfst::RowIndex::new(&arena, 10);
    let mut i = 0;
    for second in from..to {
        for k in 0..per_second {
            let fatal = name == "c" && i % 13 == 0;
            let mut tokens = Vec::new();
            for kv in pairs(name, i, hosts, fatal) {
                tokens.push(rows.intern(None, &kv));
            }
            rows.row(at(second, k * NS / per_second), &tokens);
            i += 1;
        }
    }
    let (buf, _summary, _metadata) =
        sfst::IndexWriter::write_into(&rows, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

fn candidate(bytes: Vec<u8>, file_seq: u64, part: Part, dir: Option<&Path>) -> SfstCandidate {
    let summary = sfst::IndexReader::open(&bytes).unwrap().summary().clone();
    let source = match dir {
        Some(dir) => {
            let path = dir.join(format!("{file_seq}-{part:?}.sfst"));
            std::fs::write(&path, &bytes).unwrap();
            Source::File(path)
        }
        None => Source::Memory(Arc::new(bytes)),
    };
    SfstCandidate {
        summary,
        file_seq,
        part,
        source,
    }
}

fn string(value: &str) -> AnyValue {
    AnyValue {
        value: Some(Value::StringValue(value.to_string())),
    }
}

/// A WAL of ng-flatten frames holding `records` (one frame per record),
/// as the logs ingestor writes it, and its frame range past the header.
fn wal(dir: &Path, records: &[(i64, Vec<String>)]) -> (std::path::PathBuf, wal::FrameRange) {
    let wal_dir = dir.join("wal");
    std::fs::create_dir(&wal_dir).unwrap();
    let mut writer = wal::Writer::new(
        &wal_dir,
        wal::Config::default(),
        Arc::new(wal::SeqAllocator::ephemeral(0)),
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: ng_flatten::LOG_FRAME_PAYLOAD_FORMAT,
        },
        wal::test_identity(),
    )
    .unwrap();
    for (ts, kvs) in records {
        let mut attributes = Vec::new();
        for kv in kvs {
            let (key, value) = kv.split_once('=').unwrap();
            attributes.push(KeyValue {
                key: key.strip_prefix("attributes.").unwrap().to_string(),
                value: Some(string(value)),
                key_strindex: 0,
            });
        }
        let request = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                scope_logs: vec![ScopeLogs {
                    log_records: vec![LogRecord {
                        time_unix_nano: *ts as u64,
                        attributes,
                        ..LogRecord::default()
                    }],
                    ..ScopeLogs::default()
                }],
                ..ResourceLogs::default()
            }],
        };
        let (flattened, _) = ng_flatten::flatten_log_request(request);
        let bytes = ng_flatten::encode_log_frame(&flattened).unwrap();
        writer
            .write_frame(
                0,
                &[],
                &bytes,
                wal::FrameMeta {
                    entry_count: 1,
                    ingestion_ns: file_registry::TimestampNs(*ts as u64),
                    log_ts_range: None,
                },
            )
            .unwrap();
    }
    writer.shutdown_all().unwrap();

    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&wal_dir).unwrap() {
        paths.push(entry.unwrap().path());
    }
    assert_eq!(paths.len(), 1, "one WAL file");
    let path = paths.pop().unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    (path, wal::FrameRange::new(wal::HEADER_SIZE as u64, len))
}

/// The fixture's source set, in an order unlike the evaluation order. In
/// seconds after the base:
///
/// - `a` (sealed, seq 1): 0..20, two rows a second, 5 hosts;
/// - `b` (sealed, seq 2): 15..40, the same instants as `a` where they
///   overlap, 20 hosts (`host` is mid-card here, low-card elsewhere);
/// - `c` (in memory, seq 3): 40..60, with a rare `level=fatal`;
/// - `d` (sealed, seq 4): 60..80, six rows a second (`row` is high-card);
/// - chunks 0 and 1 of WAL seq 10 (in memory): 80..90 and 90..100;
/// - the tail of WAL seq 10: 100..110, then one row back at 55;
/// - a source with garbage bytes that fails to parse.
pub(super) struct Fixture {
    _dir: tempfile::TempDir,
    candidates: Vec<SfstCandidate>,
    tail: WalTail,
}

impl Fixture {
    pub(super) fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let a = candidate(
            sfst_bytes("a", 0, 20, 2, 5),
            1,
            Part::Indexed(0),
            Some(path),
        );
        let b = candidate(
            sfst_bytes("b", 15, 40, 2, 20),
            2,
            Part::Indexed(0),
            Some(path),
        );
        let c = candidate(sfst_bytes("c", 40, 60, 2, 5), 3, Part::Indexed(0), None);
        let d = candidate(
            sfst_bytes("d", 60, 80, 6, 20),
            4,
            Part::Indexed(0),
            Some(path),
        );
        let e0 = candidate(sfst_bytes("e", 80, 90, 2, 5), 10, Part::Indexed(0), None);
        let e1 = candidate(sfst_bytes("f", 90, 100, 2, 5), 10, Part::Indexed(1), None);
        let garbage = SfstCandidate {
            summary: sfst::Summary {
                min_timestamp_s: BASE_S as u32,
                max_timestamp_s: (BASE_S + 110) as u32,
                record_count: 10,
                content_meta: Vec::new(),
            },
            file_seq: 20,
            part: Part::Indexed(0),
            source: Source::Memory(Arc::new(vec![0u8; 64])),
        };

        let mut records = Vec::new();
        for i in 0..20 {
            records.push((
                at(100 + i as i64 / 2, (i as i64 % 2) * NS / 2),
                pairs("t", i, 5, false),
            ));
        }
        records.push((at(55, 1), pairs("t", 20, 5, false)));
        let (wal_path, range) = wal(path, &records);
        let tail = WalTail {
            file_seq: 10,
            path: wal_path,
            range,
        };

        Fixture {
            _dir: dir,
            candidates: vec![c, garbage, a, e1, d, b, e0],
            tail,
        }
    }

    /// Owned copies of the source set (`run` consumes its sources): the
    /// tail second, among the SFSTs.
    pub(super) fn sources(&self) -> Vec<LogSource> {
        let mut sources = Vec::new();
        for (i, c) in self.candidates.iter().enumerate() {
            sources.push(LogSource::Sfst(SfstCandidate {
                summary: c.summary.clone(),
                file_seq: c.file_seq,
                part: c.part,
                source: c.source.clone(),
            }));
            if i == 0 {
                sources.push(LogSource::Tail(WalTail {
                    file_seq: self.tail.file_seq,
                    path: self.tail.path.clone(),
                    range: self.tail.range,
                }));
            }
        }
        sources
    }

    /// The query matrix, named. Cursor anchors are taken from real rows of
    /// a first page, so they sit on rows of a sealed file, a chunk and the
    /// tail, and on the instants `a` and `b` share.
    pub(super) fn queries(&self) -> Vec<(String, LogsQuery)> {
        let grid = sfst::Grid::new(at(0, 0), 10 * NS, 11);
        let q = || {
            LogsQueryBuilder::new(grid)
                .facet_fields(vec!["attributes.level".into(), "attributes.host".into()])
        };
        let level = |value: &str| sfst::Filter::new().select("attributes.level", value);

        let mut queries: Vec<(String, LogsQuery)> = vec![
            ("default".into(), q().limit(5).build()),
            ("all rows".into(), q().limit(1000).build()),
            ("limit 0".into(), q().limit(0).build()),
            (
                "forward".into(),
                q().direction(Direction::Forward).limit(5).build(),
            ),
            ("error".into(), q().filter(level("error")).limit(7).build()),
            ("fatal".into(), q().filter(level("fatal")).limit(3).build()),
            (
                "no match".into(),
                q().filter(level("nope")).limit(5).build(),
            ),
            ("full text".into(), q().query("h0").limit(9).build()),
            (
                "window cut".into(),
                LogsQueryBuilder::new(sfst::Grid::new(at(30, 0), 10 * NS, 4))
                    .limit(6)
                    .build(),
            ),
        ];

        let mut anchors: Vec<(String, Anchor)> = Vec::new();
        for (name, second) in [
            ("mid-file", 50),
            ("between", 60),
            ("edge", 15),
            ("tail", 104),
        ] {
            anchors.push((format!("ts {name}"), Anchor::Timestamp(at(second, 0))));
        }
        let first_page = run(
            self.sources(),
            q().limit(1000).build(),
            CancellationToken::new(),
            Arc::new(AtomicUsize::new(0)),
        );
        for (cursor, _) in &first_page.rows {
            let shared_instant = cursor.file_seq == 2 && cursor.timestamp_ns == at(17, 0);
            let chunk = cursor.file_seq == 10 && cursor.part == Part::Indexed(1);
            let tail = cursor.part == Part::Tail && cursor.timestamp_ns == at(55, 1);
            if shared_instant || (chunk && cursor.timestamp_ns == at(95, 0)) || tail {
                anchors.push((
                    format!("cursor {}", cursor.encode()),
                    Anchor::Cursor(*cursor),
                ));
            }
        }
        assert_eq!(anchors.len(), 7, "every cursor anchor found");

        for (name, anchor) in anchors {
            for direction in [Direction::Backward, Direction::Forward] {
                for limit in [4, 40] {
                    queries.push((
                        format!("{name} {direction:?} limit {limit}"),
                        q().anchor(anchor).direction(direction).limit(limit).build(),
                    ));
                }
            }
            queries.push((
                format!("{name} error"),
                q().anchor(anchor).filter(level("error")).limit(3).build(),
            ));
        }
        queries
    }
}

// ---------------------------------------------------------------------------
// The reference: every source evaluated in full, nothing skipped
// ---------------------------------------------------------------------------

/// The query answered without the engine's folds or skips: each source's
/// statistics shard merged in source order, each source's unbounded page
/// candidates pooled, the page cut from the pool, and each row read back
/// on its own.
pub(super) fn reference(sources: &[LogSource], query: &LogsQuery) -> LogsData {
    let anchor = query.anchor.map(Anchor::to_cursor);
    let mut shards = Vec::new();
    let mut pages = Vec::new();
    for source in sources {
        match source {
            LogSource::Sfst(c) => {
                shards.push(LogsShard::evaluate(c, query));
                let Ok(mapped) = crate::source::map_source(&c.source) else {
                    continue;
                };
                let Ok(reader) = sfst::IndexReader::open(mapped.bytes()) else {
                    continue;
                };
                let chunks = sfst::DecodedChunks::new();
                let file = reader.with_chunks(&chunks);
                if let Ok(page) = PageShard::evaluate(file, c.file_seq, c.part, query, anchor, None)
                {
                    pages.push(page);
                }
            }
            LogSource::Tail(t) => {
                let scan = WalScan::scan_flattened_range(&t.path, t.range).unwrap();
                shards.push(scan.evaluate(query));
                pages.push(scan.page_shard(t.file_seq, query, anchor, None).unwrap());
            }
        }
    }
    let stats = LogsShard::merge(shards);
    let pool = PageShard::merge(pages, query.direction, None);

    let mut cursors: Vec<Cursor> = pool.cursors.iter().take(query.limit).copied().collect();
    let more = pool.cursors.len() > query.limit;
    let (has_newer, has_older) = match query.direction {
        Direction::Backward => (pool.has_opposite, more),
        Direction::Forward => {
            cursors.reverse();
            (more, pool.has_opposite)
        }
    };

    let mut rows = Vec::new();
    for cursor in cursors {
        let source = sources
            .iter()
            .find(|source| match source {
                LogSource::Sfst(c) => c.file_seq == cursor.file_seq && c.part == cursor.part,
                LogSource::Tail(t) => t.file_seq == cursor.file_seq && cursor.part == Part::Tail,
            })
            .unwrap();
        let row = match source {
            LogSource::Sfst(c) => {
                let mapped = crate::source::map_source(&c.source).unwrap();
                let reader = sfst::IndexReader::open(mapped.bytes()).unwrap();
                reader
                    .materialize_rows(&[cursor.position])
                    .unwrap()
                    .pop()
                    .unwrap()
            }
            LogSource::Tail(t) => WalScan::scan_flattened_range(&t.path, t.range)
                .unwrap()
                .materialize_rows(&[cursor.position])
                .pop()
                .unwrap(),
        };
        rows.push((cursor, row));
    }

    LogsData {
        matched: stats.matched,
        facets: stats.facets,
        histogram_field: query.histogram_field.clone(),
        histogram: stats
            .timeline
            .unwrap_or_else(|| sfst::Timeline::empty(query.grid)),
        available_fields: stats
            .fields
            .iter()
            .filter(|f| !f.is_high_card())
            .cloned()
            .collect(),
        columns: stats.fields.names().map(str::to_owned).collect(),
        rows,
        has_newer,
        has_older,
    }
}

/// Assert two results are the same value, part by part.
pub(super) fn assert_same(got: &LogsData, want: &LogsData, ctx: &str) {
    assert_eq!(got.matched, want.matched, "matched [{ctx}]");
    assert_eq!(got.facets, want.facets, "facets [{ctx}]");
    assert_eq!(
        got.histogram_field, want.histogram_field,
        "histogram field [{ctx}]"
    );
    assert_eq!(got.histogram, want.histogram, "histogram [{ctx}]");
    assert_eq!(
        got.available_fields, want.available_fields,
        "fields [{ctx}]"
    );
    assert_eq!(got.columns, want.columns, "columns [{ctx}]");
    assert_eq!(got.rows, want.rows, "rows [{ctx}]");
    assert_eq!(got.has_newer, want.has_newer, "has_newer [{ctx}]");
    assert_eq!(got.has_older, want.has_older, "has_older [{ctx}]");
}

#[test]
fn run_answers_as_the_full_evaluation_does() {
    let fixture = Fixture::new();
    let mut nonempty = 0;
    for (name, query) in fixture.queries() {
        let want = reference(&fixture.sources(), &query);
        let got = run(
            fixture.sources(),
            query,
            CancellationToken::new(),
            Arc::new(AtomicUsize::new(0)),
        );
        assert_same(&got, &want, &name);
        if !got.rows.is_empty() {
            nonempty += 1;
        }
    }
    assert!(nonempty > 30, "the matrix pages real rows ({nonempty})");
}

// ---------------------------------------------------------------------------
// The worker pool
// ---------------------------------------------------------------------------

fn run_on_pool(pool: &Pool, sources: Vec<LogSource>, query: LogsQuery) -> LogsData {
    run_on(
        pool,
        sources,
        query,
        CancellationToken::new(),
        Arc::new(AtomicUsize::new(0)),
    )
}

#[test]
fn the_result_does_not_depend_on_the_number_of_workers() {
    // With one worker the sources finish in evaluation order; with several
    // they finish in whatever order the workers get to them. Every result
    // must be the same value.
    let fixture = Fixture::new();
    let one = Pool::new(1);
    let several = Pool::new(4);
    for (name, query) in fixture.queries() {
        let want = run_on_pool(&one, fixture.sources(), query.clone());
        for round in 0..15 {
            let got = run_on_pool(&several, fixture.sources(), query.clone());
            assert_same(&got, &want, &format!("{name}, round {round}"));
        }
    }
}

#[test]
fn concurrent_queries_on_one_pool_answer_as_alone() {
    // Queries running at once share the workers; each must still get its
    // own answer.
    let fixture = Fixture::new();
    let pool = Pool::new(3);
    let queries = fixture.queries();
    let mut wants = Vec::new();
    for (_, query) in &queries {
        wants.push(reference(&fixture.sources(), query));
    }
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for ((name, query), want) in queries.iter().zip(&wants) {
                    let got = run_on_pool(&pool, fixture.sources(), query.clone());
                    assert_same(&got, want, name);
                }
            });
        }
    });
}

#[test]
fn a_panic_in_one_source_skips_that_source_and_the_pool_keeps_serving() {
    // The panicking source contributes nothing, like a source that fails;
    // the query returns and the worker that caught the panic keeps serving
    // (more panicking queries than workers, then a normal one).
    let fixture = Fixture::new();
    let pool = Pool::new(2);
    let (_, query) = fixture.queries().swap_remove(0);
    let want = reference(&fixture.sources(), &query);
    for round in 0..5 {
        let mut sources = fixture.sources();
        let mut panicking = garbage_sources(1).pop().unwrap();
        if let LogSource::Sfst(candidate) = &mut panicking {
            candidate.file_seq = PANICKING_FILE_SEQ;
        }
        sources.insert(2, panicking);
        let progress = Arc::new(AtomicUsize::new(0));
        let total = sources.len();
        let got = run_on(
            &pool,
            sources,
            query.clone(),
            CancellationToken::new(),
            Arc::clone(&progress),
        );
        assert_same(&got, &want, &format!("round {round}"));
        assert_eq!(progress.load(Ordering::Relaxed), total, "round {round}");
    }
    let got = run_on_pool(&pool, fixture.sources(), query);
    assert_same(&got, &want, "after the panics");
}

/// The fixture's sources with sealed file `d` (seq 4, among the newest
/// sealed rows) renumbered to `file_seq`, and the query whose page has
/// rows of every source.
fn with_page_hook(fixture: &Fixture, file_seq: u64) -> (Vec<LogSource>, LogsQuery) {
    let mut sources = fixture.sources();
    for source in &mut sources {
        if let LogSource::Sfst(candidate) = source
            && candidate.file_seq == 4
        {
            candidate.file_seq = file_seq;
        }
    }
    let (_, query) = fixture
        .queries()
        .into_iter()
        .find(|(name, _)| name == "all rows")
        .unwrap();
    (sources, query)
}

/// What `run` returns when the page's rows are not read: the complete
/// statistics, no rows and no has-more flags.
fn without_rows(mut data: LogsData) -> LogsData {
    data.rows = Vec::new();
    data.has_newer = false;
    data.has_older = false;
    data
}

#[test]
fn a_page_source_that_fails_empties_the_page() {
    let fixture = Fixture::new();
    for workers in [1, 4] {
        let pool = Pool::new(workers);
        let (sources, query) = with_page_hook(&fixture, MATERIALIZE_FAILING_FILE_SEQ);
        let want = reference(&sources, &query);
        assert!(want.rows.len() > 100, "the page has rows of every source");
        let got = run_on_pool(&pool, sources, query);
        assert_same(&got, &without_rows(want), &format!("{workers} workers"));
    }
}

#[test]
fn a_panic_in_a_page_source_is_raised_and_the_pool_keeps_serving() {
    let fixture = Fixture::new();
    let pool = Pool::new(2);
    for round in 0..3 {
        let (sources, query) = with_page_hook(&fixture, MATERIALIZE_PANICKING_FILE_SEQ);
        let raised = catch_unwind(AssertUnwindSafe(|| run_on_pool(&pool, sources, query)));
        assert!(raised.is_err(), "round {round}");
    }
    let (sources, query) = with_page_hook(&fixture, 4);
    let want = reference(&sources, &query);
    assert_same(
        &run_on_pool(&pool, sources, query),
        &want,
        "after the panics",
    );
}

#[test]
fn a_query_cancelled_while_its_page_is_read_returns_no_rows() {
    let fixture = Fixture::new();
    for workers in [1, 4] {
        let pool = Pool::new(workers);
        let (sources, query) = with_page_hook(&fixture, MATERIALIZE_CANCELLING_FILE_SEQ);
        let want = reference(&sources, &query);
        let total = sources.len();
        let progress = Arc::new(AtomicUsize::new(0));
        let cancel = CancellationToken::new();
        let got = run_on(&pool, sources, query, cancel.clone(), Arc::clone(&progress));
        assert!(cancel.is_cancelled());
        assert_eq!(
            progress.load(Ordering::Relaxed),
            total,
            "every source evaluated"
        );
        assert_same(&got, &without_rows(want), &format!("{workers} workers"));
    }
}

// ---------------------------------------------------------------------------
// Tails that compete for the page
// ---------------------------------------------------------------------------

/// Tails keep only the rows of their page candidates. Over several tails
/// whose rows interleave in time (out of stream order, with ties on one
/// instant), a small page takes rows from some tails while others lose
/// their place to later folds; the page must be the one built from whole
/// scans, with one worker and with several.
#[test]
fn tails_holding_only_their_candidates_page_as_whole_scans_do() {
    let dir = tempfile::tempdir().unwrap();
    let mut tails = Vec::new();
    for t in 0..6usize {
        let tail_dir = dir.path().join(format!("tail{t}"));
        std::fs::create_dir(&tail_dir).unwrap();
        let mut records = Vec::new();
        for i in 0..40usize {
            // Stream order is not time order, and every tail has a row on
            // the shared instant at second 20.
            let second = ((i * 7 + t * 3) % 40) as i64;
            let nanos = if second == 20 { 0 } else { t as i64 * 1000 };
            records.push((at(second, nanos), pairs(&format!("w{t}"), i, 3, false)));
        }
        let (path, range) = wal(&tail_dir, &records);
        tails.push(WalTail {
            file_seq: 100 + t as u64,
            path,
            range,
        });
    }
    let sources = || {
        let mut sources = Vec::new();
        for tail in &tails {
            sources.push(LogSource::Tail(WalTail {
                file_seq: tail.file_seq,
                path: tail.path.clone(),
                range: tail.range,
            }));
        }
        sources
    };

    let grid = sfst::Grid::new(at(0, 0), 10 * NS, 4);
    let level = |value: &str| sfst::Filter::new().select("attributes.level", value);
    let mut queries: Vec<LogsQuery> = Vec::new();
    for direction in [Direction::Backward, Direction::Forward] {
        for limit in [1, 3, 10, 500] {
            let q = || {
                LogsQueryBuilder::new(grid)
                    .direction(direction)
                    .limit(limit)
            };
            queries.push(q().build());
            queries.push(q().filter(level("warn")).build());
            queries.push(q().anchor(Anchor::Timestamp(at(20, 0))).build());
            queries.push(q().anchor(Anchor::Timestamp(at(20, 1))).build());
        }
    }

    for workers in [1, 4] {
        let pool = Pool::new(workers);
        for (i, query) in queries.iter().enumerate() {
            let want = reference(&sources(), query);
            let got = run_on_pool(&pool, sources(), query.clone());
            assert_same(&got, &want, &format!("query {i}, {workers} workers"));
        }
    }
}

/// Files of two process instances can have the same number, and be the same
/// part of it: a page takes the rows of each from its own file.
#[test]
fn files_of_the_same_number_keep_their_own_rows() {
    let sources = |second: u64| {
        let old = sfst_bytes("a", 0, 10, 2, 5);
        let new = sfst_bytes("b", 5, 15, 3, 5);
        vec![
            LogSource::Sfst(candidate(old, 1, Part::Indexed(0), None)),
            LogSource::Sfst(candidate(new, second, Part::Indexed(0), None)),
        ]
    };
    for direction in [Direction::Backward, Direction::Forward] {
        for limit in [7, 45, 1000] {
            let answer = |second: u64| {
                let query = LogsQueryBuilder::new(sfst::Grid::new(at(0, 0), 20 * NS, 1))
                    .direction(direction)
                    .limit(limit)
                    .build();
                let cancel = CancellationToken::new();
                let data = run(sources(second), query, cancel, Arc::default());
                let mut rows = Vec::new();
                for (cursor, row) in data.rows {
                    rows.push((cursor.timestamp_ns, format!("{row:?}")));
                }
                // Rows of one instant are ordered by the numbers.
                rows.sort();
                (rows, data.has_newer, data.has_older)
            };
            let (same, distinct) = (answer(1), answer(2));
            assert_eq!(same.0.len(), limit.min(50));
            assert_eq!(same, distinct, "{direction:?} {limit}");
        }
    }
}
