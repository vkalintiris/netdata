//! A log record's identity ([`sfsq::logs::RecordId`]) over real WAL files,
//! read the way the ledger reads them at each stage: the tail row-scanned
//! (`WalScan::scan_flattened_range`), complete chunks indexed in memory
//! (`wal::prefix::chunk_boundaries` + `ng_index::index_logs_range`), and the
//! sealed file indexed from the whole WAL (`ng_index::index_logs_file`).
//!
//! The oracle is the fixture itself: records are numbered in the order they
//! are written (`attributes.n`), and a record's expected rank is the number of
//! records of the same file and time written before it.
//!
//! Pins:
//!
//! - every stage gives each record its expected identity, and finding the
//!   identity again leads to the same record;
//! - many records of one nanosecond, written in many frames and spread over
//!   several chunks and the tail, keep distinct identities in arrival order;
//! - paging by identity, in both directions, over two files whose stages
//!   change between pages (more chunks indexed, then sealed), returns every
//!   record once, in identity order;
//! - two files with the same sequence number from different process
//!   instances give different identities.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use file_registry::{FileId, Identity, InstanceId, MachineId, TimestampNs};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use sfsq::logs::{Direction, FileRows, PartTimes, RecordId, RowAt, WalScan};
use sfst::IndexReader;

const NS: i64 = 1_000_000_000;
/// The instant most records share.
const T0: i64 = 1_700_000_000 * NS + 123_456_789;
/// Records per chunk at least, as `CHUNK_MIN_ENTRIES` is for the ledger.
const MIN_ENTRIES: u64 = 40;
const HEADER: u64 = wal::HEADER_SIZE as u64;

fn s(v: &str) -> AnyValue {
    AnyValue {
        value: Some(Value::StringValue(v.to_owned())),
    }
}

fn kv(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(s(value)),
        key_strindex: 0,
    }
}

fn identity(instance: u128) -> Identity {
    Identity::new(
        MachineId::new(uuid::Uuid::from_u128(0x5151)).unwrap(),
        InstanceId::new(uuid::Uuid::from_u128(instance)).unwrap(),
    )
}

/// The times of the records of one WAL, frame by frame, in arrival order.
/// Most are `T0`; some a nanosecond later; some a second earlier (late
/// records, written after later ones); some a second later; some unique.
fn frames(seed: u64) -> Vec<Vec<i64>> {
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
            let ts = match next() % 20 {
                0..=10 => T0,
                11..=13 => T0 + 1,
                14..=15 => T0 - NS,
                16..=17 => T0 + NS,
                _ => T0 + 2 * NS + i,
            };
            frame.push(ts);
            i += 1;
        }
        frames.push(frame);
    }
    frames
}

/// One written WAL: its path, identity, and the times of its records by
/// number.
struct Wal {
    path: PathBuf,
    file: FileId,
    times: Vec<i64>,
    /// Records in the first `k` frames: `written[k]`.
    written: Vec<usize>,
    /// The end offset of each frame.
    frame_ends: Vec<u64>,
}

/// Write `frames` as a flattened logs WAL under `dir`, one frame each, the
/// records of a frame split over two resources, as ingest writes them.
fn write_wal(dir: &Path, instance: u128, frames: &[Vec<i64>]) -> Wal {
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
    let mut written = vec![0];
    for (f, frame) in frames.iter().enumerate() {
        let half = frame.len() / 2;
        let mut resource_logs = Vec::new();
        for (r, part) in [&frame[..half], &frame[half..]].into_iter().enumerate() {
            let mut log_records = Vec::new();
            for &ts in part {
                log_records.push(LogRecord {
                    time_unix_nano: ts as u64,
                    body: Some(s("x")),
                    attributes: vec![kv("n", &times.len().to_string())],
                    ..LogRecord::default()
                });
                times.push(ts);
            }
            resource_logs.push(ResourceLogs {
                resource: Some(Resource {
                    attributes: vec![kv("service.name", "svc"), kv("host.name", &r.to_string())],
                    ..Resource::default()
                }),
                scope_logs: vec![ScopeLogs {
                    log_records,
                    ..ScopeLogs::default()
                }],
                ..ResourceLogs::default()
            });
        }
        let (flattened, _) =
            ng_flatten::flatten_log_request(ExportLogsServiceRequest { resource_logs });
        let bytes = ng_flatten::encode_log_frame(&flattened).unwrap();
        writer
            .write_frame(
                0,
                &[],
                &bytes,
                wal::FrameMeta {
                    entry_count: frame.len(),
                    ingestion_ns: TimestampNs((1_700_000_100 + f as u64) * NS as u64),
                    log_ts_range: None,
                },
            )
            .unwrap();
        written.push(times.len());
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
    assert_eq!(frame_ends.len(), frames.len());
    Wal {
        path,
        file,
        times,
        written,
        frame_ends,
    }
}

impl Wal {
    /// Each record's expected identity, by number, for the first `records`.
    fn expected(&self, records: usize) -> BTreeMap<u32, RecordId> {
        let mut seen: BTreeMap<i64, u32> = BTreeMap::new();
        let mut expected = BTreeMap::new();
        for (n, &ts) in self.times[..records].iter().enumerate() {
            let rank = seen.entry(ts).or_insert(0);
            expected.insert(
                n as u32,
                RecordId {
                    timestamp_ns: ts,
                    file: self.file,
                    rank: *rank,
                },
            );
            *rank += 1;
        }
        expected
    }
}

/// How much of a WAL a query sees, and in which form.
#[derive(Debug, Clone, Copy)]
enum Stage {
    /// The first `frames` frames are durable; of their complete chunks the
    /// first `chunks` are indexed, and everything after them is the tail.
    /// With every complete chunk indexed this is what the ledger serves.
    Active { frames: usize, chunks: usize },
    /// The WAL indexed into its sealed file.
    Sealed,
}

/// One part of a file as read at a stage.
enum Part {
    Indexed {
        bytes: Vec<u8>,
        times: Vec<i64>,
        // The times as a reader of a framed `TIMS` holds them, in blocks
        // smaller than a fixture's parts.
        column: sfst::TimeColumn,
    },
    Tail {
        scan: WalScan,
        times: Vec<i64>,
    },
}

/// A WAL read at one stage.
struct Read {
    file: FileId,
    parts: Vec<Part>,
    records: usize,
}

fn indexed(bytes: Vec<u8>) -> Part {
    let times = IndexReader::open(&bytes)
        .unwrap()
        .load_timestamps()
        .unwrap()
        .as_slice()
        .to_vec();
    let column = sfst::TimeColumn::in_blocks(&times, 3).unwrap();
    Part::Indexed {
        bytes,
        times,
        column,
    }
}

fn read(wal: &Wal, stage: Stage, scratch: &Path) -> Read {
    match stage {
        Stage::Active { frames, chunks } => {
            let valid_up_to = wal.frame_ends[frames - 1];
            let boundaries =
                wal::scan_frame_boundaries(&wal.path, wal::FrameRange::new(HEADER, valid_up_to))
                    .unwrap();
            let mut complete = wal::prefix::chunk_boundaries(&boundaries, HEADER, MIN_ENTRIES);
            complete.truncate(chunks);

            let mut parts = Vec::new();
            for chunk in &complete {
                let (summary, bytes) = ng_index::index_logs_range(&wal.path, chunk.range).unwrap();
                assert_eq!(u64::from(summary.record_count), chunk.entry_count);
                parts.push(indexed(bytes));
            }
            let tail_begin = wal::prefix::tail_start(&complete, HEADER);
            if tail_begin < valid_up_to {
                let scan = WalScan::scan_flattened_range(
                    &wal.path,
                    wal::FrameRange::new(tail_begin, valid_up_to),
                )
                .unwrap();
                let times = scan.timestamps();
                parts.push(Part::Tail { scan, times });
            }
            Read {
                file: wal.file,
                parts,
                records: wal.written[frames],
            }
        }
        Stage::Sealed => {
            let sfst_path = scratch.join(wal.file.to_filename("sfst"));
            // A walk seals the same WAL again on later pages.
            let _ = std::fs::remove_file(&sfst_path);
            ng_index::index_logs_file(&wal.path, &sfst_path, &ng_index::Metrics::new()).unwrap();
            let bytes = std::fs::read(&sfst_path).unwrap();
            Read {
                file: wal.file,
                parts: vec![indexed(bytes)],
                records: wal.times.len(),
            }
        }
    }
}

impl Read {
    fn rows(&self) -> FileRows<'_> {
        let mut parts = Vec::new();
        for part in &self.parts {
            parts.push(match part {
                Part::Indexed { column, .. } => PartTimes::Indexed(column),
                Part::Tail { times, .. } => PartTimes::Tail(times),
            });
        }
        FileRows::new(self.file, parts)
    }

    /// The number of the record at `at`, read from the record itself.
    fn number(&self, at: RowAt) -> u32 {
        let rows = match &self.parts[at.part] {
            Part::Indexed { bytes, .. } => IndexReader::open(bytes)
                .unwrap()
                .materialize_rows(&[at.position])
                .unwrap(),
            Part::Tail { scan, .. } => scan.materialize_rows(&[at.position]),
        };
        let mut number = None;
        for (key, value) in &rows[0].fields {
            if key == "attributes.n" {
                number = Some(value.parse().unwrap());
            }
        }
        number.expect("every record carries its number")
    }

    /// Every record's identity at this stage, by number; each identity is
    /// also found again, and leads to the same record.
    fn identities(&self) -> BTreeMap<u32, RecordId> {
        let rows = self.rows();
        let mut found = BTreeMap::new();
        for part in 0..self.parts.len() {
            let ids = rows.part_ids(part).unwrap().unwrap();
            for (position, id) in ids.into_iter().enumerate() {
                let at = RowAt {
                    part,
                    position: position as u32,
                };
                assert_eq!(
                    rows.id(at).unwrap(),
                    Some(id),
                    "id and part_ids agree at {at:?}"
                );
                assert_eq!(rows.locate(&id).unwrap(), Some(at), "{id:?} is found again");
                found.insert(self.number(at), id);
            }
        }
        found
    }
}

#[test]
fn identities_hold_through_every_stage() {
    let dir = tempfile::tempdir().unwrap();
    let wal = write_wal(&dir.path().join("wal"), 0xa1, &frames(1));
    let scratch = dir.path();
    let all = wal.frame_ends.len();

    // The fixture spreads one instant over many frames, chunks and the tail.
    let full = read(
        &wal,
        Stage::Active {
            frames: all,
            chunks: usize::MAX,
        },
        scratch,
    );
    assert!(full.parts.len() >= 5, "several chunks and a tail");
    for part in &full.parts {
        let times = match part {
            Part::Indexed { times, .. } | Part::Tail { times, .. } => times,
        };
        assert!(times.contains(&T0), "every part holds rows of T0");
    }

    let cases: BTreeMap<&str, Stage> = BTreeMap::from([
        (
            "2 frames, production split",
            Stage::Active {
                frames: 2,
                chunks: usize::MAX,
            },
        ),
        (
            "5 frames, all tail",
            Stage::Active {
                frames: 5,
                chunks: 0,
            },
        ),
        (
            "5 frames, production split",
            Stage::Active {
                frames: 5,
                chunks: usize::MAX,
            },
        ),
        (
            "half the frames, one chunk",
            Stage::Active {
                frames: all / 2,
                chunks: 1,
            },
        ),
        (
            "half the frames, production split",
            Stage::Active {
                frames: all / 2,
                chunks: usize::MAX,
            },
        ),
        (
            "every frame, all tail",
            Stage::Active {
                frames: all,
                chunks: 0,
            },
        ),
        (
            "every frame, three chunks",
            Stage::Active {
                frames: all,
                chunks: 3,
            },
        ),
        (
            "every frame, production split",
            Stage::Active {
                frames: all,
                chunks: usize::MAX,
            },
        ),
        ("sealed", Stage::Sealed),
    ]);
    for (name, stage) in cases {
        let read = read(&wal, stage, scratch);
        assert_eq!(read.identities(), wal.expected(read.records), "{name}");
    }
}

#[test]
fn rows_of_one_instant_keep_distinct_identities_in_arrival_order() {
    let dir = tempfile::tempdir().unwrap();
    let wal = write_wal(&dir.path().join("wal"), 0xa1, &frames(2));
    let all = wal.frame_ends.len();

    let mut stages = BTreeMap::new();
    for (name, stage) in [
        (
            "all tail",
            Stage::Active {
                frames: all,
                chunks: 0,
            },
        ),
        (
            "production split",
            Stage::Active {
                frames: all,
                chunks: usize::MAX,
            },
        ),
        ("sealed", Stage::Sealed),
    ] {
        // The records of T0, in identity order, by number.
        let mut at_t0: Vec<(RecordId, u32)> = Vec::new();
        for (n, id) in read(&wal, stage, dir.path()).identities() {
            if id.timestamp_ns == T0 {
                at_t0.push((id, n));
            }
        }
        at_t0.sort();
        stages.insert(name, at_t0);
    }

    let mut expected = Vec::new();
    for (n, &ts) in wal.times.iter().enumerate() {
        if ts == T0 {
            let id = RecordId {
                timestamp_ns: T0,
                file: wal.file,
                rank: expected.len() as u32,
            };
            expected.push((id, n as u32));
        }
    }
    assert!(expected.len() > 150, "many records share T0");
    let expected = BTreeMap::from([
        ("all tail", expected.clone()),
        ("production split", expected.clone()),
        ("sealed", expected),
    ]);
    assert_eq!(stages, expected);
}

#[test]
fn same_sequence_from_two_instances_gives_two_identities() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_wal(&dir.path().join("a"), 0xa1, &frames(3));
    let b = write_wal(&dir.path().join("b"), 0xb2, &frames(3));
    assert_eq!(a.file.seq, b.file.seq, "the fixture repeats the sequence");
    assert_ne!(a.file, b.file);

    let all = a.frame_ends.len();
    let stage = Stage::Active {
        frames: all,
        chunks: usize::MAX,
    };
    let (read_a, read_b) = (read(&a, stage, dir.path()), read(&b, stage, dir.path()));
    let (ids_a, ids_b) = (read_a.identities(), read_b.identities());

    // The same record number with the same time and rank in both files.
    let (id_a, id_b) = (ids_a[&0], ids_b[&0]);
    assert_eq!(
        (id_a.timestamp_ns, id_a.rank),
        (id_b.timestamp_ns, id_b.rank)
    );
    assert_ne!(id_a, id_b);
    assert_ne!(id_a.encode(), id_b.encode());
    assert_eq!(read_a.rows().locate(&id_b).unwrap(), None);
    assert_eq!(read_b.rows().locate(&id_a).unwrap(), None);
}

/// The next page after `anchor` (exclusive) over `files`: identities and
/// record numbers, in page order. A file whose bounds lie wholly on the
/// anchor's side is not read.
fn page(
    files: &[(&Read, &sfst::Summary)],
    anchor: Option<RecordId>,
    direction: Direction,
    limit: usize,
) -> Vec<(RecordId, u32)> {
    let mut candidates: Vec<(RecordId, usize)> = Vec::new();
    for (f, (read, summary)) in files.iter().enumerate() {
        let bounds = RecordId::bounds(read.file, summary).unwrap();
        if let Some(anchor) = anchor {
            let beyond = match direction {
                Direction::Forward => *bounds.end() <= anchor,
                Direction::Backward => *bounds.start() >= anchor,
            };
            if beyond {
                continue;
            }
        }

        let rows = read.rows();
        for (part, stored) in read.parts.iter().enumerate() {
            match stored {
                Part::Indexed { times, .. } => {
                    let len = times.len() as u32;
                    let positions = match anchor {
                        None => 0..len,
                        Some(anchor) => {
                            let around = rows.around(part, &anchor).unwrap().unwrap();
                            match direction {
                                Direction::Forward => around.end..len,
                                Direction::Backward => 0..around.start,
                            }
                        }
                    };
                    for position in positions {
                        let id = rows.id(RowAt { part, position }).unwrap().unwrap();
                        candidates.push((id, f));
                    }
                }
                Part::Tail { .. } => {
                    for id in rows.part_ids(part).unwrap().unwrap() {
                        let wanted = match (anchor, direction) {
                            (None, _) => true,
                            (Some(anchor), Direction::Forward) => id > anchor,
                            (Some(anchor), Direction::Backward) => id < anchor,
                        };
                        if wanted {
                            candidates.push((id, f));
                        }
                    }
                }
            }
        }
    }

    candidates.sort();
    if direction == Direction::Backward {
        candidates.reverse();
    }
    candidates.truncate(limit);

    // The page's rows, fetched one by one from their identities.
    let mut page = Vec::new();
    for (id, f) in candidates {
        let read = files[f].0;
        let at = read.rows().locate(&id).unwrap().unwrap();
        page.push((id, read.number(at)));
    }
    page
}

#[test]
fn paging_by_identity_returns_every_row_once_while_files_change_stage() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_wal(&dir.path().join("a"), 0xa1, &frames(4));
    let b = write_wal(&dir.path().join("b"), 0xb2, &frames(5));
    assert_eq!(a.file.seq, b.file.seq);

    // The stages a WAL goes through: all tail, one more chunk indexed at a
    // time, then sealed.
    let stages = |wal: &Wal| {
        let all = wal.frame_ends.len();
        let mut stages = Vec::new();
        for chunks in 0..=12 {
            stages.push(Stage::Active {
                frames: all,
                chunks,
            });
        }
        stages.push(Stage::Sealed);
        stages
    };
    let (stages_a, stages_b) = (stages(&a), stages(&b));
    let sealed_summary = |wal: &Wal| {
        let sfst_path = dir.path().join(format!("{}.summary.sfst", wal.file));
        ng_index::index_logs_file(&wal.path, &sfst_path, &ng_index::Metrics::new())
            .unwrap()
            .0
    };
    let (summary_a, summary_b) = (sealed_summary(&a), sealed_summary(&b));

    let mut expected: Vec<(RecordId, u32)> = Vec::new();
    for wal in [&a, &b] {
        for (n, id) in wal.expected(wal.times.len()) {
            expected.push((id, n));
        }
    }
    expected.sort();
    let mut expected_backward = expected.clone();
    expected_backward.reverse();
    let expected = BTreeMap::from([("forward", expected), ("backward", expected_backward)]);

    let mut walked = BTreeMap::new();
    for (name, direction) in [
        ("forward", Direction::Forward),
        ("backward", Direction::Backward),
    ] {
        let mut rows: Vec<(RecordId, u32)> = Vec::new();
        let mut anchor = None;
        for p in 0.. {
            // The two files move through their stages at different paces,
            // so the walk crosses every transition inside the run of `T0`.
            let stage_a = stages_a[(p / 4).min(stages_a.len() - 1)];
            let stage_b = stages_b[(p / 6).min(stages_b.len() - 1)];
            let read_a = read(&a, stage_a, dir.path());
            let read_b = read(&b, stage_b, dir.path());
            let next = page(
                &[(&read_a, &summary_a), (&read_b, &summary_b)],
                anchor,
                direction,
                9,
            );
            let Some(&(last, _)) = next.last() else {
                break;
            };
            anchor = Some(last);
            rows.extend(next);
        }
        walked.insert(name, rows);
    }
    assert_eq!(walked, expected);
}
