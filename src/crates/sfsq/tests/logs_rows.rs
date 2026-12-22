//! The page-only walk of `rows` ([`sfsq::logs::RowsWalk`]) over real files:
//! WALs written with the production writer and frame encoding, read at a
//! stage as the ledger reads them (complete chunks indexed in memory, the
//! rest a tail) or indexed into sealed files.
//!
//! - Paging by identity while the files change stage between pages, in both
//!   directions, returns every record once, in identity order.
//! - A full page opens only the files that can hold its rows; a page that
//!   does not reach the present never reads a write-ahead file's tail.
//! - Under a budget that lets each call read one wave, the calls' parts join
//!   without gap or overlap and their rows are the rows of one call.
//! - A call stopped at its budget with a full page and a file unread loses
//!   no row to the calls chained from it.
//! - A walk that counts ([`RowsWalk::counting`]) gives, for the part each
//!   call covers, what `stats` counts over that part, and the parts of a
//!   question add up to one count; also when the walk stops because it keeps
//!   as much as it may.
//! - A `suggest` stopped inside a later part of a file does not give its list
//!   as the window's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use file_registry::{FileId, Identity, InstanceId, MachineId, TimestampNs};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use sfsq::logs::{
    Direction, FileDesc, FileKind, FileSource, IndexedPart, KeyValues, LogsFilter, RecordId,
    RowsAnchor, RowsCounts, RowsPage, RowsQuery, RowsWalk, Stats, StatsQuery, SuggestWalk,
    Suggestions, TailPart, TimelineAsk,
};
use tokio_util::sync::CancellationToken;

const NS: i64 = 1_000_000_000;
const T0: i64 = 1_700_000_000 * NS + 123_456_789;
const MIN_ENTRIES: u64 = 40;
const HEADER: u64 = wal::HEADER_SIZE as u64;

fn kv(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(Value::StringValue(value.to_owned())),
        }),
        key_strindex: 0,
    }
}

fn identity(instance: u128) -> Identity {
    Identity::new(
        MachineId::new(uuid::Uuid::from_u128(0x5151)).unwrap(),
        InstanceId::new(uuid::Uuid::from_u128(instance)).unwrap(),
    )
}

/// One written WAL: its path, identity, its records' times by number, and
/// its frames' end offsets.
struct Wal {
    path: PathBuf,
    file: FileId,
    times: Vec<i64>,
    frame_ends: Vec<u64>,
}

/// Write `frames` (the times of each frame's records) as a flattened logs
/// WAL under `dir`. Each record carries its number in `attributes.n` and,
/// when `marked(n)`, `attributes.rare`.
fn write_wal(
    dir: &Path,
    instance: u128,
    frames: &[Vec<i64>],
    marked: &dyn Fn(usize) -> bool,
) -> Wal {
    let mut writer = wal::Writer::new(
        dir,
        wal::Config::default(),
        Arc::new(wal::SeqAllocator::ephemeral(0)),
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: ng_flatten::LOG_FRAME_PAYLOAD_FORMAT,
        },
        identity(instance),
    )
    .unwrap();

    let mut times = Vec::new();
    for frame in frames {
        let mut log_records = Vec::new();
        for &ts in frame {
            let n = times.len();
            let mut attributes = vec![kv("n", &n.to_string())];
            if marked(n) {
                attributes.push(kv("rare", "yes"));
            }
            log_records.push(LogRecord {
                time_unix_nano: ts as u64,
                body: Some(AnyValue {
                    value: Some(Value::StringValue("x".to_owned())),
                }),
                attributes,
                ..LogRecord::default()
            });
            times.push(ts);
        }
        let request = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource {
                    attributes: vec![kv("service.name", "svc")],
                    ..Resource::default()
                }),
                scope_logs: vec![ScopeLogs {
                    log_records,
                    ..ScopeLogs::default()
                }],
                ..ResourceLogs::default()
            }],
        };
        let (flattened, _) = ng_flatten::flatten_log_request(request);
        writer
            .write_frame(
                0,
                &[],
                &ng_flatten::encode_log_frame(&flattened).unwrap(),
                wal::FrameMeta {
                    entry_count: frame.len(),
                    ingestion_ns: TimestampNs(1),
                    log_ts_range: None,
                },
            )
            .unwrap();
    }
    writer.shutdown_all().unwrap();

    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|x| x == "wal") {
            paths.push(path);
        }
    }
    assert_eq!(paths.len(), 1, "one WAL file");
    let path = paths.pop().unwrap();
    let file = FileId::parse(&path).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    let mut frame_ends = Vec::new();
    for frame in wal::scan_frame_boundaries(&path, wal::FrameRange::new(HEADER, len)).unwrap() {
        frame_ends.push(frame.end_offset);
    }
    Wal {
        path,
        file,
        times,
        frame_ends,
    }
}

impl Wal {
    /// Every record's identity, with its number, in identity order.
    fn expected(&self) -> Vec<(RecordId, u32)> {
        let mut seen: BTreeMap<i64, u32> = BTreeMap::new();
        let mut out = Vec::new();
        for (n, &ts) in self.times.iter().enumerate() {
            let rank = seen.entry(ts).or_insert(0);
            out.push((
                RecordId {
                    timestamp_ns: ts,
                    file: self.file,
                    rank: *rank,
                },
                n as u32,
            ));
            *rank += 1;
        }
        out.sort();
        out
    }

    /// The description of the file: its whole time range in seconds.
    fn desc(&self, sealed: bool) -> FileDesc {
        let min = *self.times.iter().min().unwrap();
        let max = *self.times.iter().max().unwrap();
        FileDesc {
            id: self.file,
            min_s: (min / NS) as u32,
            max_s: (max / NS) as u32,
            kind: if sealed {
                FileKind::Sealed
            } else {
                FileKind::Wal
            },
        }
    }

    /// The file at a stage: with all frames durable, its first `chunks`
    /// complete chunks indexed and the rest a tail; or sealed (`None`) into
    /// `sealed_dir`.
    fn source(&self, chunks: Option<usize>, sealed_dir: &Path) -> FileSource {
        let end = *self.frame_ends.last().unwrap();
        let Some(chunks) = chunks else {
            let path = sealed_dir.join(self.file.to_filename("sfst"));
            if !path.exists() {
                ng_index::index_logs_file(&self.path, &path, &ng_index::Metrics::new()).unwrap();
            }
            let summary = sfst::IndexReader::open(&std::fs::read(&path).unwrap())
                .unwrap()
                .summary()
                .clone();
            return FileSource {
                file: self.desc(true),
                indexed: vec![IndexedPart {
                    summary,
                    source: sfsq::Source::File(path),
                }],
                tail: None,
            };
        };
        let boundaries =
            wal::scan_frame_boundaries(&self.path, wal::FrameRange::new(HEADER, end)).unwrap();
        let mut complete = wal::prefix::chunk_boundaries(&boundaries, HEADER, MIN_ENTRIES);
        complete.truncate(chunks);
        let mut indexed = Vec::new();
        for chunk in &complete {
            let (summary, bytes) = ng_index::index_logs_range(&self.path, chunk.range).unwrap();
            indexed.push(IndexedPart {
                summary,
                source: sfsq::Source::Memory(Arc::new(bytes)),
            });
        }
        let tail_begin = wal::prefix::tail_start(&complete, HEADER);
        FileSource {
            file: self.desc(false),
            indexed,
            tail: (tail_begin < end).then(|| TailPart {
                path: self.path.clone(),
                range: wal::FrameRange::new(tail_begin, end),
                file: Arc::new(std::fs::File::open(&self.path).unwrap()),
            }),
        }
    }
}

/// The plan of a window, with `rare` as the one condition when asked.
fn plan(window: &std::ops::Range<u32>, rare: bool) -> sfsq::logs::FilterPlan {
    let mut conditions = Vec::new();
    if rare {
        conditions.push(sfsq::logs::Condition {
            key: "attributes.rare".to_string(),
            operator: sfsq::logs::Operator::In(vec![Some("yes".to_string())]),
        });
    }
    LogsFilter {
        after: i64::from(window.start),
        before: i64::from(window.end),
        conditions,
        text: None,
    }
    .plan()
    .unwrap()
}

/// One call: the walk over `files`, each read as `source` gives it, wave by
/// wave; with `one_wave`, only the first wave (a budget that is used at
/// once). Returns the page and every file handed out.
fn call(
    files: &[FileDesc],
    source: &dyn Fn(usize) -> FileSource,
    query: RowsQuery,
    one_wave: bool,
) -> (RowsPage, Vec<usize>) {
    let mut walk = RowsWalk::new(files, query);
    let mut handed = Vec::new();
    loop {
        let wave = walk.next_wave(4);
        if wave.is_empty() {
            break;
        }
        handed.extend(wave.iter().copied());
        let mut sources = Vec::new();
        for &i in &wave {
            sources.push((i, source(i)));
        }
        walk.read_wave(sources, &[], None, &CancellationToken::new())
            .unwrap();
        if one_wave {
            break;
        }
    }
    (walk.finish(files).unwrap(), handed)
}

/// The times of the frames of a WAL: most records at `T0`, others a
/// nanosecond later, a second earlier (late), a second later, or unique.
fn busy_frames(seed: u64) -> Vec<Vec<i64>> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let mut frames = Vec::new();
    let mut i = 0;
    for _ in 0..30 {
        let len = 7 + next() % 17;
        let mut frame = Vec::new();
        for _ in 0..len {
            frame.push(match next() % 20 {
                0..=10 => T0,
                11..=13 => T0 + 1,
                14..=15 => T0 - NS,
                16..=17 => T0 + NS,
                _ => T0 + 2 * NS + i,
            });
            i += 1;
        }
        frames.push(frame);
    }
    frames
}

fn number(row: &sfsq::logs::LogRow) -> u32 {
    for (key, value) in &row.fields {
        if key == "attributes.n" {
            return value.parse().unwrap();
        }
    }
    panic!("every record carries its number");
}

#[test]
fn pages_return_every_row_once_while_files_change_stage() {
    pages_return_every_row_once();
}

/// The same walk over files whose timestamps are framed in blocks of five
/// rows, which runs of one time cross.
#[test]
fn pages_return_every_row_once_over_framed_timestamps() {
    sfst::with_time_block_rows(5, pages_return_every_row_once);
}

fn pages_return_every_row_once() {
    let dir = tempfile::tempdir().unwrap();
    let never = |_: usize| false;
    let a = write_wal(&dir.path().join("a"), 0xa1, &busy_frames(4), &never);
    let b = write_wal(&dir.path().join("b"), 0xb2, &busy_frames(5), &never);
    assert_eq!(a.file.seq, b.file.seq, "the fixture repeats the sequence");
    let sealed_dir = dir.path().join("sealed");
    std::fs::create_dir_all(&sealed_dir).unwrap();
    let window = (T0 / NS - 5) as u32..(T0 / NS + 200) as u32;

    let mut expected = a.expected();
    expected.extend(b.expected());
    expected.sort();
    let mut backward = expected.clone();
    backward.reverse();
    let expected = BTreeMap::from([
        (("forward", true), expected.clone()),
        (("forward", false), expected),
        (("backward", true), backward.clone()),
        (("backward", false), backward),
    ]);

    // A stage per page: all tail, one more chunk indexed at a time, sealed;
    // the two files at different paces.
    let stage = |page: usize, pace: usize| -> Option<usize> {
        let chunks = page / pace;
        (chunks <= 12).then_some(chunks)
    };

    // Each way of continuing: by the last row's id as the anchor, and as the
    // ledger continues with `next` alone (the identity the call starts after,
    // over the window still to read).
    let mut walked = BTreeMap::new();
    for (name, direction) in [
        ("forward", Direction::Forward),
        ("backward", Direction::Backward),
    ] {
        for by_anchor in [true, false] {
            let mut rows: Vec<(RecordId, u32)> = Vec::new();
            let mut anchor = None;
            let mut after = None;
            let mut call_window = window.clone();
            // A record per page at least: more pages than records is a walk
            // that stopped moving.
            for page in 0..1_000 {
                let (stage_a, stage_b) = (stage(page, 2), stage(page, 3));
                let files = vec![a.desc(stage_a.is_none()), b.desc(stage_b.is_none())];
                let source = |i: usize| match i {
                    0 => a.source(stage_a, &sealed_dir),
                    _ => b.source(stage_b, &sealed_dir),
                };
                let query = RowsQuery {
                    plan: plan(&window, false),
                    window: call_window.clone(),
                    direction,
                    anchor,
                    after,
                    limit: 9,
                };
                let (got, _) = call(&files, &source, query, false);
                for row in &got.rows {
                    rows.push((row.id, number(row)));
                }
                if got.complete {
                    break;
                }
                assert!(
                    !got.rows.is_empty(),
                    "{name}: a page without rows did not end the walk"
                );
                let last = got.rows.last().unwrap().id;
                if by_anchor {
                    anchor = Some(RowsAnchor::Id {
                        id: last,
                        inclusive: false,
                    });
                } else {
                    after = Some(last);
                    call_window = match direction {
                        Direction::Backward => window.start..got.covered.start,
                        Direction::Forward => got.covered.end..window.end,
                    };
                }
            }
            walked.insert((name, by_anchor), rows);
        }
    }
    assert_eq!(walked, expected);
}

/// Twenty sealed files of one minute each, in sequence, 50 records each at
/// whole seconds; and a write-ahead file at the present whose bytes do not
/// exist, so that reading it fails.
struct Minutes {
    files: Vec<FileDesc>,
    wals: Vec<Wal>,
    dir: tempfile::TempDir,
}

const MINUTE0: i64 = 1_700_000_000;

fn minutes() -> Minutes {
    let dir = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    let mut wals = Vec::new();
    for k in 0..20 {
        let mut frame = Vec::new();
        for s in 0..50 {
            frame.push((MINUTE0 + 60 * k + s) * NS);
        }
        // One record in ten carries the rare value.
        let wal = write_wal(
            &dir.path().join(format!("m{k}")),
            0x100 + k as u128,
            &[frame],
            &|n| n % 10 == 3,
        );
        files.push(wal.desc(true));
        wals.push(wal);
    }
    let present = (MINUTE0 + 60 * 30) * NS;
    files.push(FileDesc {
        id: FileId::new(identity(0x999), 0, 1, 0),
        min_s: (present / NS) as u32,
        max_s: (present / NS) as u32 + 30,
        kind: FileKind::Wal,
    });
    Minutes { files, wals, dir }
}

impl Minutes {
    fn source(&self, i: usize) -> FileSource {
        match self.wals.get(i) {
            Some(wal) => wal.source(None, self.dir.path()),
            None => FileSource {
                file: self.files[i].clone(),
                indexed: Vec::new(),
                tail: Some(TailPart {
                    path: self.dir.path().join("missing.wal"),
                    range: wal::FrameRange::new(HEADER, HEADER + 100),
                    file: Arc::new(
                        std::fs::File::create(self.dir.path().join("missing.wal")).unwrap(),
                    ),
                }),
            },
        }
    }
}

#[test]
fn a_full_page_opens_only_the_files_that_can_hold_its_rows() {
    let m = minutes();
    let window = MINUTE0 as u32..(MINUTE0 + 60 * 31) as u32;
    let at = |minute: i64, second: i64| {
        Some(RowsAnchor::Time {
            ns: (MINUTE0 + 60 * minute + second) * NS,
            inclusive: false,
        })
    };

    // Per case: the direction, the anchor, the limit; and the files opened,
    // the rows, the failures, and whether the present was handed out.
    type Opened = (usize, usize, usize, bool);
    let cases: BTreeMap<&str, (Direction, Option<RowsAnchor>, usize, Opened)> = BTreeMap::from([
        (
            "backward from minute 10, one file fills the page",
            (Direction::Backward, at(10, 40), 10, (1, 10, 0, false)),
        ),
        (
            "backward from minute 10, the page needs two files",
            (Direction::Backward, at(10, 40), 60, (2, 60, 0, false)),
        ),
        (
            "forward from minute 5",
            (Direction::Forward, at(5, 0), 10, (1, 10, 0, false)),
        ),
        (
            "forward from the window's start",
            (Direction::Forward, None, 10, (1, 10, 0, false)),
        ),
    ]);
    for (name, (direction, anchor, limit, expected)) in cases {
        let query = RowsQuery {
            plan: plan(&window, false),
            window: window.clone(),
            direction,
            anchor,
            after: None,
            limit,
        };
        let (page, handed) = call(&m.files, &|i| m.source(i), query, false);
        let present = m.files.len() - 1;
        assert_eq!(
            (
                page.opened,
                page.rows.len(),
                page.failed.len(),
                handed.contains(&present)
            ),
            expected,
            "{name}"
        );
    }

    // A page that reaches the present reads the write-ahead file there.
    let query = RowsQuery {
        plan: plan(&window, false),
        window: window.clone(),
        direction: Direction::Backward,
        anchor: None,
        after: None,
        limit: 10,
    };
    let (page, _) = call(&m.files, &|i| m.source(i), query, false);
    assert_eq!(page.failed.len(), 1, "the present's file was read");
}

#[test]
fn under_a_tiny_budget_the_parts_of_a_question_join() {
    let m = minutes();
    // The present's file is outside this window.
    let window = MINUTE0 as u32..(MINUTE0 + 60 * 20) as u32;
    for direction in [Direction::Backward, Direction::Forward] {
        let query = |window: std::ops::Range<u32>, anchor| RowsQuery {
            plan: plan(&window, true),
            window,
            direction,
            anchor,
            after: None,
            limit: 500,
        };
        let (whole, _) = call(
            &m.files,
            &|i| m.source(i),
            query(window.clone(), None),
            false,
        );
        assert!(whole.complete);
        assert_eq!(whole.rows.len(), 100, "five rare records per file");

        let mut rows = Vec::new();
        let mut parts = Vec::new();
        let mut call_window = window.clone();
        let mut anchor = None;
        for _ in 0..100 {
            let (page, _) = call(
                &m.files,
                &|i| m.source(i),
                query(call_window.clone(), anchor),
                true,
            );
            for row in &page.rows {
                rows.push(row.id);
                anchor = Some(RowsAnchor::Id {
                    id: row.id,
                    inclusive: false,
                });
            }
            parts.push((page.covered.clone(), page.complete));
            if page.complete {
                break;
            }
            let narrower = match direction {
                Direction::Backward => window.start..page.covered.start,
                Direction::Forward => page.covered.end..window.end,
            };
            assert!(
                narrower.end - narrower.start < call_window.end - call_window.start,
                "{direction:?}: a call did not cover anything"
            );
            call_window = narrower;
        }

        // One file per call: the parts are the minutes, in the page's
        // direction, and only the last is complete.
        let mut expected = Vec::new();
        for k in 0..20u32 {
            let start = MINUTE0 as u32 + 60 * k;
            // A file holds seconds 0 to 49 of its minute: backward, a part
            // ends past its file's newest second; forward, at the next
            // file's oldest.
            let covered = match direction {
                Direction::Backward if k == 0 => window.start..start + 50,
                Direction::Backward if k == 19 => start - 10..window.end,
                Direction::Backward => start - 10..start + 50,
                Direction::Forward if k == 19 => start..window.end,
                Direction::Forward => start..start + 60,
            };
            expected.push((covered, false));
        }
        if direction == Direction::Backward {
            expected.reverse();
        }
        expected.last_mut().unwrap().1 = true;
        assert_eq!(parts, expected, "{direction:?}");

        let mut whole_ids = Vec::new();
        for row in &whole.rows {
            whole_ids.push(row.id);
        }
        assert_eq!(rows, whole_ids, "{direction:?}");
    }
}

/// Flip the first byte of every chunk of the sealed file at `path` whose id
/// starts with `prefix`, so that reading it fails its checksum.
fn damage(path: &Path, prefix: &[u8; 2]) {
    let mut bytes = std::fs::read(path).unwrap();
    let num_chunks = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let mut offsets = Vec::new();
    let toc =
        chunk_file::Toc::parse(&bytes, chunk_file::container::HEADER_SIZE, num_chunks).unwrap();
    for chunk in toc.iter() {
        if chunk.id[..2] == prefix[..] {
            offsets.push(chunk.offset as usize);
        }
    }
    assert!(!offsets.is_empty(), "the file has a chunk {prefix:?}");
    for offset in offsets {
        bytes[offset] ^= 0xff;
    }
    std::fs::write(path, bytes).unwrap();
}

/// A file whose rows cannot be read once the walk chose them (its stream
/// batches, or the dictionary of its high-class field, fail their
/// checksums) leaves the page, which names it and holds the other files'
/// rows in order; the question moves past it to its end, and its parts join.
#[test]
fn a_file_whose_rows_cannot_be_read_leaves_the_page() {
    // Five sealed files of a minute each, 1,200 records over seconds 0 to 3:
    // `attributes.n` is high-class in each, and a second holds more rows
    // than a page.
    let make = || {
        let dir = tempfile::tempdir().unwrap();
        let mut wals = Vec::new();
        for k in 0..5 {
            let mut frame = Vec::new();
            for r in 0..1_200 {
                frame.push((MINUTE0 + 60 * k + r / 300) * NS + r % 300);
            }
            wals.push(write_wal(
                &dir.path().join(format!("m{k}")),
                0x200 + k as u128,
                &[frame],
                &|_| false,
            ));
        }
        for wal in &wals {
            wal.source(None, dir.path());
        }
        (dir, wals)
    };
    const BROKEN: usize = 2;
    let window = MINUTE0 as u32..(MINUTE0 + 60 * 5) as u32;

    let mut walked = BTreeMap::new();
    let mut expected = BTreeMap::new();
    for chunk in [b"SB", b"HF"] {
        let (dir, wals) = make();
        damage(
            &dir.path().join(wals[BROKEN].file.to_filename("sfst")),
            chunk,
        );
        let files: Vec<FileDesc> = wals.iter().map(|w| w.desc(true)).collect();
        let mut readable = Vec::new();
        for (k, wal) in wals.iter().enumerate() {
            if k != BROKEN {
                readable.extend(wal.expected().into_iter().map(|(id, _)| id));
            }
        }
        readable.sort();
        for direction in [Direction::Backward, Direction::Forward] {
            let name = (
                String::from_utf8_lossy(chunk).to_string(),
                direction == Direction::Forward,
            );
            let mut want = readable.clone();
            if direction == Direction::Backward {
                want.reverse();
            }
            // The rows, the files named, whether the parts joined, and whether
            // the question ended.
            expected.insert(name.clone(), (want, vec![BROKEN], true, true));

            let mut rows = Vec::new();
            let mut named = Vec::new();
            let mut joined = true;
            let mut ended = false;
            let mut after = None;
            let mut call_window = window.clone();
            // A page moves at least one identity: more calls than records is
            // a walk that stopped moving.
            for _ in 0..6_000 {
                let query = RowsQuery {
                    plan: plan(&window, false),
                    window: call_window.clone(),
                    direction,
                    anchor: None,
                    after,
                    limit: 100,
                };
                let (page, _) = call(&files, &|i| wals[i].source(None, dir.path()), query, false);
                for row in &page.rows {
                    rows.push(row.id);
                }
                for (i, _) in &page.rows_failed {
                    if !named.contains(i) {
                        named.push(*i);
                    }
                }
                let reaches = match direction {
                    Direction::Backward => page.covered.end == call_window.end,
                    Direction::Forward => page.covered.start == call_window.start,
                };
                joined &= reaches;
                if page.complete {
                    ended = true;
                    break;
                }
                after = page.ends_at;
                call_window = match direction {
                    Direction::Backward => window.start..page.covered.start,
                    Direction::Forward => page.covered.end..window.end,
                };
            }
            walked.insert(name, (rows, named, joined, ended));
        }
    }
    assert_eq!(walked, expected);
}

/// A call that stops at its budget once its page is full, with a file still
/// unread, loses no row: the calls chained from it return the rows of one
/// call, and no call's part holds a row that was not returned. Files skipped
/// as beyond the page's boundary were not read for the rows past the page's
/// last one, so the part must not reach past that row.
#[test]
fn a_budget_stop_with_a_full_page_loses_no_row() {
    const T: i64 = 1_700_000_000;
    let window = T as u32..(T + 200) as u32;
    // Per file: its records' seconds after `T`, and whether each carries the
    // rare value. Backward as written; forward mirrored within the window.
    // In walk order: the file that fills the page; one that gives the row
    // that makes the boundary; one skipped as beyond the boundary, holding a
    // rare row (60) nearer the anchor than the last file's; one never read.
    let layout: [&[(i64, bool)]; 4] = [
        &[(102, true), (102, true), (102, true)],
        &[(10, true), (101, false)],
        &[(40, false), (60, true), (100, false)],
        &[(5, false), (45, true)],
    ];

    let mut walked = BTreeMap::new();
    let mut expected = BTreeMap::new();
    for direction in [Direction::Backward, Direction::Forward] {
        let dir = tempfile::tempdir().unwrap();
        let mut wals = Vec::new();
        for (k, records) in layout.iter().enumerate() {
            let mut frame = Vec::new();
            for (second, _) in records.iter() {
                let second = match direction {
                    Direction::Backward => *second,
                    Direction::Forward => 200 - *second,
                };
                frame.push((T + second) * NS);
            }
            wals.push(write_wal(
                &dir.path().join(format!("f{k}")),
                0x300 + k as u128,
                &[frame],
                &|n| records[n].1,
            ));
        }
        let files: Vec<FileDesc> = wals.iter().map(|w| w.desc(true)).collect();
        let source = |i: usize| wals[i].source(None, dir.path());
        let query = |window: std::ops::Range<u32>, after, limit| RowsQuery {
            plan: plan(&window, true),
            window,
            direction,
            anchor: None,
            after,
            limit,
        };
        let second = |id: &RecordId| id.timestamp_ns / NS - T;

        let (whole, _) = call(&files, &source, query(window.clone(), None, 100), false);
        assert!(whole.complete, "{direction:?}");
        let mut all = Vec::new();
        for row in &whole.rows {
            all.push((second(&row.id), row.id));
        }

        // The first call: the deadline passes in the second wave, after the
        // file that is skipped and before the last file starts.
        let mut walk = RowsWalk::new(&files, query(window.clone(), None, 3));
        let cancel = CancellationToken::new();
        assert_eq!(walk.next_wave(4), [0], "{direction:?}");
        walk.read_wave(vec![(0, source(0))], &[], None, &cancel)
            .unwrap();
        assert!(walk.leading_read(), "{direction:?}");
        assert_eq!(walk.next_wave(4), [1, 2, 3], "{direction:?}");
        walk.read_wave(vec![(1, source(1))], &[], None, &cancel)
            .unwrap();
        walk.read_wave(vec![(2, source(2))], &[], None, &cancel)
            .unwrap();
        let mut page = walk.finish(&files).unwrap();
        assert_eq!(page.opened, 2, "{direction:?}: the third file was skipped");

        // Then the calls `next` chains, each without a budget. Per call: the
        // rows of the question in its part, and those of them returned so far.
        let mut rows = Vec::new();
        let mut stated: Vec<Vec<i64>> = Vec::new();
        let mut returned: Vec<Vec<i64>> = Vec::new();
        let mut after = None;
        for _ in 0..10 {
            for row in &page.rows {
                rows.push((second(&row.id), row.id));
            }
            let in_part = |(_, id): &&(i64, RecordId)| {
                page.covered.contains(&((id.timestamp_ns / NS) as u32))
            };
            stated.push(all.iter().filter(in_part).map(|r| r.0).collect());
            returned.push(rows.iter().filter(in_part).map(|r| r.0).collect());
            if page.complete {
                break;
            }
            after = page.ends_at.or(after);
            let rest = match direction {
                Direction::Backward => window.start..page.covered.start,
                Direction::Forward => page.covered.end..window.end,
            };
            page = call(&files, &source, query(rest, after, 3), false).0;
        }
        assert!(page.complete, "{direction:?}: the question ended");

        walked.insert(direction == Direction::Forward, (rows, returned));
        expected.insert(direction == Direction::Forward, (all, stated));
    }
    assert_eq!(walked, expected);
}

// ---------------------------------------------------------------------------
// The counts of a walk against `stats` (`sfsq::logs::StatsRun`)
// ---------------------------------------------------------------------------

/// What the walks below count: a timeline by `by`, and the values of the key
/// the query has its condition on, of a key of many values and of one of one.
fn counts(by: Option<&str>) -> RowsCounts {
    RowsCounts {
        timeline: Some(TimelineAsk {
            step: 7,
            origin: 3,
            by: by.map(str::to_string),
        }),
        values: vec![
            "attributes.rare".to_string(),
            "attributes.n".to_string(),
            "resource.attributes.service.name".to_string(),
        ],
        by_limit: 100_000,
        values_limit: 100_000,
    }
}

/// What `stats` counts over `part`: `count` over the files that overlap it.
fn stats_of(
    files: &[FileDesc],
    source: &dyn Fn(usize) -> FileSource,
    plan: &sfsq::logs::FilterPlan,
    part: &std::ops::Range<u32>,
    counts: &RowsCounts,
) -> Stats {
    let mut sources = Vec::new();
    for (i, file) in files.iter().enumerate() {
        if file_registry::range_overlaps(part, file.min_s, file.max_s) {
            sources.push((i, source(i)));
        }
    }
    let query = StatsQuery {
        plan: plan.clone(),
        part: part.clone(),
        timeline: counts.timeline.clone(),
        values: counts.values.clone(),
        by_limit: counts.by_limit,
        values_limit: counts.values_limit,
    };
    let mut run = sfsq::logs::StatsRun::new(query);
    // In two parts: a call hands its files over in as many as it likes.
    let rest = sources.split_off(sources.len() / 2);
    for part in [rest, sources] {
        run.read(part, &CancellationToken::new()).unwrap();
    }
    run.finish()
}

/// A part of a question: what was counted over it.
type Counted = (std::ops::Range<u32>, Stats);

/// One counting call over `window`, as [`call`]: its page, and the counts of
/// the part the page covers.
fn counting_call(
    files: &[FileDesc],
    source: &dyn Fn(usize) -> FileSource,
    plan: &sfsq::logs::FilterPlan,
    window: std::ops::Range<u32>,
    limit: usize,
    counts: &RowsCounts,
    one_wave: bool,
) -> (RowsPage, Stats) {
    let mut walk = RowsWalk::counting(files, plan.clone(), window, limit, counts.clone());
    let cancel = CancellationToken::new();
    loop {
        let wave = walk.next_wave(4);
        if wave.is_empty() {
            break;
        }
        let mut sources = Vec::new();
        for &i in &wave {
            sources.push((i, source(i)));
        }
        walk.read_wave(sources, &[], None, &cancel).unwrap();
        if one_wave {
            break;
        }
    }
    let mut page = walk.finish(files).unwrap();
    let stats = page.count(&cancel).unwrap().expect("the walk counts");
    assert!(page.count(&cancel).unwrap().is_none(), "counted once");
    (page, stats)
}

/// A question asked as the operation will ask it: counting calls while a
/// call stops at its budget, each over the window the call before left;
/// once a call's page is full, the rest of the window by `stats`. Returns
/// what the calls counted and what `stats` counts over the same parts.
fn counted_question(
    files: &[FileDesc],
    source: &dyn Fn(usize) -> FileSource,
    plan: &sfsq::logs::FilterPlan,
    window: &std::ops::Range<u32>,
    limit: usize,
    counts: &RowsCounts,
    one_wave: bool,
) -> (Vec<Counted>, Vec<Counted>) {
    let mut got = Vec::new();
    let mut expected = Vec::new();
    let mut call_window = window.clone();
    for _ in 0..1_000 {
        let (page, stats) = counting_call(
            files,
            source,
            plan,
            call_window.clone(),
            limit,
            counts,
            one_wave,
        );
        assert_eq!(page.covered.end, call_window.end, "the parts join");
        expected.push((
            page.covered.clone(),
            stats_of(files, source, plan, &page.covered, counts),
        ));
        got.push((page.covered.clone(), stats));
        if page.complete {
            return (got, expected);
        }
        let rest = window.start..page.covered.start;
        if !page.budget_stopped {
            // The page is full: the list goes on by `rows`, the count by
            // `stats` over what is left.
            let stats = stats_of(files, source, plan, &rest, counts);
            got.push((rest.clone(), stats.clone()));
            expected.push((rest, stats));
            return (got, expected);
        }
        assert!(
            rest.end - rest.start < call_window.end - call_window.start,
            "a call covered nothing"
        );
        call_window = rest;
    }
    panic!("the question did not end");
}

/// What the parts of a question add up to: per slot of the grid its count
/// and its breakdown; per key its matches, those without the key, and its
/// counts by value.
#[derive(Debug, Default, PartialEq, Eq)]
struct Added {
    slots: BTreeMap<i64, (u64, BTreeMap<Option<String>, u64>)>,
    keys: BTreeMap<String, (u64, u64, BTreeMap<String, u64>)>,
}

fn add_up(parts: &[Counted], counts: &RowsCounts) -> Added {
    let ask = counts.timeline.as_ref().unwrap();
    let mut added = Added::default();
    for (_, stats) in parts {
        let timeline = stats.timeline.as_ref().unwrap();
        assert_eq!(timeline.uncounted, None, "every file counts the field");
        for bucket in &timeline.buckets {
            let k = (i64::from(bucket.start) - ask.origin).div_euclid(i64::from(ask.step));
            let slot = added.slots.entry(k).or_default();
            slot.0 += bucket.count;
            for (i, count) in &bucket.by {
                *slot.1.entry(timeline.series[*i].clone()).or_insert(0) += count;
            }
        }
        for values in &stats.values {
            let KeyValues::Counted {
                key,
                matches,
                null,
                values,
                uncounted: None,
                ..
            } = values
            else {
                panic!("every file counts the key: {values:?}");
            };
            let entry = added.keys.entry(key.clone()).or_default();
            entry.0 += matches;
            entry.1 += null;
            for (value, count) in values {
                *entry.2.entry(value.clone()).or_insert(0) += count;
            }
        }
    }
    added
}

/// For every way a question is asked below: the counts of each call equal
/// what `stats` counts over the part the call covers, and the parts add up
/// to one `stats` call over the window.
#[test]
fn a_walk_counts_what_stats_counts_over_each_part() {
    let m = minutes();
    // The present's file, which cannot be read, is outside this window.
    let minutes_window = MINUTE0 as u32..(MINUTE0 + 60 * 20) as u32;

    let dir = tempfile::tempdir().unwrap();
    let never = |_: usize| false;
    let third = |n: usize| n.is_multiple_of(3);
    let a = write_wal(&dir.path().join("a"), 0xa1, &busy_frames(4), &third);
    let b = write_wal(&dir.path().join("b"), 0xb2, &busy_frames(5), &never);
    let sealed_dir = dir.path().join("sealed");
    std::fs::create_dir_all(&sealed_dir).unwrap();
    let busy_window = (T0 / NS - 5) as u32..(T0 / NS + 200) as u32;

    // Per scenario: the files, how each is read, the window.
    type Read<'a> = Box<dyn Fn(usize) -> FileSource + 'a>;
    let mut scenarios: Vec<(String, Vec<FileDesc>, Read, std::ops::Range<u32>)> = vec![(
        "twenty sealed minutes".to_string(),
        m.files[..20].to_vec(),
        Box::new(|i| m.source(i)),
        minutes_window,
    )];
    // Two files of the same seconds: all tail, chunks and a tail, sealed.
    for (stage, chunks_a, chunks_b) in [
        ("tails", Some(0), Some(0)),
        ("chunks and tails", Some(3), Some(5)),
        ("a tail and a sealed file", Some(1), None),
        ("sealed", None, None),
    ] {
        let (a, b, sealed_dir) = (&a, &b, &sealed_dir);
        scenarios.push((
            format!("two busy files: {stage}"),
            vec![a.desc(chunks_a.is_none()), b.desc(chunks_b.is_none())],
            Box::new(move |i| match i {
                0 => a.source(chunks_a, sealed_dir),
                _ => b.source(chunks_b, sealed_dir),
            }),
            busy_window.clone(),
        ));
    }

    let mut checked = 0;
    let mut counted_parts = 0;
    for (name, files, source, window) in &scenarios {
        for rare in [true, false] {
            let plan = plan(window, rare);
            for by in [None, Some("attributes.rare"), Some("attributes.n")] {
                let counts = counts(by);
                let whole = vec![(
                    window.clone(),
                    stats_of(files, source, &plan, window, &counts),
                )];
                // To the end in one call; a page that fills; a wave per call.
                for (limit, one_wave) in [(100_000, false), (7, false), (500, true), (7, true)] {
                    let at = format!("{name}: rare {rare}, by {by:?}, limit {limit}, {one_wave}");
                    let (got, expected) =
                        counted_question(files, source, &plan, window, limit, &counts, one_wave);
                    assert_eq!(got, expected, "{at}");
                    assert_eq!(add_up(&got, &counts), add_up(&whole, &counts), "{at}");
                    checked += 1;
                    for (_, stats) in &got {
                        // The first key is the condition's: its matches are
                        // the records of the part.
                        let KeyValues::Counted { matches, .. } = &stats.values[0] else {
                            panic!("{at}: counted");
                        };
                        if *matches > 0 {
                            counted_parts += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(checked, scenarios.len() * 2 * 3 * 4);
    // The equalities are not held by parts without records alone.
    assert!(
        counted_parts > checked,
        "{counted_parts} parts hold records"
    );
}

/// The four files of [`a_budget_stop_with_a_full_page_loses_no_row`], read
/// file by file in walk order and stopped before each file in turn: whatever
/// the page then covers, the walk counts what `stats` counts over it. A file
/// skipped as beyond the page's boundary is not counted, so the part must
/// not reach its records.
#[test]
fn a_walk_stopped_before_any_file_counts_the_part_it_covers() {
    const T: u32 = 1_700_000_000;
    let window = T..T + 200;
    let layout: [&[(i64, bool)]; 4] = [
        &[(102, true), (102, true), (102, true)],
        &[(10, true), (101, false)],
        &[(40, false), (60, true), (100, false)],
        &[(5, false), (45, true)],
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut wals = Vec::new();
    for (k, records) in layout.iter().enumerate() {
        let mut frame = Vec::new();
        for (second, _) in records.iter() {
            frame.push((i64::from(T) + second) * NS);
        }
        wals.push(write_wal(
            &dir.path().join(format!("f{k}")),
            0x300 + k as u128,
            &[frame],
            &|n| records[n].1,
        ));
    }
    let files: Vec<FileDesc> = wals.iter().map(|w| w.desc(true)).collect();
    let source = |i: usize| wals[i].source(None, dir.path());
    let plan = plan(&window, true);
    let counts = counts(Some("attributes.n"));
    let cancel = CancellationToken::new();

    // Per limit and number of files offered before the stop: the seconds
    // after `T` where the covered part starts. With a page of three rows the
    // second file gives the row that makes the boundary, and the third is
    // skipped as beyond it.
    let starts: BTreeMap<(usize, usize), u32> = BTreeMap::from([
        ((3, 1), 102),
        ((3, 2), 103),
        ((3, 3), 103),
        ((3, 4), 103),
        ((100, 1), 102),
        ((100, 2), 101),
        ((100, 3), 46),
        ((100, 4), 0),
    ]);
    let mut got = BTreeMap::new();
    let mut expected = BTreeMap::new();
    for (&(limit, stop), &start) in &starts {
        let mut walk =
            RowsWalk::counting(&files, plan.clone(), window.clone(), limit, counts.clone());
        let mut offered = 0;
        'walk: loop {
            let wave = walk.next_wave(4);
            if wave.is_empty() {
                break;
            }
            for i in wave {
                if offered == stop {
                    break 'walk;
                }
                walk.read_wave(vec![(i, source(i))], &[], None, &cancel)
                    .unwrap();
                offered += 1;
            }
        }
        let mut page = walk.finish(&files).unwrap();
        let stats = page.count(&cancel).unwrap().unwrap();
        got.insert((limit, stop), (page.covered.clone(), stats));
        let covered = T + start..T + 200;
        let stats = stats_of(&files, &source, &plan, &covered, &counts);
        expected.insert((limit, stop), (covered, stats));
    }
    assert_eq!(got, expected);
}

/// More files than a walk that counts may keep the matches of, each with
/// two records a second apart; in every tenth file one carries the rare
/// value. With `together`, every file's newest record is in one second.
fn many_files(dir: &Path, together: bool) -> (Vec<Wal>, std::ops::Range<u32>) {
    const T: i64 = 1_700_000_000;
    let n = RowsWalk::KEPT_FILES_MAX + 12;
    let last = 10 * n as i64 + 5;
    let mut wals = Vec::new();
    for k in 0..n {
        let older = (T + 10 * k as i64) * NS;
        let newer = match together {
            true => (T + last) * NS,
            false => older + NS,
        };
        wals.push(write_wal(
            &dir.join(format!("f{k}")),
            0x400 + k as u128,
            &[vec![older, newer]],
            &|r| r == 0 && k.is_multiple_of(10),
        ));
    }
    (wals, T as u32..(T + last + 1) as u32)
}

/// A walk that counts stops reading once it keeps the matches of as many
/// files as it may, as it stops at its budget: its page covers less, its
/// counts are those of `stats` over that part, and the question's parts
/// still add up. The values of a key the query has a condition on make
/// every file one to keep.
#[test]
fn a_walk_that_keeps_all_it_may_ends_its_part_and_counts_it() {
    let dir = tempfile::tempdir().unwrap();
    let (wals, window) = many_files(dir.path(), false);
    let files: Vec<FileDesc> = wals.iter().map(|w| w.desc(true)).collect();
    let source = |i: usize| wals[i].source(None, dir.path());
    let plan = plan(&window, true);
    let counts = counts(Some("attributes.n"));
    let max = RowsWalk::KEPT_FILES_MAX;

    let (page, stats) = counting_call(&files, &source, &plan, window.clone(), 50, &counts, false);
    // A wave of four was being read when the cap was reached.
    assert!(
        (max..max + 4).contains(&page.opened),
        "{} files read",
        page.opened
    );
    // Newest first: the part starts past the newest second of the first
    // file not read.
    let unread = files.len() - 1 - page.opened;
    let covered = files[unread].max_s + 1..window.end;
    assert_eq!(
        (
            page.complete,
            page.budget_stopped,
            page.covered.clone(),
            stats
        ),
        (
            false,
            true,
            covered.clone(),
            stats_of(&files, &source, &plan, &covered, &counts)
        )
    );

    let (got, expected) = counted_question(&files, &source, &plan, &window, 50, &counts, false);
    assert_eq!(got, expected);
    assert_eq!(got.len(), 2, "the second call reads the rest");
    let whole = vec![(
        window.clone(),
        stats_of(&files, &source, &plan, &window, &counts),
    )];
    assert_eq!(add_up(&got, &counts), add_up(&whole, &counts));
}

/// However large its waves, a walk that counts takes no more files than it may
/// keep the matches of: the matches of the others would be thrown away.
#[test]
fn a_wave_of_a_walk_that_counts_ends_at_what_it_may_keep() {
    let dir = tempfile::tempdir().unwrap();
    let (wals, window) = many_files(dir.path(), false);
    let files: Vec<FileDesc> = wals.iter().map(|w| w.desc(true)).collect();
    let plan = plan(&window, true);
    let counts = counts(Some("attributes.n"));
    let mut walk = RowsWalk::counting(&files, plan, window, 50, counts);
    let cancel = CancellationToken::new();
    let mut taken = 0;
    loop {
        let wave = walk.next_wave(files.len());
        if wave.is_empty() {
            break;
        }
        taken += wave.len();
        let mut sources = Vec::new();
        for i in wave {
            sources.push((i, wals[i].source(None, dir.path())));
        }
        walk.read_wave(sources, &[], None, &cancel).unwrap();
    }
    assert_eq!(taken, RowsWalk::KEPT_FILES_MAX);
}

/// The files of the leading second are read whatever the walk keeps, so
/// that every call covers at least that second.
#[test]
fn a_walk_that_keeps_all_it_may_still_reads_its_leading_second() {
    let dir = tempfile::tempdir().unwrap();
    let (wals, window) = many_files(dir.path(), true);
    let files: Vec<FileDesc> = wals.iter().map(|w| w.desc(true)).collect();
    let source = |i: usize| wals[i].source(None, dir.path());
    let plan = plan(&window, true);
    let counts = counts(None);

    let (page, stats) = counting_call(&files, &source, &plan, window.clone(), 50, &counts, false);
    assert_eq!(
        (
            page.complete,
            page.budget_stopped,
            page.opened,
            page.covered.clone(),
            stats
        ),
        (
            true,
            false,
            files.len(),
            window.clone(),
            stats_of(&files, &source, &plan, &window, &counts)
        )
    );
}

/// A file the walk read whose bytes cannot be read again when the page is
/// counted is named by the counts and counts nothing; the other files count
/// as `stats` counts them.
#[test]
fn a_file_that_cannot_be_read_again_is_named_and_not_counted() {
    const LOST: usize = 7;
    let m = minutes();
    let window = MINUTE0 as u32..(MINUTE0 + 60 * 20) as u32;
    let files = &m.files[..20];
    let plan = plan(&window, true);
    let counts = counts(Some("attributes.n"));
    let cancel = CancellationToken::new();

    // What `stats` counts in the other files, while every file is whole.
    let others = |i: usize| match i {
        LOST => FileSource {
            file: files[LOST].clone(),
            indexed: Vec::new(),
            tail: None,
        },
        _ => m.source(i),
    };
    let mut expected = stats_of(files, &others, &plan, &window, &counts);
    expected.failed = vec![(LOST, String::new())];

    let mut walk = RowsWalk::counting(files, plan, window.clone(), 100_000, counts);
    loop {
        let wave = walk.next_wave(4);
        if wave.is_empty() {
            break;
        }
        let sources = wave.iter().map(|&i| (i, m.source(i))).collect();
        walk.read_wave(sources, &[], None, &cancel).unwrap();
    }
    let mut page = walk.finish(files).unwrap();
    assert_eq!((page.complete, page.rows.len()), (true, 100));

    // The walk holds the file open: emptied, it reads nothing.
    let path = m.dir.path().join(m.wals[LOST].file.to_filename("sfst"));
    std::fs::File::create(&path).unwrap();
    let mut got = page.count(&cancel).unwrap().unwrap();
    for (_, reason) in &mut got.failed {
        assert!(reason.contains("sfst"), "the file is described: {reason}");
        reason.clear();
    }
    assert_eq!(got, expected);
}

// The values of a file's parts are not in one order: once the first part
// filled the list, the values a stopped tail did not give can still rank
// before the listed ones.
#[test]
fn a_suggest_stopped_in_the_tail_of_a_file_is_not_final() {
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let newest = write_wal(dirs[0].path(), 1, &[vec![T0 + 100 * NS]], &|_| false);
    // The chunk's numbers (0 to 999) fill the list; the tail's (1000 to
    // 1099) come before most of them as text.
    let frames = [vec![T0; 1000], vec![T0 + NS; 100]];
    let older = write_wal(dirs[1].path(), 2, &frames, &|_| false);
    let files = [newest.desc(false), older.desc(false)];
    let start = (T0 / NS) as u32;
    let far = std::time::Instant::now() + std::time::Duration::from_secs(3600);

    let ask = |after_values: Option<usize>| -> Suggestions {
        let window = start..start + 200;
        let mut walk = SuggestWalk::new(&files, window, "attributes.n", "", 1000).unwrap();
        if let Some(n) = after_values {
            walk = walk.deadline_after_values(n);
        }
        loop {
            let batch = walk.next_batch(4, far);
            if batch.is_empty() {
                return walk.finish(&files);
            }
            let mut sources = Vec::new();
            for i in batch {
                let wal = [&newest, &older][i];
                let source = wal.source(Some(1), dirs[0].path());
                assert_eq!((source.indexed.len(), source.tail.is_some()), (i, true));
                sources.push((i, source));
            }
            walk.read_batch(sources, &[], far, &CancellationToken::new())
                .unwrap();
        }
    };
    let whole = ask(None);
    assert!(whole.truncated && !whole.deadline_stopped);
    assert!(whole.values.iter().any(|v| v.text == "1099"));
    // Past the chunk's 1,000 values and inside the tail's 100.
    assert!(ask(Some(1001)).deadline_stopped);
}
