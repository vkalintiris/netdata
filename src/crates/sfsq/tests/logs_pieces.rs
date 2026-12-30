//! Remote files read by pieces ([`sfsq::logs::FetchPieces`]): the lines, the
//! counts and the record are those of the same files local, however the pieces
//! come, and few rounds bring them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use file_registry::{FileId, Identity, InstanceId, MachineId, TimestampNs};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use sfsq::Source;
use sfsq::logs::{
    Condition, Direction, FetchPieces, Fetched, FileDesc, FileKind, FileSource, FilterPlan,
    IndexedPart, Lacking, LogsFilter, Operator, RowsCounts, RowsPage, RowsQuery, RowsWalk, Stats,
    StatsQuery, StatsRun, TimelineAsk, read_record,
};
use tokio_util::sync::CancellationToken;

const NS: u64 = 1_000_000_000;
const T: u32 = 1_700_000_000;
const RECORDS: u64 = 3_000;

struct Stored {
    desc: FileDesc,
    summary: sfst::Summary,
    bytes: Arc<Vec<u8>>,
}

/// A file of [`RECORDS`] records over 300 seconds from `T + f * 200`: three
/// fields with a value of their own per record, a host and a shard.
fn stored(f: u64) -> Stored {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new(
        MachineId::new(uuid::Uuid::from_u128(1)).unwrap(),
        InstanceId::new(uuid::Uuid::from_u128(2 + u128::from(f))).unwrap(),
    );
    let mut writer = wal::Writer::new(
        dir.path(),
        wal::Config::default(),
        Arc::new(wal::SeqAllocator::ephemeral(0)),
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: ng_flatten::LOG_FRAME_PAYLOAD_FORMAT,
        },
        identity,
    )
    .unwrap();
    let text = |value: String| {
        Some(AnyValue {
            value: Some(Value::StringValue(value)),
        })
    };
    let mut log_records = Vec::new();
    for i in 0..RECORDS {
        let n = f * RECORDS + i;
        let mut attributes = Vec::new();
        for (key, value) in [("host", n * n % 20), ("shard", n % 50)] {
            attributes.push(KeyValue {
                key: key.to_string(),
                value: text(format!("{key}-{value}")),
                ..KeyValue::default()
            });
        }
        for (key, odd) in [
            ("a", 0x9e37_79b9_7f4a_7c15),
            ("b", 0xbf58_476d_1ce4_e5b9),
            ("c", 7),
        ] {
            attributes.push(KeyValue {
                key: key.to_string(),
                value: text(format!("{:016x}", (n + 1).wrapping_mul(odd))),
                ..KeyValue::default()
            });
        }
        log_records.push(LogRecord {
            time_unix_nano: (u64::from(T) + f * 200 + i / 10) * NS,
            body: text("a message".to_string()),
            trace_id: n.to_be_bytes().repeat(2),
            attributes,
            ..LogRecord::default()
        });
    }
    let request = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            scope_logs: vec![ScopeLogs {
                log_records,
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    };
    let (flattened, _) = ng_flatten::flatten_log_request(request);
    let meta = wal::FrameMeta {
        entry_count: RECORDS as usize,
        ingestion_ns: TimestampNs(1),
        log_ts_range: None,
    };
    let frame = ng_flatten::encode_log_frame(&flattened).unwrap();
    writer.write_frame(0, &[], &frame, meta).unwrap();
    writer.shutdown_all().unwrap();
    let mut paths = std::fs::read_dir(dir.path()).unwrap();
    let path = paths
        .find_map(|entry| {
            Some(entry.unwrap().path()).filter(|p| p.extension() == Some("wal".as_ref()))
        })
        .unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    let range = wal::FrameRange::new(wal::HEADER_SIZE as u64, len);
    let (summary, bytes) = ng_index::index_logs_range(&path, range).unwrap();
    Stored {
        desc: FileDesc {
            id: FileId::parse(&path).unwrap(),
            min_s: summary.min_timestamp_s,
            max_s: summary.max_timestamp_s,
            kind: FileKind::Sealed,
        },
        summary,
        bytes: Arc::new(bytes),
    }
}

/// How a test's fetcher answers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// Exactly the bytes asked for, of every file.
    All,
    /// Those of one file, the others later.
    OneFile,
    /// The whole file.
    Whole,
    /// As `All`, but the second file cannot be got after this many rounds.
    Gone(usize),
}

struct Fetcher {
    files: Vec<Arc<Vec<u8>>>,
    way: Way,
    rounds: Mutex<usize>,
    /// Each round takes at least this long.
    pause: Duration,
}

impl FetchPieces for Fetcher {
    fn fetch(&self, lacking: &[Lacking]) -> Vec<Fetched> {
        assert!(!lacking.is_empty());
        let mut rounds = self.rounds.lock().unwrap();
        *rounds += 1;
        std::thread::sleep(self.pause);
        let mut out = Vec::new();
        for Lacking { file, held } in lacking {
            out.push(match self.way {
                Way::OneFile if !out.is_empty() => Fetched::Later,
                Way::Gone(after) if *file == 1 && *rounds > after => Fetched::Unread,
                Way::Whole => Fetched::Source(Source::Memory(Arc::clone(&self.files[*file]))),
                _ => {
                    let mut pieces = Vec::new();
                    for range in held.missing(0) {
                        pieces.push((range.start, self.files[*file][range].to_vec()));
                    }
                    Fetched::Source(Source::Held(Arc::new(held.with(pieces))))
                }
            });
        }
        out
    }
}

/// The files, local or read by pieces.
struct Files {
    stored: Vec<Stored>,
    descs: Vec<FileDesc>,
}

impl Files {
    fn new() -> Files {
        let stored: Vec<Stored> = (0..3).map(stored).collect();
        let descs = stored.iter().map(|file| file.desc.clone()).collect();
        Files { stored, descs }
    }

    fn fetcher(&self, way: Way) -> Arc<Fetcher> {
        Arc::new(Fetcher {
            files: self.stored.iter().map(|f| Arc::clone(&f.bytes)).collect(),
            way,
            rounds: Mutex::new(0),
            pause: Duration::ZERO,
        })
    }

    fn source(&self, i: usize, by_pieces: bool) -> (usize, FileSource) {
        let file = &self.stored[i];
        let source = match by_pieces {
            true => Source::Held(Arc::new(chunk_file::Held::new("remote", file.bytes.len()))),
            false => Source::Memory(Arc::clone(&file.bytes)),
        };
        let summary = file.summary.clone();
        let source = FileSource {
            file: file.desc.clone(),
            indexed: vec![IndexedPart { summary, source }],
            tail: None,
        };
        (i, source)
    }

    /// The page of `walk`, and its counts when it counts.
    fn page(&self, mut walk: RowsWalk, fetcher: Option<Arc<Fetcher>>) -> (RowsPage, Option<Stats>) {
        let by_pieces = fetcher.is_some();
        if let Some(fetcher) = fetcher {
            walk = walk.with_pieces(fetcher);
        }
        let cancel = CancellationToken::new();
        loop {
            let wave = walk.next_wave(4);
            if wave.is_empty() {
                break;
            }
            let sources = wave.iter().map(|&i| self.source(i, by_pieces)).collect();
            walk.read_wave(sources, &[], None, &cancel).unwrap();
        }
        let mut page = walk.finish(&self.descs).unwrap();
        let counted = page.count(&cancel).unwrap();
        (page, counted)
    }

    fn list(&self, plan: &FilterPlan, direction: Direction, limit: usize) -> RowsWalk {
        let query = RowsQuery {
            plan: plan.clone(),
            window: WINDOW,
            direction,
            anchor: None,
            after: None,
            limit,
        };
        RowsWalk::new(&self.descs, query)
    }

    fn search(&self, plan: &FilterPlan, limit: usize) -> RowsWalk {
        RowsWalk::counting(&self.descs, plan.clone(), WINDOW, limit, counts())
    }
}

const WINDOW: std::ops::Range<u32> = T + 20..T + 650;

fn counts() -> RowsCounts {
    RowsCounts {
        timeline: Some(TimelineAsk {
            origin: i64::from(T),
            step: 60,
            by: Some("attributes.host".to_string()),
        }),
        values: vec!["attributes.host".to_string()],
        by_limit: 100,
        values_limit: 100,
    }
}

fn plan(key: &str, value: &str) -> FilterPlan {
    let condition = Condition {
        key: key.to_string(),
        operator: Operator::In(vec![Some(value.to_string())]),
    };
    let filter = LogsFilter {
        after: i64::from(WINDOW.start),
        before: i64::from(WINDOW.end),
        conditions: vec![condition],
        text: None,
    };
    filter.plan().unwrap()
}

/// What a page says, but for how it was read.
fn said(page: &RowsPage) -> String {
    let RowsPage {
        rows,
        covered,
        complete,
        remaining_files,
        ends_at,
        failed,
        rows_failed,
        ..
    } = page;
    format!(
        "{rows:?} {covered:?} {complete} {remaining_files} {ends_at:?} {failed:?} {rows_failed:?}"
    )
}

#[test]
fn however_the_pieces_come_the_answers_are_those_of_local_files() {
    let files = Files::new();
    let rare = format!("{:016x}", 4_000u64.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    for plan in [
        plan("attributes.host", "host-4"),
        plan("attributes.a", &rare),
        plan("attributes.a", "no such value"),
    ] {
        for limit in [1, 40, 500] {
            let list = |direction| files.list(&plan, direction, limit);
            for way in [Way::All, Way::OneFile, Way::Whole] {
                for direction in [Direction::Backward, Direction::Forward] {
                    let (expected, _) = files.page(list(direction), None);
                    let (got, _) = files.page(list(direction), Some(files.fetcher(way)));
                    assert_eq!(said(&got), said(&expected), "{way:?}, {limit}");
                }
                let (expected, counted) = files.page(files.search(&plan, limit), None);
                let walk = files.search(&plan, limit);
                let (got, got_counted) = files.page(walk, Some(files.fetcher(way)));
                assert_eq!(said(&got), said(&expected), "{way:?}, {limit}");
                assert_eq!(got_counted, counted, "{way:?}, {limit}");
            }
        }
    }
}

// Each round is a wait for the store: a reading that stops at the first piece
// it lacks shows here. The fetcher gives no byte that was not asked for.
#[test]
fn a_page_a_count_and_a_record_take_few_rounds() {
    let files = Files::new();
    let plan = plan("attributes.host", "host-4");
    let rounds = |fetcher: &Arc<Fetcher>| *fetcher.rounds.lock().unwrap();

    let fetcher = files.fetcher(Way::All);
    let query = StatsQuery {
        plan: plan.clone(),
        part: WINDOW,
        timeline: counts().timeline,
        values: counts().values,
        by_limit: 100,
        values_limit: 100,
    };
    let mut run = StatsRun::new(query).with_pieces(Arc::clone(&fetcher) as _);
    let sources = (0..3).map(|i| files.source(i, true)).collect();
    run.read(sources, &CancellationToken::new()).unwrap();
    assert!(run.finish().failed.is_empty());
    let count = rounds(&fetcher);

    let fetcher = files.fetcher(Way::All);
    let walk = files.list(&plan, Direction::Backward, 200);
    let (page, _) = files.page(walk, Some(Arc::clone(&fetcher)));
    assert_eq!(page.rows.len(), 200);
    let list = rounds(&fetcher);

    let fetcher = files.fetcher(Way::All);
    let row = &page.rows[100];
    let mut names = HashMap::new();
    for (i, file) in files.descs.iter().enumerate() {
        names.insert(file.id, i);
    }
    let file = files.source(names[&row.id.file], true);
    let read = read_record(file, &row.id, Some(Arc::clone(&fetcher) as _));
    assert_eq!(read.unwrap().as_ref(), Some(row));
    let record = rounds(&fetcher);
    assert_eq!((count, list, record), (8, 11, 10));
}

// The time is over during the first round. The files begun are finished; those
// that waited for a later round are left to the next call.
#[test]
fn a_file_begun_before_the_deadline_is_finished_and_no_other_starts() {
    let files = Files::new();
    let plan = plan("attributes.shard", "shard-4");
    let (local, _) = files.page(files.list(&plan, Direction::Backward, 500), None);
    for (way, complete) in [(Way::All, true), (Way::OneFile, false)] {
        let mut fetcher = Arc::into_inner(files.fetcher(way)).unwrap();
        fetcher.pause = Duration::from_millis(600);
        let mut walk = files
            .list(&plan, Direction::Backward, 500)
            .with_pieces(Arc::new(fetcher));
        let cancel = CancellationToken::new();
        let wave = walk.next_wave(4);
        assert_eq!(wave.len(), 3);
        let sources = wave.iter().map(|&i| files.source(i, true)).collect();
        let deadline = Instant::now() + Duration::from_millis(500);
        walk.read_wave(sources, &[], Some(deadline), &cancel)
            .unwrap();
        let page = walk.finish(&files.descs).unwrap();
        assert_eq!((page.complete, page.budget_stopped), (complete, !complete));
        assert_eq!(page.rows, local.rows[..page.rows.len()], "{way:?}");
        if complete {
            assert_eq!(said(&page), said(&local));
        }
    }
}

// A file that gives no byte any more, whenever that begins: no line is wrong,
// and one that the page promised is named by it.
#[test]
fn a_file_that_goes_away_takes_only_its_own_lines() {
    let files = Files::new();
    let plan = plan("attributes.shard", "shard-4");
    let (local, _) = files.page(files.search(&plan, 500), None);
    assert!(local.complete);
    let gone = files.descs[1].id;
    let mut named = 0;
    for after in 0..12 {
        let fetcher = files.fetcher(Way::Gone(after));
        let (page, counted) = files.page(files.search(&plan, 500), Some(fetcher));
        let own = page.rows.iter().filter(|row| row.id.file == gone).count();
        let mut expected = Vec::new();
        for row in &local.rows {
            if row.id.file != gone || own > 0 {
                expected.push(row);
            }
        }
        let rows: Vec<_> = page.rows.iter().collect();
        assert_eq!(rows, expected, "after {after}");
        assert!(page.failed.is_empty());
        for (file, _) in page.rows_failed.iter().chain(&counted.unwrap().failed) {
            assert_eq!(*file, 1);
            named += 1;
        }
    }
    assert!(named > 0);
}
