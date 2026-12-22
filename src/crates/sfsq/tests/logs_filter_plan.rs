//! The logs filter plan ([`sfsq::logs::FilterPlan`]) against a reference: a
//! plain scan of the materialised records that decides every condition on
//! its own, written apart from the engine's comparator and level code.
//!
//! The fixture writes one logs WAL with the production writer and frame
//! preparation, and reads it the way the ledger does at three stages: all
//! tail (`WalScan`), indexed chunks plus a tail (`ng_index::index_logs_range`),
//! and the sealed file (`ng_index::index_logs_file`). Its records carry fields
//! of low, mid and high class in every indexed part, several values per key
//! (arrays), records without each key, numbers stored as text in every
//! spelling (integers, decimals, exponents, non-numbers, out-of-range), every
//! spelling of the severity table with numbers outside 1 to 24, string, JSON
//! and map bodies, trace and span ids set and unset, and records outside the
//! window.
//!
//! Pins, for every case and every part: each condition's positions, the free
//! text's, the AND of all, and the AND without each key equal the reference;
//! and in the sealed file, which conditions read rows.
//!
//! The statistics of the `stats` operation (`sfsq::logs::StatsRun`) are checked
//! against the same reference: per slot of a grid the matches and their
//! breakdown by a field or `level`, and per key its values under the query
//! without the key's conditions, at every stage and over parts of the window
//! (which add up to the whole).
//!
//! The counts of a rows walk (`sfsq::logs::RowsWalk::counting`) are checked
//! against those statistics: for every case, at every stage, whatever part
//! the page covers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use file_registry::{Identity, InstanceId, MachineId, TimestampNs};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{
    AnyValue, ArrayValue, InstrumentationScope, KeyValue, KeyValueList, any_value::Value,
};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use sfsq::logs::{
    Answered, At, BucketCounts, Condition, FileDesc, FileKind, FileSource, IndexedPart, KeyValues,
    LogsFilter, Operator, PartMatch, RowsCounts, RowsWalk, Stats, StatsQuery, TailPart, Text,
    TextMatch, TextScope, TimelineAsk, TimelineCounts, Uncounted, WalScan,
};
use sfst::{FieldTier, IndexReader};

const NS: i64 = 1_000_000_000;
const T0_S: i64 = 1_700_000_000;
const RECORDS: usize = 3000;
const FRAME: usize = 250;
/// Records per indexed chunk at least: five frames, so a chunk holds more
/// than 1,000 distinct values of a field that has one per record.
const MIN_ENTRIES: u64 = 1100;
const HEADER: u64 = wal::HEADER_SIZE as u64;
/// The window: records before its first and from its last second are out.
const AFTER: i64 = T0_S + 5;
const BEFORE: i64 = T0_S + 55;

const TRACE_IDS: [&str; 3] = [
    "0102030405060708090a0b0c0d0e0f10",
    "a1a2a3a4a5a6a7a8a9aaabacadaeafb0",
    "ffeeddccbbaa99887766554433221100",
];
const SPAN_IDS: [&str; 3] = ["0102030405060708", "1112131415161718", "f1f2f3f4f5f6f7f8"];

const SEVERITY_NUMBERS: [Option<i32>; 16] = [
    None,
    Some(1),
    Some(4),
    Some(5),
    Some(9),
    Some(12),
    Some(13),
    Some(16),
    Some(17),
    Some(20),
    Some(21),
    Some(24),
    Some(25),
    Some(30),
    Some(-2),
    None,
];

const SEVERITY_TEXTS: [Option<&str>; 26] = [
    None,
    Some("trace"),
    Some("VERBOSE"),
    Some("dbg"),
    Some("Debug"),
    Some("notice"),
    Some("INFO"),
    Some("information"),
    Some("Informational"),
    Some("warn"),
    Some("WARNING"),
    Some("Err"),
    Some("error"),
    Some("crit"),
    Some("CRITICAL"),
    Some("alert"),
    Some("emerg"),
    Some("fatal"),
    Some("Panic"),
    Some("severe"),
    Some("foo"),
    Some("warn "),
    None,
    None,
    Some("WARN"),
    Some("ERROR"),
];

/// Numbers as text, and values that are not numbers.
const CODES: [&str; 18] = [
    "200",
    "404",
    "500",
    "503",
    "5e2",
    "5E2",
    "1.5",
    "-3",
    "abc",
    "",
    "0x10",
    "1e400",
    "NaN",
    "inf",
    "12345678901234567890",
    " 7",
    "+8",
    "500.0",
];

/// A small deterministic generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn s(v: &str) -> AnyValue {
    AnyValue {
        value: Some(Value::StringValue(v.to_owned())),
    }
}

fn kv(key: &str, value: AnyValue) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(value),
        key_strindex: 0,
    }
}

fn hex<const N: usize>(text: &str) -> [u8; N] {
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap();
    }
    out
}

/// One generated record and the ids the reference reads (the materialised
/// rows carry only the time and the pairs).
struct Generated {
    request: ResourceLogs,
    trace_id: Option<[u8; 16]>,
    span_id: Option<[u8; 8]>,
}

fn record(n: usize, rng: &mut Rng) -> Generated {
    // Mostly in time order, every 13th a late record ten seconds back.
    let mut ts = T0_S * NS + n as i64 * 20_000_000;
    if n.is_multiple_of(13) {
        ts -= 10 * NS;
    }

    let mut attributes = vec![kv("n", s(&n.to_string()))];
    if !n.is_multiple_of(10) {
        attributes.push(kv("req.id", s(&format!("r{n}"))));
    }
    let user = rng.below(400);
    if !n.is_multiple_of(17) {
        attributes.push(kv("user", s(&format!("u{user}"))));
    }
    attributes.push(kv(
        "latency",
        AnyValue {
            value: Some(Value::IntValue((n % 500) as i64)),
        },
    ));
    attributes.push(kv(
        "bytes",
        AnyValue {
            value: Some(Value::IntValue((n * 7) as i64)),
        },
    ));
    match rng.below(4) {
        0 => {}
        1 => attributes.push(kv(
            "code",
            AnyValue {
                value: Some(Value::IntValue(500)),
            },
        )),
        2 => attributes.push(kv(
            "code",
            AnyValue {
                value: Some(Value::DoubleValue(1.5)),
            },
        )),
        _ => attributes.push(kv("code", s(CODES[rng.below(CODES.len())]))),
    }
    let tags = ["a", "b", "c", "Alpha"];
    let count = rng.below(4);
    if count > 0 {
        let mut values = Vec::new();
        for _ in 0..count {
            values.push(s(tags[rng.below(tags.len())]));
        }
        attributes.push(kv(
            "tags",
            AnyValue {
                value: Some(Value::ArrayValue(ArrayValue { values })),
            },
        ));
    }

    let body = match rng.below(5) {
        0 => None,
        1 => Some(s(&format!("payment failed: Timeout #{n}"))),
        2 => Some(s(&format!(
            "{{\"user\":{{\"name\":\"x{}\"}},\"msg\":\"timeout here\"}}",
            n % 3
        ))),
        3 => Some(AnyValue {
            value: Some(Value::KvlistValue(KeyValueList {
                values: vec![
                    kv(
                        "user",
                        AnyValue {
                            value: Some(Value::KvlistValue(KeyValueList {
                                values: vec![kv("name", s("x"))],
                            })),
                        },
                    ),
                    kv("status", s("ok")),
                ],
            })),
        }),
        _ => Some(s(&format!("r{}", n + 1))),
    };

    let trace_id = match rng.below(4) {
        0 => None,
        i => Some(hex::<16>(TRACE_IDS[i - 1])),
    };
    let span_id = match rng.below(4) {
        0 => None,
        i => Some(hex::<8>(SPAN_IDS[i - 1])),
    };

    let log = LogRecord {
        time_unix_nano: ts as u64,
        severity_number: SEVERITY_NUMBERS[rng.below(SEVERITY_NUMBERS.len())].unwrap_or(0),
        severity_text: SEVERITY_TEXTS[rng.below(SEVERITY_TEXTS.len())]
            .unwrap_or("")
            .to_string(),
        body,
        attributes,
        event_name: if n.is_multiple_of(7) {
            "evt.login".to_string()
        } else {
            String::new()
        },
        trace_id: trace_id.map(|id| id.to_vec()).unwrap_or_default(),
        span_id: span_id.map(|id| id.to_vec()).unwrap_or_default(),
        ..LogRecord::default()
    };

    let mut resource = vec![kv(
        "service.name",
        s(if rng.below(3) == 0 {
            "cart"
        } else {
            "checkout"
        }),
    )];
    resource.push(kv("host.name", s(&format!("h{}", n % 150))));
    let scope = (!n.is_multiple_of(3)).then(|| InstrumentationScope {
        name: "lib".to_string(),
        ..InstrumentationScope::default()
    });
    Generated {
        request: ResourceLogs {
            resource: Some(Resource {
                attributes: resource,
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs {
                scope,
                log_records: vec![log],
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        },
        trace_id,
        span_id,
    }
}

/// A record's trace and span id, when set.
type RecordIds = (Option<[u8; 16]>, Option<[u8; 8]>);

/// The written WAL, and every record's ids by its number.
struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    scratch: PathBuf,
    ids: Vec<RecordIds>,
}

fn write_fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let wal_dir = dir.path().join("wal");
    std::fs::create_dir_all(&wal_dir).unwrap();
    let mut writer = wal::Writer::new(
        &wal_dir,
        wal::Config::default(),
        Arc::new(wal::SeqAllocator::ephemeral(0)),
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: ng_flatten::LOG_FRAME_PAYLOAD_FORMAT,
        },
        Identity::new(
            MachineId::new(uuid::Uuid::from_u128(0x5151)).unwrap(),
            InstanceId::new(uuid::Uuid::from_u128(7)).unwrap(),
        ),
    )
    .unwrap();

    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut ids = Vec::with_capacity(RECORDS);
    for (f, start) in (0..RECORDS).step_by(FRAME).enumerate() {
        let mut resource_logs = Vec::new();
        for n in start..start + FRAME {
            let generated = record(n, &mut rng);
            ids.push((generated.trace_id, generated.span_id));
            resource_logs.push(generated.request);
        }
        let prepared = ng_flatten::prepare_log_frame(
            ExportLogsServiceRequest { resource_logs },
            1_700_000_000 * NS as u64,
            None,
        )
        .unwrap();
        assert_eq!(prepared.records, FRAME);
        writer
            .write_frame(
                0,
                &[],
                &prepared.data,
                wal::FrameMeta {
                    entry_count: FRAME,
                    ingestion_ns: TimestampNs((1_700_000_100 + f as u64) * NS as u64),
                    log_ts_range: None,
                },
            )
            .unwrap();
    }
    writer.shutdown_all().unwrap();

    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&wal_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|x| x == "wal") {
            paths.push(path);
        }
    }
    assert_eq!(paths.len(), 1, "one WAL file");
    let scratch = dir.path().join("sealed");
    std::fs::create_dir_all(&scratch).unwrap();
    Fixture {
        path: paths.pop().unwrap(),
        scratch,
        _dir: dir,
        ids,
    }
}

/// A part of the data as one stage reads it.
enum Part {
    Indexed(Vec<u8>),
    Tail(WalScan),
}

/// One materialised record of a part.
struct Row {
    position: u32,
    ts: i64,
    fields: Vec<(String, String)>,
    n: usize,
}

impl Part {
    fn evaluate(&self, query: &LogsFilter) -> PartMatch {
        let plan = query.plan().unwrap();
        match self {
            Part::Indexed(bytes) => plan
                .evaluate_indexed(&IndexReader::open(bytes).unwrap())
                .unwrap(),
            Part::Tail(scan) => plan.evaluate_tail(scan).unwrap(),
        }
    }

    fn rows(&self) -> Vec<Row> {
        let materialized = match self {
            Part::Indexed(bytes) => {
                let reader = IndexReader::open(bytes).unwrap();
                let count = reader.summary().record_count;
                let positions: Vec<u32> = (0..count).collect();
                reader.materialize_rows(&positions).unwrap()
            }
            Part::Tail(scan) => {
                let positions: Vec<u32> = (0..scan.num_rows() as u32).collect();
                scan.materialize_rows(&positions)
            }
        };
        let mut rows = Vec::new();
        for (position, row) in materialized.into_iter().enumerate() {
            let mut n = None;
            for (key, value) in &row.fields {
                if key == "attributes.n" {
                    n = Some(value.parse().unwrap());
                }
            }
            rows.push(Row {
                position: position as u32,
                ts: row.timestamp_ns,
                fields: row.fields,
                n: n.expect("every record carries its number"),
            });
        }
        rows
    }

    fn tiers(&self) -> BTreeMap<String, FieldTier> {
        let mut tiers = BTreeMap::new();
        if let Part::Indexed(bytes) = self {
            for entry in IndexReader::open(bytes).unwrap().field_table().iter() {
                tiers.insert(entry.name.clone(), entry.tier);
            }
        }
        tiers
    }
}

/// The stages: all tail; complete chunks and a tail; sealed.
fn stages(fixture: &Fixture) -> Vec<(&'static str, Vec<Part>)> {
    let len = std::fs::metadata(&fixture.path).unwrap().len();
    let boundaries =
        wal::scan_frame_boundaries(&fixture.path, wal::FrameRange::new(HEADER, len)).unwrap();
    let chunks = wal::prefix::chunk_boundaries(&boundaries, HEADER, MIN_ENTRIES);
    assert!(chunks.len() >= 2, "the fixture spans several chunks");

    let open = || std::fs::File::open(&fixture.path).unwrap();
    let all_tail =
        WalScan::scan_flattened_range_file(open(), wal::FrameRange::new(HEADER, len), true)
            .unwrap();

    let mut chunked = Vec::new();
    for chunk in &chunks {
        let (_, bytes) = ng_index::index_logs_range(&fixture.path, chunk.range).unwrap();
        chunked.push(Part::Indexed(bytes));
    }
    let tail_begin = wal::prefix::tail_start(&chunks, HEADER);
    assert!(tail_begin < len, "the fixture leaves a tail");
    chunked.push(Part::Tail(
        WalScan::scan_flattened_range_file(open(), wal::FrameRange::new(tail_begin, len), true)
            .unwrap(),
    ));

    let sealed_path = fixture.scratch.join("sealed.sfst");
    ng_index::index_logs_file(&fixture.path, &sealed_path, &ng_index::Metrics::new()).unwrap();
    let sealed = std::fs::read(&sealed_path).unwrap();

    vec![
        ("tail", vec![Part::Tail(all_tail)]),
        ("chunks and tail", chunked),
        ("sealed", vec![Part::Indexed(sealed)]),
    ]
}

// ---------------------------------------------------------------------------
// The reference
// ---------------------------------------------------------------------------

/// A record as the reference reads it.
struct Record<'a> {
    row: &'a Row,
    trace_id: Option<[u8; 16]>,
    span_id: Option<[u8; 8]>,
}

impl Record<'_> {
    fn values(&self, key: &str) -> Vec<&str> {
        let mut values = Vec::new();
        for (k, v) in &self.row.fields {
            if k == key {
                values.push(v.as_str());
            }
        }
        values
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RefLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
    Unknown,
    Null,
}

fn ref_level_name(name: &str) -> RefLevel {
    match name {
        "trace" => RefLevel::Trace,
        "debug" => RefLevel::Debug,
        "info" => RefLevel::Info,
        "warn" => RefLevel::Warn,
        "error" => RefLevel::Error,
        "fatal" => RefLevel::Fatal,
        "unknown" => RefLevel::Unknown,
        other => panic!("level {other}"),
    }
}

fn ref_number_level(value: &str) -> Option<RefLevel> {
    let n: i64 = value.parse().ok()?;
    Some(match n {
        1..=4 => RefLevel::Trace,
        5..=8 => RefLevel::Debug,
        9..=12 => RefLevel::Info,
        13..=16 => RefLevel::Warn,
        17..=20 => RefLevel::Error,
        21..=24 => RefLevel::Fatal,
        _ => return None,
    })
}

fn ref_text_level(value: &str) -> Option<RefLevel> {
    let words: [(&str, RefLevel); 21] = [
        ("trace", RefLevel::Trace),
        ("verbose", RefLevel::Trace),
        ("dbg", RefLevel::Debug),
        ("debug", RefLevel::Debug),
        ("notice", RefLevel::Info),
        ("info", RefLevel::Info),
        ("information", RefLevel::Info),
        ("informational", RefLevel::Info),
        ("warn", RefLevel::Warn),
        ("warning", RefLevel::Warn),
        ("err", RefLevel::Error),
        ("error", RefLevel::Error),
        ("crit", RefLevel::Fatal),
        ("critical", RefLevel::Fatal),
        ("alert", RefLevel::Fatal),
        ("emerg", RefLevel::Fatal),
        ("fatal", RefLevel::Fatal),
        ("panic", RefLevel::Fatal),
        ("warn", RefLevel::Warn),
        ("err", RefLevel::Error),
        ("info", RefLevel::Info),
    ];
    for (word, level) in words {
        if value.eq_ignore_ascii_case(word) {
            return Some(level);
        }
    }
    None
}

/// The levels of a record (a set, should a field have several values).
fn ref_levels(record: &Record) -> BTreeSet<RefLevel> {
    let numbers = record.values("severity_number");
    let texts = record.values("severity_text");
    let mut levels = BTreeSet::new();
    for v in &numbers {
        levels.extend(ref_number_level(v));
    }
    if levels.is_empty() {
        for v in &texts {
            levels.extend(ref_text_level(v));
        }
    }
    if levels.is_empty() {
        levels.insert(if numbers.is_empty() && texts.is_empty() {
            RefLevel::Null
        } else {
            RefLevel::Unknown
        });
    }
    levels
}

/// A numeric comparison of a stored text with an operand, as text read as a
/// number: an integer when both are integers, else a float; anything that
/// does not read as a number does not match.
fn ref_compare(value: &str, operand: &str, holds: fn(std::cmp::Ordering) -> bool) -> bool {
    if let (Ok(v), Ok(o)) = (value.parse::<i64>(), operand.parse::<i64>()) {
        return holds(v.cmp(&o));
    }
    let (Ok(v), Ok(o)) = (value.parse::<f64>(), operand.parse::<f64>()) else {
        return false;
    };
    v.partial_cmp(&o).is_some_and(holds)
}

fn ref_condition(condition: &Condition, record: &Record) -> bool {
    let key = condition.key.as_str();
    if key == "level" {
        let levels = ref_levels(record);
        let in_list = |list: &[Option<String>]| {
            list.iter().any(|v| match v {
                None => levels.contains(&RefLevel::Null),
                Some(name) => levels.contains(&ref_level_name(name)),
            })
        };
        let bound = |name: &str, holds: fn(std::cmp::Ordering) -> bool| {
            let bound = ref_level_name(name);
            levels
                .iter()
                .any(|l| *l <= RefLevel::Fatal && holds(l.cmp(&bound)))
        };
        return match &condition.operator {
            Operator::In(list) => in_list(list),
            Operator::NotIn(list) => !in_list(list),
            Operator::Gt(v) => bound(v, |o| o.is_gt()),
            Operator::Gte(v) => bound(v, |o| o.is_ge()),
            Operator::Lt(v) => bound(v, |o| o.is_lt()),
            Operator::Lte(v) => bound(v, |o| o.is_le()),
            other => panic!("level {other:?}"),
        };
    }
    if key == "trace_id" || key == "span_id" {
        let id: Option<Vec<u8>> = if key == "trace_id" {
            record.trace_id.map(|id| id.to_vec())
        } else {
            record.span_id.map(|id| id.to_vec())
        };
        let Operator::In(list) = &condition.operator else {
            panic!("ids take in");
        };
        return list.iter().any(|v| {
            let v = v.as_deref().unwrap();
            let mut bytes = Vec::new();
            for i in 0..v.len() / 2 {
                bytes.push(u8::from_str_radix(&v[2 * i..2 * i + 2], 16).unwrap());
            }
            id.as_deref() == Some(&bytes[..])
        });
    }

    let values = record.values(key);
    let in_list = |list: &[Option<String>]| {
        list.iter().any(|v| match v {
            None => values.is_empty(),
            Some(v) => values.contains(&v.as_str()),
        })
    };
    match &condition.operator {
        Operator::In(list) => in_list(list),
        Operator::NotIn(list) => !in_list(list),
        Operator::Contains(term) => {
            let term = term.to_lowercase();
            values.iter().any(|v| v.to_lowercase().contains(&term))
        }
        Operator::Regex(source) => {
            let regex = regex::Regex::new(&format!("^(?:{source})$")).unwrap();
            values.iter().any(|v| regex.is_match(v))
        }
        Operator::Gt(o) => values.iter().any(|v| ref_compare(v, o, |c| c.is_gt())),
        Operator::Gte(o) => values.iter().any(|v| ref_compare(v, o, |c| c.is_ge())),
        Operator::Lt(o) => values.iter().any(|v| ref_compare(v, o, |c| c.is_lt())),
        Operator::Lte(o) => values.iter().any(|v| ref_compare(v, o, |c| c.is_le())),
    }
}

fn ref_text(text: &Text, record: &Record) -> bool {
    let needle = text.value.to_lowercase();
    for (key, value) in &record.row.fields {
        let in_scope = match text.scope {
            TextScope::All => true,
            TextScope::Body => key == "body" || key.starts_with("body."),
        };
        if !in_scope {
            continue;
        }
        let hit = match text.matching {
            TextMatch::Contains => value.to_lowercase().contains(&needle),
            TextMatch::Equals => *value == text.value,
        };
        if hit {
            return true;
        }
    }
    false
}

/// What the reference finds in a part, as positions.
#[derive(Debug, PartialEq, Eq)]
struct Found {
    conditions: Vec<Vec<u32>>,
    text: Option<Vec<u32>>,
    matched: Vec<u32>,
    without: BTreeMap<String, Vec<u32>>,
}

fn reference(query: &LogsFilter, rows: &[Row], fixture: &Fixture) -> Found {
    let mut conditions = vec![Vec::new(); query.conditions.len()];
    let mut text = query.text.as_ref().map(|_| Vec::new());
    let mut matched = Vec::new();
    let keys: BTreeSet<&str> = query.conditions.iter().map(|c| c.key.as_str()).collect();
    let mut without: BTreeMap<String, Vec<u32>> =
        keys.iter().map(|k| (k.to_string(), Vec::new())).collect();
    for row in rows {
        if !(AFTER * NS..BEFORE * NS).contains(&row.ts) {
            continue;
        }
        let (trace_id, span_id) = fixture.ids[row.n];
        let record = Record {
            row,
            trace_id,
            span_id,
        };
        let mut holds = Vec::with_capacity(query.conditions.len());
        for (i, condition) in query.conditions.iter().enumerate() {
            let hit = ref_condition(condition, &record);
            if hit {
                conditions[i].push(row.position);
            }
            holds.push(hit);
        }
        let text_hit = match &query.text {
            Some(t) => {
                let hit = ref_text(t, &record);
                if hit {
                    text.as_mut().unwrap().push(row.position);
                }
                hit
            }
            None => true,
        };
        if text_hit && holds.iter().all(|h| *h) {
            matched.push(row.position);
        }
        for key in &keys {
            let mut all = text_hit;
            for (condition, hit) in query.conditions.iter().zip(&holds) {
                if condition.key != *key {
                    all &= *hit;
                }
            }
            if all {
                without.get_mut(*key).unwrap().push(row.position);
            }
        }
    }
    for list in &mut conditions {
        list.sort_unstable();
    }
    if let Some(list) = text.as_mut() {
        list.sort_unstable();
    }
    matched.sort_unstable();
    for list in without.values_mut() {
        list.sort_unstable();
    }
    Found {
        conditions,
        text,
        matched,
        without,
    }
}

fn found(query: &LogsFilter, m: &PartMatch) -> Found {
    let mut conditions = Vec::new();
    for condition in m.conditions() {
        conditions.push(condition.positions.to_vec());
    }
    let mut without = BTreeMap::new();
    for condition in &query.conditions {
        without.insert(
            condition.key.clone(),
            m.matched_without(&condition.key).to_vec(),
        );
    }
    Found {
        conditions,
        text: m.text().map(|t| t.positions.to_vec()),
        matched: m.matched().to_vec(),
        without,
    }
}

// ---------------------------------------------------------------------------
// The cases
// ---------------------------------------------------------------------------

fn c(key: &str, operator: Operator) -> Condition {
    Condition {
        key: key.to_string(),
        operator,
    }
}

fn list(values: &[Option<&str>]) -> Vec<Option<String>> {
    values.iter().map(|v| v.map(str::to_string)).collect()
}

fn text(value: &str, matching: TextMatch, scope: TextScope) -> Option<Text> {
    Some(Text {
        value: value.to_string(),
        matching,
        scope,
    })
}

fn query(conditions: Vec<Condition>, text: Option<Text>) -> LogsFilter {
    LogsFilter {
        after: AFTER,
        before: BEFORE,
        conditions,
        text,
    }
}

/// Every operator on every class of field, `null`, the ids, `level`, free
/// text, and combinations with several conditions on one key.
fn cases() -> BTreeMap<&'static str, LogsFilter> {
    use Operator::*;
    let q = |conditions| query(conditions, None);
    BTreeMap::from([
        (
            "low in",
            q(vec![c(
                "resource.attributes.service.name",
                In(list(&[Some("checkout")])),
            )]),
        ),
        (
            "low in absent value",
            q(vec![c(
                "resource.attributes.service.name",
                In(list(&[Some("nope")])),
            )]),
        ),
        (
            "mid in",
            q(vec![c(
                "resource.attributes.host.name",
                In(list(&[Some("h1"), Some("h149")])),
            )]),
        ),
        (
            "mid not_in",
            q(vec![c(
                "resource.attributes.host.name",
                NotIn(list(&[Some("h1")])),
            )]),
        ),
        (
            "high in",
            q(vec![c(
                "attributes.req.id",
                In(list(&[
                    Some("r300"),
                    Some("r1234"),
                    Some("r2700"),
                    Some("r99999"),
                ])),
            )]),
        ),
        (
            "high in null",
            q(vec![c("attributes.req.id", In(list(&[None])))]),
        ),
        (
            "high in value or null",
            q(vec![c(
                "attributes.req.id",
                In(list(&[Some("r1501"), None])),
            )]),
        ),
        (
            "high not_in",
            q(vec![c(
                "attributes.req.id",
                NotIn(list(&[Some("r700"), Some("r1500")])),
            )]),
        ),
        (
            "high not_in null",
            q(vec![c("attributes.req.id", NotIn(list(&[None])))]),
        ),
        (
            "high not_in value and null",
            q(vec![c(
                "attributes.req.id",
                NotIn(list(&[Some("r1502"), None])),
            )]),
        ),
        (
            "high contains",
            q(vec![c("attributes.req.id", Contains("R12".into()))]),
        ),
        (
            "high regex",
            q(vec![c("attributes.req.id", Regex("r3[0-9][0-9]".into()))]),
        ),
        (
            "high gt",
            q(vec![c("attributes.bytes", Gt("20000".into()))]),
        ),
        (
            "high lte",
            q(vec![c("attributes.bytes", Lte("3000".into()))]),
        ),
        (
            "mid gte",
            q(vec![c("attributes.latency", Gte("250".into()))]),
        ),
        (
            "mid regex",
            q(vec![c("attributes.user", Regex("u1.*".into()))]),
        ),
        (
            "mid contains",
            q(vec![c("attributes.user", Contains("U39".into()))]),
        ),
        (
            "mid in null",
            q(vec![c("attributes.user", In(list(&[None])))]),
        ),
        (
            "code in value or null",
            q(vec![c("attributes.code", In(list(&[Some("500"), None])))]),
        ),
        (
            "code in empty value",
            q(vec![c("attributes.code", In(list(&[Some("")])))]),
        ),
        (
            "code not_in",
            q(vec![c("attributes.code", NotIn(list(&[Some("500")])))]),
        ),
        (
            "code not_in value and null",
            q(vec![c(
                "attributes.code",
                NotIn(list(&[Some("500"), None])),
            )]),
        ),
        (
            "code gt int",
            q(vec![c("attributes.code", Gt("400".into()))]),
        ),
        (
            "code gte exponent",
            q(vec![c("attributes.code", Gte("5e2".into()))]),
        ),
        (
            "code lt decimal",
            q(vec![c("attributes.code", Lt("1.6".into()))]),
        ),
        (
            "code lte negative",
            q(vec![c("attributes.code", Lte("-3".into()))]),
        ),
        (
            "code gt beyond i64",
            q(vec![c("attributes.code", Gt("9223372036854775807".into()))]),
        ),
        (
            "code range",
            q(vec![
                c("attributes.code", Gte("400".into())),
                c("attributes.code", Lt("501".into())),
            ]),
        ),
        (
            "code regex",
            q(vec![c("attributes.code", Regex("5.*".into()))]),
        ),
        (
            "tags in",
            q(vec![c("attributes.tags[]", In(list(&[Some("a")])))]),
        ),
        (
            "tags not_in",
            q(vec![c("attributes.tags[]", NotIn(list(&[Some("b")])))]),
        ),
        (
            "tags contains",
            q(vec![c("attributes.tags[]", Contains("alp".into()))]),
        ),
        (
            "tags in null",
            q(vec![c("attributes.tags[]", In(list(&[None])))]),
        ),
        (
            "body contains",
            q(vec![c("body", Contains("TIMEOUT".into()))]),
        ),
        (
            "body path in",
            q(vec![c(
                "body.user.name",
                In(list(&[Some("x"), Some("x1")])),
            )]),
        ),
        (
            "body path contains",
            q(vec![c("body.msg", Contains("here".into()))]),
        ),
        ("event in null", q(vec![c("event_name", In(list(&[None])))])),
        (
            "event in",
            q(vec![c("event_name", In(list(&[Some("evt.login")])))]),
        ),
        (
            "scope not_in null",
            q(vec![c("scope.name", NotIn(list(&[None])))]),
        ),
        (
            "severity_number gt",
            q(vec![c("severity_number", Gt("20".into()))]),
        ),
        (
            "severity_text regex",
            q(vec![c("severity_text", Regex("(?i)warn.*".into()))]),
        ),
        ("level in", q(vec![c("level", In(list(&[Some("warn")])))])),
        (
            "level in unknown",
            q(vec![c("level", In(list(&[Some("unknown")])))]),
        ),
        ("level in null", q(vec![c("level", In(list(&[None])))])),
        (
            "level in fatal or null",
            q(vec![c("level", In(list(&[Some("fatal"), None])))]),
        ),
        (
            "level not_in",
            q(vec![c(
                "level",
                NotIn(list(&[Some("debug"), Some("unknown")])),
            )]),
        ),
        ("level gte", q(vec![c("level", Gte("warn".into()))])),
        ("level gt", q(vec![c("level", Gt("error".into()))])),
        ("level lt", q(vec![c("level", Lt("info".into()))])),
        ("level lte", q(vec![c("level", Lte("trace".into()))])),
        (
            "level range",
            q(vec![
                c("level", Gte("debug".into())),
                c("level", Lte("warn".into())),
                c("level", NotIn(list(&[Some("info")]))),
            ]),
        ),
        (
            "trace id",
            q(vec![c(
                "trace_id",
                In(list(&[
                    Some(TRACE_IDS[0]),
                    Some("A1A2A3A4A5A6A7A8A9AAABACADAEAFB0"),
                ])),
            )]),
        ),
        (
            "span id",
            q(vec![c("span_id", In(list(&[Some(SPAN_IDS[2])])))]),
        ),
        (
            "text body contains",
            query(
                Vec::new(),
                text("timeout", TextMatch::Contains, TextScope::Body),
            ),
        ),
        (
            "text all contains",
            query(Vec::new(), text("ALP", TextMatch::Contains, TextScope::All)),
        ),
        (
            "text all equals",
            query(Vec::new(), text("r1201", TextMatch::Equals, TextScope::All)),
        ),
        (
            "text body equals",
            query(Vec::new(), text("x", TextMatch::Equals, TextScope::Body)),
        ),
        (
            "text never matches names",
            query(
                Vec::new(),
                text("req.id", TextMatch::Contains, TextScope::All),
            ),
        ),
        (
            "combined",
            query(
                vec![
                    c(
                        "resource.attributes.service.name",
                        In(list(&[Some("checkout")])),
                    ),
                    c("level", Gte("warn".into())),
                    c("attributes.code", NotIn(list(&[Some("abc"), None]))),
                    c("attributes.code", Lt("600".into())),
                    c("attributes.req.id", NotIn(list(&[Some("r12")]))),
                    c(
                        "trace_id",
                        In(list(&[Some(TRACE_IDS[1]), Some(TRACE_IDS[2])])),
                    ),
                ],
                text("timeout", TextMatch::Contains, TextScope::Body),
            ),
        ),
        (
            "combined without text",
            q(vec![
                c("attributes.tags[]", In(list(&[Some("a"), Some("c")]))),
                c("attributes.latency", Lt("300".into())),
                c("attributes.bytes", Gte("1000".into())),
                c("level", NotIn(list(&[None]))),
            ]),
        ),
    ])
}

#[test]
fn the_plan_equals_a_plain_scan_at_every_stage() {
    let fixture = write_fixture();
    let cases = cases();
    for (stage, parts) in stages(&fixture) {
        for part in &parts {
            let rows = part.rows();
            for (name, query) in &cases {
                let got = found(query, &part.evaluate(query));
                let expected = reference(query, &rows, &fixture);
                assert_eq!(got, expected, "{stage}: {name}");
            }
        }
    }
}

/// Everything a part's match holds, as positions.
#[derive(Debug, PartialEq, Eq)]
struct Whole {
    universe: u32,
    scope: Vec<u32>,
    found: Found,
    answers: Vec<(At, Answered)>,
}

fn whole(query: &LogsFilter, m: &PartMatch) -> Whole {
    Whole {
        universe: m.scope().universe(),
        scope: m.scope().to_vec(),
        found: found(query, m),
        answers: m.answers(),
    }
}

/// A window inside `within`, in nanoseconds: with edges on whole seconds
/// where `within` holds them (what a page covers) or anywhere.
fn draw_window(rng: &mut Rng, within: &std::ops::Range<i64>) -> std::ops::Range<i64> {
    let span = (within.end - within.start) as usize;
    let mut edges = [0i64; 2];
    let whole_seconds = rng.below(2) == 0;
    for edge in &mut edges {
        let at = within.start + rng.below(span + 1) as i64;
        *edge = if whole_seconds {
            (at.div_euclid(NS) * NS).max(within.start)
        } else {
            at
        };
    }
    edges[0].min(edges[1])..edges[0].max(edges[1])
}

/// What the page of `search` rests on: a part evaluated once over a window
/// and narrowed to a window inside it holds what evaluating it over the
/// inner window finds, set by set, for every case and every part.
#[test]
fn a_match_narrowed_to_an_inner_window_is_the_match_of_that_window() {
    let fixture = write_fixture();
    let mut cases = cases();
    cases.insert("no condition", query(Vec::new(), None));
    // The records span T0 - 10 s to T0 + 60 s.
    let all = (T0_S - 12) * NS..(T0_S + 62) * NS;
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut narrowings = 0;
    let mut not_empty = 0;
    for (stage, parts) in stages(&fixture) {
        for (p, part) in parts.iter().enumerate() {
            let reader = match part {
                Part::Indexed(bytes) => Some(IndexReader::open(bytes).unwrap()),
                Part::Tail(_) => None,
            };
            let evaluate = |plan: &sfsq::logs::FilterPlan| match part {
                Part::Indexed(_) => plan.evaluate_indexed(reader.as_ref().unwrap()).unwrap(),
                Part::Tail(scan) => plan.evaluate_tail(scan).unwrap(),
            };
            for (name, query) in &cases {
                let plan = query.plan().unwrap();
                // The case's own window, then drawn ones.
                let mut outers = vec![plan.window_ns()];
                for _ in 0..4 {
                    outers.push(draw_window(&mut rng, &all));
                }
                for outer in outers {
                    let over_outer = evaluate(&plan.with_window(outer.clone()));
                    // The window itself, nothing of it, its last second
                    // (what a page that ends there leaves), then drawn ones.
                    let mut inners = vec![
                        outer.clone(),
                        outer.end..outer.end,
                        (outer.end - NS).max(outer.start)..outer.end,
                    ];
                    for _ in 0..6 {
                        inners.push(draw_window(&mut rng, &outer));
                    }
                    for inner in inners {
                        let mut narrowed = over_outer.clone();
                        match part {
                            Part::Indexed(_) => narrowed
                                .narrow_indexed(reader.as_ref().unwrap(), inner.clone())
                                .unwrap(),
                            Part::Tail(scan) => narrowed.narrow_tail(scan, inner.clone()),
                        }
                        let expected = evaluate(&plan.with_window(inner.clone()));
                        narrowings += 1;
                        if !expected.matched().is_empty() {
                            not_empty += 1;
                        }
                        assert_eq!(
                            whole(query, &narrowed),
                            whole(query, &expected),
                            "{stage}, part {p}: {name}: {outer:?} narrowed to {inner:?}"
                        );
                    }
                }
            }
        }
    }
    // The property is not held by empty sets alone.
    assert!(
        not_empty * 4 > narrowings,
        "{not_empty} of {narrowings} narrowings have a match"
    );
}

#[test]
fn the_parts_cover_every_field_class_and_value_kind() {
    let fixture = write_fixture();
    let mut indexed = 0;
    for (stage, parts) in stages(&fixture) {
        for part in &parts {
            let tiers = part.tiers();
            if tiers.is_empty() {
                continue;
            }
            indexed += 1;
            let tier = |field: &str| tiers.get(field).copied();
            assert_eq!(
                [
                    tier("resource.attributes.service.name"),
                    tier("resource.attributes.host.name"),
                    tier("attributes.user"),
                    tier("attributes.req.id"),
                    tier("attributes.bytes"),
                    tier("severity_text"),
                ],
                [
                    Some(FieldTier::Low),
                    Some(FieldTier::Mid),
                    Some(FieldTier::Mid),
                    Some(FieldTier::High),
                    Some(FieldTier::High),
                    Some(FieldTier::Low),
                ],
                "{stage}"
            );
        }
    }
    assert_eq!(indexed, 3, "two chunks and the sealed file");

    // The window leaves records out at both ends, and the generated kinds
    // reach the stored values.
    let parts = stages(&fixture).pop().unwrap().1;
    let rows = parts[0].rows();
    let mut outside = 0;
    let mut stored: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for row in &rows {
        if !(AFTER * NS..BEFORE * NS).contains(&row.ts) {
            outside += 1;
        }
        for (key, value) in &row.fields {
            for watched in [
                "attributes.code",
                "severity_number",
                "body.user.name",
                "body.status",
            ] {
                if key == watched {
                    stored.entry(watched).or_default().insert(value.clone());
                }
            }
        }
    }
    assert!(outside > 100, "{outside} records outside the window");
    for (key, value) in [
        ("attributes.code", "1.5"),
        ("attributes.code", "5e2"),
        ("attributes.code", ""),
        ("severity_number", "30"),
        ("severity_number", "-2"),
        ("body.user.name", "x1"),
        ("body.status", "ok"),
    ] {
        assert!(stored[key].contains(value), "{key}={value:?} is stored");
    }
}

#[test]
fn a_sealed_file_names_the_conditions_that_read_rows() {
    use Operator::*;
    let fixture = write_fixture();
    let sealed = stages(&fixture).pop().unwrap().1.pop().unwrap();
    let cases: Vec<(&str, Condition, Answered)> = vec![
        (
            "low in",
            c(
                "resource.attributes.service.name",
                In(list(&[Some("cart")])),
            ),
            Answered::Index,
        ),
        (
            "low contains",
            c("resource.attributes.service.name", Contains("ar".into())),
            Answered::Index,
        ),
        (
            "mid regex",
            c("attributes.user", Regex("u1.*".into())),
            Answered::Index,
        ),
        (
            "mid not_in null",
            c("attributes.user", NotIn(list(&[None]))),
            Answered::Index,
        ),
        (
            "high in",
            c("attributes.req.id", In(list(&[Some("r5")]))),
            Answered::Index,
        ),
        (
            "high not_in",
            c("attributes.req.id", NotIn(list(&[Some("r5")]))),
            Answered::Index,
        ),
        (
            "high in null",
            c("attributes.req.id", In(list(&[None]))),
            Answered::Rows,
        ),
        (
            "high contains",
            c("attributes.req.id", Contains("r5".into())),
            Answered::Rows,
        ),
        (
            "high gt",
            c("attributes.bytes", Gt("5".into())),
            Answered::Rows,
        ),
        ("level", c("level", Gte("warn".into())), Answered::Index),
        (
            "trace id",
            c("trace_id", In(list(&[Some(TRACE_IDS[0])]))),
            Answered::Rows,
        ),
    ];
    for (name, condition, answered) in cases {
        let equals = query(
            vec![condition.clone()],
            text("r42", TextMatch::Equals, TextScope::All),
        );
        assert_eq!(
            sealed.evaluate(&equals).answers(),
            vec![(At::Condition(0), answered), (At::Text, Answered::Index)],
            "{name}"
        );
    }

    // Free text `contains` walks the values of the high class fields.
    let contains = query(Vec::new(), text("r42", TextMatch::Contains, TextScope::All));
    assert_eq!(
        sealed.evaluate(&contains).answers(),
        vec![(At::Text, Answered::Rows)]
    );
}

/// A tail scanned without its ids refuses an id condition instead of
/// answering it wrong.
#[test]
fn a_tail_without_ids_refuses_an_id_condition() {
    let fixture = write_fixture();
    let scan = WalScan::scan_flattened(Path::new(&fixture.path)).unwrap();
    let plan = query(
        vec![c("span_id", Operator::In(list(&[Some(SPAN_IDS[0])])))],
        None,
    )
    .plan()
    .unwrap();
    assert!(matches!(
        plan.evaluate_tail(&scan),
        Err(sfsq::logs::FilterEvalError::NoIds)
    ));
}

// ---------------------------------------------------------------------------
// The statistics over the plan (`sfsq::logs::StatsRun`) against the reference
// ---------------------------------------------------------------------------

/// Each stage of [`stages`] as the one file the statistics read.
fn file_sources(fixture: &Fixture) -> Vec<(&'static str, FileSource)> {
    let len = std::fs::metadata(&fixture.path).unwrap().len();
    let desc = || FileDesc {
        id: file_registry::FileId::new(
            Identity::new(
                MachineId::new(uuid::Uuid::from_u128(0x5151)).unwrap(),
                InstanceId::new(uuid::Uuid::from_u128(7)).unwrap(),
            ),
            0,
            1,
            0,
        ),
        min_s: (T0_S - 10) as u32,
        max_s: (T0_S + 60) as u32,
        kind: FileKind::Sealed,
    };

    let boundaries =
        wal::scan_frame_boundaries(&fixture.path, wal::FrameRange::new(HEADER, len)).unwrap();
    let chunks = wal::prefix::chunk_boundaries(&boundaries, HEADER, MIN_ENTRIES);
    let mut indexed = Vec::new();
    for chunk in &chunks {
        let (summary, bytes) = ng_index::index_logs_range(&fixture.path, chunk.range).unwrap();
        indexed.push(IndexedPart {
            summary,
            source: sfsq::Source::Memory(Arc::new(bytes)),
        });
    }
    let tail_begin = wal::prefix::tail_start(&chunks, HEADER);

    let sealed_path = fixture.scratch.join("sealed-stats.sfst");
    ng_index::index_logs_file(&fixture.path, &sealed_path, &ng_index::Metrics::new()).unwrap();
    let sealed_bytes = std::fs::read(&sealed_path).unwrap();
    let summary = IndexReader::open(&sealed_bytes).unwrap().summary().clone();

    vec![
        (
            "tail",
            FileSource {
                file: desc(),
                indexed: Vec::new(),
                tail: Some(TailPart {
                    path: fixture.path.clone(),
                    range: wal::FrameRange::new(HEADER, len),
                    file: Arc::new(std::fs::File::open(&fixture.path).unwrap()),
                }),
            },
        ),
        (
            "chunks and tail",
            FileSource {
                file: desc(),
                indexed,
                tail: Some(TailPart {
                    path: fixture.path.clone(),
                    range: wal::FrameRange::new(tail_begin, len),
                    file: Arc::new(std::fs::File::open(&fixture.path).unwrap()),
                }),
            },
        ),
        (
            "sealed",
            FileSource {
                file: desc(),
                indexed: vec![IndexedPart {
                    summary,
                    source: sfsq::Source::File(sealed_path),
                }],
                tail: None,
            },
        ),
    ]
}

/// One question of the statistics.
struct StatsCase {
    filter: LogsFilter,
    step: u32,
    origin: i64,
    by: Option<&'static str>,
    values: Vec<&'static str>,
    by_limit: usize,
    values_limit: usize,
}

impl StatsCase {
    fn query(&self, part: (i64, i64)) -> StatsQuery {
        StatsQuery {
            plan: self.filter.plan().unwrap(),
            part: part.0 as u32..part.1 as u32,
            timeline: Some(TimelineAsk {
                step: self.step,
                origin: self.origin,
                by: self.by.map(str::to_string),
            }),
            values: self.values.iter().map(|k| k.to_string()).collect(),
            by_limit: self.by_limit,
            values_limit: self.values_limit,
        }
    }
}

/// The values a record has for `key` as the statistics count them: its
/// distinct values, or its level (`None` for null).
fn ref_values_of(record: &Record, key: &str) -> Vec<Option<String>> {
    if key == "level" {
        let mut out = Vec::new();
        for level in ref_levels(record) {
            out.push(match level {
                RefLevel::Trace => Some("trace".to_string()),
                RefLevel::Debug => Some("debug".to_string()),
                RefLevel::Info => Some("info".to_string()),
                RefLevel::Warn => Some("warn".to_string()),
                RefLevel::Error => Some("error".to_string()),
                RefLevel::Fatal => Some("fatal".to_string()),
                RefLevel::Unknown => Some("unknown".to_string()),
                RefLevel::Null => None,
            });
        }
        return out;
    }
    let mut out: Vec<Option<String>> = Vec::new();
    for v in record.values(key) {
        let v = Some(v.to_string());
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// Whether a record meets the query, leaving out the conditions on `without`.
fn ref_matches(filter: &LogsFilter, record: &Record, without: Option<&str>) -> bool {
    for condition in &filter.conditions {
        if Some(condition.key.as_str()) != without && !ref_condition(condition, record) {
            return false;
        }
    }
    filter.text.as_ref().is_none_or(|t| ref_text(t, record))
}

#[derive(Default)]
struct RefBucket {
    count: u64,
    by: BTreeMap<Option<String>, u64>,
    uncounted: u64,
}

#[derive(Default)]
struct RefValues {
    matches: u64,
    null: u64,
    counts: BTreeMap<String, u64>,
    counted: bool,
    uncounted_records: u64,
    distinct: u64,
}

fn most_then_value(a: &(String, u64), b: &(String, u64)) -> std::cmp::Ordering {
    b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0))
}

/// What the statistics of `case` over `part` (seconds) must be, from the
/// records of the stage's parts. A field of high class in an indexed part
/// leaves that part's records uncounted.
fn ref_stats(case: &StatsCase, parts: &[Part], part: (i64, i64), fixture: &Fixture) -> Stats {
    let step = i64::from(case.step);
    let mut buckets: BTreeMap<i64, RefBucket> = BTreeMap::new();
    let mut values: Vec<RefValues> = Vec::new();
    for _ in &case.values {
        values.push(RefValues::default());
    }
    let mut timeline_uncounted_parts = 0;
    let mut values_uncounted_parts = vec![0u64; case.values.len()];
    for p in parts {
        let rows = p.rows();
        let tiers = p.tiers();
        let high = |key: &str| key != "level" && tiers.get(key) == Some(&FieldTier::High);
        let mut part_uncounted = false;
        let mut values_uncounted = vec![false; case.values.len()];
        for row in &rows {
            let second = row.ts.div_euclid(NS);
            if !(part.0..part.1).contains(&second) {
                continue;
            }
            let (trace_id, span_id) = fixture.ids[row.n];
            let record = Record {
                row,
                trace_id,
                span_id,
            };
            if ref_matches(&case.filter, &record, None) {
                let k = (second - case.origin).div_euclid(step);
                let bucket = buckets.entry(k).or_default();
                bucket.count += 1;
                if let Some(by) = case.by {
                    if high(by) {
                        bucket.uncounted += 1;
                        part_uncounted = true;
                    } else {
                        let found = ref_values_of(&record, by);
                        if found.is_empty() {
                            *bucket.by.entry(None).or_insert(0) += 1;
                        }
                        for v in found {
                            *bucket.by.entry(v).or_insert(0) += 1;
                        }
                    }
                }
            }
            for (k, key) in case.values.iter().enumerate() {
                if !ref_matches(&case.filter, &record, Some(key)) {
                    continue;
                }
                let acc = &mut values[k];
                acc.matches += 1;
                if high(key) {
                    acc.uncounted_records += 1;
                    values_uncounted[k] = true;
                    continue;
                }
                acc.counted = true;
                let found = ref_values_of(&record, key);
                if found.is_empty() {
                    acc.null += 1;
                }
                for v in found {
                    match v {
                        Some(v) => *acc.counts.entry(v).or_insert(0) += 1,
                        None => acc.null += 1,
                    }
                }
            }
        }
        timeline_uncounted_parts += u64::from(part_uncounted);
        for (k, key) in case.values.iter().enumerate() {
            if values_uncounted[k] {
                values_uncounted_parts[k] += 1;
                let mut distinct = BTreeSet::new();
                for row in &rows {
                    for (field, value) in &row.fields {
                        if field == key {
                            distinct.insert(value.clone());
                        }
                    }
                }
                values[k].distinct = values[k].distinct.max(distinct.len() as u64);
            }
        }
    }

    // The listed values of `by`: the most matches, then by value.
    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    for bucket in buckets.values() {
        for (v, count) in &bucket.by {
            if let Some(v) = v {
                *totals.entry(v.clone()).or_insert(0) += count;
            }
        }
    }
    let mut listed: Vec<(String, u64)> = totals.into_iter().collect();
    listed.sort_by(most_then_value);
    let cut = listed.len() > case.by_limit;
    listed.truncate(case.by_limit);

    // The series: the listed values, then `None` when a slot holds records
    // without the field.
    let mut series: Vec<Option<String>> = Vec::new();
    for (v, _) in &listed {
        series.push(Some(v.clone()));
    }
    let null_series = series.len();
    let mut any_null = false;
    for bucket in buckets.values() {
        any_null |= bucket.by.contains_key(&None);
    }
    if any_null {
        series.push(None);
    }

    let mut out_buckets = Vec::new();
    let mut uncounted_records = 0;
    for (k, bucket) in &buckets {
        let start = (case.origin + k * step).max(part.0) as u32;
        let end = (case.origin + (k + 1) * step).min(part.1) as u32;
        let mut by = Vec::new();
        let mut unlisted = 0;
        for (v, count) in &bucket.by {
            if let Some(v) = v
                && !listed.iter().any(|(l, _)| l == v)
            {
                unlisted += count;
            }
        }
        for (i, (v, _)) in listed.iter().enumerate() {
            if let Some(&count) = bucket.by.get(&Some(v.clone())) {
                by.push((i, count));
            }
        }
        if let Some(&count) = bucket.by.get(&None) {
            by.push((null_series, count));
        }
        uncounted_records += bucket.uncounted;
        out_buckets.push(BucketCounts {
            start,
            end,
            count: bucket.count,
            by,
            uncounted: bucket.uncounted,
            unlisted,
        });
    }

    let mut out_values = Vec::new();
    for ((key, acc), uncounted_parts) in case.values.iter().zip(values).zip(values_uncounted_parts)
    {
        // Every part of a stage is one file.
        let uncounted = Uncounted {
            records: acc.uncounted_records,
            files: u64::from(uncounted_parts > 0),
        };
        if !acc.counted && uncounted_parts > 0 {
            out_values.push(KeyValues::NotCountable {
                key: key.to_string(),
                distinct_at_least: acc.distinct,
                uncounted,
            });
            continue;
        }
        let mut list: Vec<(String, u64)> = acc.counts.into_iter().collect();
        list.sort_by(most_then_value);
        let truncated = list.len() > case.values_limit;
        list.truncate(case.values_limit);
        out_values.push(KeyValues::Counted {
            key: key.to_string(),
            matches: acc.matches,
            null: acc.null,
            values: list,
            cut: Vec::new(),
            truncated,
            uncounted: (uncounted_parts > 0).then_some(uncounted),
        });
    }

    Stats {
        timeline: Some(TimelineCounts {
            series,
            cut_series: Vec::new(),
            buckets: out_buckets,
            cut,
            uncounted: (timeline_uncounted_parts > 0).then_some(Uncounted {
                records: uncounted_records,
                files: 1,
            }),
        }),
        values: out_values,
        failed: Vec::new(),
        searched: Vec::new(),
    }
}

fn stats_cases() -> BTreeMap<&'static str, StatsCase> {
    use Operator::*;
    const MANY: usize = 100_000;
    let case = |conditions, text, step, origin, by, values: Vec<&'static str>| StatsCase {
        filter: query(conditions, text),
        step,
        origin,
        by,
        values,
        by_limit: MANY,
        values_limit: MANY,
    };
    BTreeMap::from([
        (
            "every record, no breakdown",
            case(
                vec![],
                None,
                7,
                3,
                None,
                vec![
                    "resource.attributes.service.name",
                    "attributes.user",
                    "level",
                    "attributes.tags[]",
                    "attributes.code",
                    "scope.name",
                    "event_name",
                ],
            ),
        ),
        (
            "level at least warn, by level",
            case(
                vec![c("level", Gte("warn".into()))],
                None,
                10,
                0,
                Some("level"),
                vec!["level", "attributes.code", "scope.name"],
            ),
        ),
        (
            "tags set and text, by tags",
            case(
                vec![c("attributes.tags[]", NotIn(list(&[None])))],
                text("timeout", TextMatch::Contains, TextScope::Body),
                4,
                1,
                Some("attributes.tags[]"),
                vec!["attributes.tags[]", "body.user.name", "event_name"],
            ),
        ),
        (
            "many users: listed and unlisted, truncated values",
            StatsCase {
                by_limit: 200,
                values_limit: 100,
                ..case(
                    vec![c(
                        "resource.attributes.service.name",
                        In(list(&[Some("checkout")])),
                    )],
                    None,
                    5,
                    0,
                    Some("attributes.user"),
                    vec!["attributes.user"],
                )
            },
        ),
        (
            "a field of high class, by it",
            case(
                vec![c("attributes.code", Gte("500".into()))],
                None,
                6,
                2,
                Some("attributes.req.id"),
                vec!["attributes.req.id", "attributes.bytes", "attributes.code"],
            ),
        ),
        (
            "conditions on the keys counted",
            case(
                vec![
                    c("attributes.user", In(list(&[Some("u1"), Some("u2"), None]))),
                    c("attributes.code", Lt("500".into())),
                    c(
                        "resource.attributes.service.name",
                        NotIn(list(&[Some("cart")])),
                    ),
                    c("level", In(list(&[Some("error"), None]))),
                ],
                None,
                1,
                0,
                Some("resource.attributes.host.name"),
                vec![
                    "attributes.user",
                    "attributes.code",
                    "resource.attributes.service.name",
                    "level",
                ],
            ),
        ),
        (
            "regex and contains, by host",
            case(
                vec![
                    c("attributes.user", Regex("u1.*".into())),
                    c("resource.attributes.host.name", Contains("H1".into())),
                ],
                None,
                9,
                -4,
                Some("resource.attributes.host.name"),
                vec!["resource.attributes.host.name", "attributes.tags[]"],
            ),
        ),
        (
            "free text equals over every field, by level",
            case(
                vec![],
                text("r701", TextMatch::Equals, TextScope::All),
                3600,
                0,
                Some("level"),
                vec!["level", "attributes.req.id"],
            ),
        ),
    ])
}

/// The statistics equal the reference at every stage, for every case, over
/// the window and over parts of it.
#[test]
fn the_statistics_equal_a_plain_scan_at_every_stage() {
    let fixture = write_fixture();
    let cases = stats_cases();
    let stages = stages(&fixture);
    let sources = file_sources(&fixture);
    let cancel = tokio_util::sync::CancellationToken::new();
    for ((stage, parts), (source_stage, source)) in stages.iter().zip(&sources) {
        assert_eq!(stage, source_stage);
        for (name, case) in &cases {
            for part in [(AFTER, BEFORE), (AFTER + 3, AFTER + 4), (T0_S + 31, BEFORE)] {
                let mut got = count_one(source, &case.query(part), &cancel);
                assert_eq!(got.failed, Vec::new(), "{stage}: {name}");
                got.searched.clear();
                let expected = ref_stats(case, parts, part, &fixture);
                assert_eq!(got, expected, "{stage}: {name}: part {part:?}");
            }
        }
    }
}

/// The statistics of one file (a run takes its sources, so a copy).
fn count_one(
    file: &FileSource,
    query: &StatsQuery,
    cancel: &tokio_util::sync::CancellationToken,
) -> Stats {
    let mut run = sfsq::logs::StatsRun::new(query.clone());
    run.read(vec![(0, clone_source(file))], cancel).unwrap();
    run.finish()
}

fn clone_source(file: &FileSource) -> FileSource {
    let mut indexed = Vec::new();
    for part in &file.indexed {
        indexed.push(IndexedPart {
            summary: part.summary.clone(),
            source: part.source.clone(),
        });
    }
    FileSource {
        file: file.file.clone(),
        indexed,
        tail: file.tail.as_ref().map(|t| TailPart {
            path: t.path.clone(),
            range: t.range,
            file: Arc::new(std::fs::File::open(&t.path).unwrap()),
        }),
    }
}

/// What a question's calls add up to: per grid slot its count, its
/// breakdown and its uncounted records; per key its matches, null, values
/// and uncounted records.
#[derive(Debug, Default, PartialEq, Eq)]
struct Added {
    buckets: BTreeMap<i64, AddedSlot>,
    values: BTreeMap<String, AddedKey>,
}

/// A slot's count, its breakdown by value, its uncounted records.
type AddedSlot = (u64, BTreeMap<Option<String>, u64>, u64);
/// A key's matches, null, counts by value, uncounted records.
type AddedKey = (u64, u64, BTreeMap<String, u64>, u64);

fn add_calls(calls: &[Stats], step: u32, origin: i64) -> Added {
    let mut added = Added::default();
    for stats in calls {
        let timeline = stats.timeline.as_ref().unwrap();
        for bucket in &timeline.buckets {
            let k = (i64::from(bucket.start) - origin).div_euclid(i64::from(step));
            let slot = added.buckets.entry(k).or_default();
            slot.0 += bucket.count;
            for (i, count) in &bucket.by {
                *slot.1.entry(timeline.series[*i].clone()).or_insert(0) += count;
            }
            slot.2 += bucket.uncounted;
        }
        for values in &stats.values {
            match values {
                KeyValues::Counted {
                    key,
                    matches,
                    null,
                    values,
                    uncounted,
                    ..
                } => {
                    let entry = added.values.entry(key.clone()).or_default();
                    entry.0 += matches;
                    entry.1 += null;
                    for (v, count) in values {
                        *entry.2.entry(v.clone()).or_insert(0) += count;
                    }
                    entry.3 += uncounted.map_or(0, |u| u.records);
                }
                KeyValues::NotCountable { key, uncounted, .. } => {
                    let entry = added.values.entry(key.clone()).or_default();
                    entry.0 += uncounted.records;
                    entry.3 += uncounted.records;
                }
            }
        }
    }
    added
}

/// Any split of the window into calls adds up to the whole: a record is
/// counted once, by the call whose part holds its time, even in a file that
/// spans the calls' edges (late records included).
#[test]
fn the_parts_of_a_window_add_up_to_the_whole() {
    let fixture = write_fixture();
    let cases = stats_cases();
    let sources = file_sources(&fixture);
    let cancel = tokio_util::sync::CancellationToken::new();
    let splits: [&[i64]; 4] = [
        &[AFTER + 1],
        &[AFTER + 17, T0_S + 30],
        &[T0_S + 6, T0_S + 7, T0_S + 8, T0_S + 40],
        &[BEFORE - 1],
    ];
    for (stage, source) in &sources {
        for (name, case) in &cases {
            if case.by_limit < 100_000 {
                // A cut breakdown is not additive by series.
                continue;
            }
            let whole = count_one(source, &case.query((AFTER, BEFORE)), &cancel);
            let expected = add_calls(&[whole], case.step, case.origin);
            for edges in splits {
                let mut bounds = vec![AFTER];
                bounds.extend_from_slice(edges);
                bounds.push(BEFORE);
                let mut calls = Vec::new();
                for pair in bounds.windows(2) {
                    let query = case.query((pair[0], pair[1]));
                    calls.push(count_one(source, &query, &cancel));
                }
                assert_eq!(
                    add_calls(&calls, case.step, case.origin),
                    expected,
                    "{stage}: {name}: edges {edges:?}"
                );
            }
        }
    }
}

/// Whatever the breakdown, the buckets' counts are the matches: listed
/// values, null, uncounted and unlisted account for every record of a
/// single-valued field.
#[test]
fn the_breakdown_accounts_for_every_match() {
    let fixture = write_fixture();
    let sources = file_sources(&fixture);
    let cancel = tokio_util::sync::CancellationToken::new();
    let total_case = StatsCase {
        filter: query(vec![], None),
        step: 5,
        origin: 0,
        by: None,
        values: vec![],
        by_limit: 10,
        values_limit: 10,
    };
    for (stage, source) in &sources {
        let total = count_one(source, &total_case.query((AFTER, BEFORE)), &cancel);
        let mut expected = Vec::new();
        for bucket in &total.timeline.as_ref().unwrap().buckets {
            expected.push((bucket.start, bucket.count));
        }
        for by in [
            "level",
            "attributes.user",
            "attributes.req.id",
            "resource.attributes.host.name",
            "attributes.absent",
        ] {
            let case = StatsCase {
                by: Some(by),
                ..StatsCase {
                    filter: query(vec![], None),
                    values: vec![],
                    ..total_case
                }
            };
            let stats = count_one(source, &case.query((AFTER, BEFORE)), &cancel);
            let mut got = Vec::new();
            for bucket in &stats.timeline.as_ref().unwrap().buckets {
                let mut sum = bucket.uncounted + bucket.unlisted;
                for (_, count) in &bucket.by {
                    sum += count;
                }
                assert_eq!(
                    sum, bucket.count,
                    "{stage}: by {by}: bucket {}",
                    bucket.start
                );
                got.push((bucket.start, bucket.count));
            }
            assert_eq!(got, expected, "{stage}: by {by}");
        }
    }
}

/// The cases reach every shape of the answer: a breakdown cut to its listed
/// values, a truncated list, a field uncounted in some parts and not
/// countable in every part; every case matches records, and some buckets
/// are clipped to the part.
#[test]
fn the_statistics_cases_reach_every_shape_of_the_answer() {
    let fixture = write_fixture();
    let cases = stats_cases();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut shapes = BTreeMap::new();
    let mut clipped = 0;
    for (stage, source) in &file_sources(&fixture) {
        for (name, case) in &cases {
            let stats = count_one(source, &case.query((AFTER, BEFORE)), &cancel);
            let timeline = stats.timeline.unwrap();
            let matches: u64 = timeline.buckets.iter().map(|b| b.count).sum();
            assert!(matches > 0, "{stage}: {name} matches records");
            let first = &timeline.buckets[0];
            if first.end - first.start < case.step {
                clipped += 1;
            }
            let mut seen = Vec::new();
            if timeline.cut {
                seen.push("cut");
            }
            if timeline.uncounted.is_some() {
                seen.push("by uncounted");
            }
            for values in &stats.values {
                match values {
                    KeyValues::Counted {
                        truncated,
                        uncounted,
                        ..
                    } => {
                        if *truncated {
                            seen.push("truncated");
                        }
                        if uncounted.is_some() {
                            seen.push("values uncounted");
                        }
                    }
                    KeyValues::NotCountable { .. } => seen.push("not countable"),
                }
            }
            seen.dedup();
            if !seen.is_empty() {
                shapes.insert(format!("{stage}: {name}"), seen);
            }
        }
    }
    assert!(clipped > 0, "some bucket is clipped to the part");
    let high = "a field of high class, by it";
    let users = "many users: listed and unlisted, truncated values";
    let equals = "free text equals over every field, by level";
    let mut expected: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for stage in ["tail", "chunks and tail", "sealed"] {
        expected.insert(format!("{stage}: {users}"), vec!["cut", "truncated"]);
    }
    expected.insert(
        format!("chunks and tail: {high}"),
        vec!["by uncounted", "values uncounted"],
    );
    expected.insert(
        format!("sealed: {high}"),
        vec!["by uncounted", "not countable"],
    );
    expected.insert(format!("chunks and tail: {equals}"), vec!["not countable"]);
    expected.insert(format!("sealed: {equals}"), vec!["not countable"]);
    assert_eq!(shapes, expected);
}

// ---------------------------------------------------------------------------
// The counts of a rows walk (`RowsWalk::counting`) against the statistics
// ---------------------------------------------------------------------------

/// The page of a walk that counts `case` over the window, read to its end
/// over the one file; with `halve`, cut to half its rows as a byte budget
/// cuts it. Returns the part the page covers and the counts of it.
fn walk_counts(
    source: &FileSource,
    case: &StatsCase,
    limit: usize,
    halve: bool,
) -> (std::ops::Range<u32>, Stats) {
    let query = case.query((AFTER, BEFORE));
    let files = [source.file.clone()];
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut walk = RowsWalk::counting(
        &files,
        query.plan,
        query.part,
        limit,
        RowsCounts {
            timeline: query.timeline,
            values: query.values,
            by_limit: query.by_limit,
            values_limit: query.values_limit,
        },
    );
    assert_eq!(walk.next_wave(4), [0]);
    walk.read_wave(vec![(0, clone_source(source))], &[], None, &cancel)
        .unwrap();
    assert_eq!(walk.next_wave(4), [0usize; 0]);
    let mut page = walk.finish(&files).unwrap();
    assert_eq!(page.failed, Vec::new());
    if halve {
        page.keep(page.rows.len() / 2, &files);
    }
    let stats = page.count(&cancel).unwrap().expect("the walk counts");
    (page.covered.clone(), stats)
}

/// The statistics of `part` as a `stats` call makes them: over the file when it can
/// hold a record of the part.
fn count_part_of(source: &FileSource, case: &StatsCase, part: (i64, i64)) -> Stats {
    let query = case.query(part);
    let mut sources = Vec::new();
    if file_registry::range_overlaps(&query.part, source.file.min_s, source.file.max_s) {
        sources.push((0, clone_source(source)));
    }
    let mut run = sfsq::logs::StatsRun::new(query);
    run.read(sources, &tokio_util::sync::CancellationToken::new())
        .unwrap();
    run.finish()
}

/// What `search` rests on: a rows walk that counts gives, for the part its
/// page covers, the statistics of that part, whole (the conditions read by
/// rows and the files not counted included), and with the statistics of the
/// rest of the window it adds up to those of the window. For the statistics
/// cases and for every filter case, at every stage, for pages that end in
/// the window's last second, further in, at a byte budget, and at the
/// window's start.
#[test]
fn a_walk_counts_the_statistics_of_the_part_its_page_covers() {
    const MANY: usize = 100_000;
    let fixture = write_fixture();
    let mut all: Vec<(String, StatsCase)> = Vec::new();
    for (name, case) in stats_cases() {
        all.push((format!("statistics: {name}"), case));
    }
    // Every filter case, by level, with the values of the keys it has
    // conditions on (counted without them) and of a key it has none on.
    for (name, filter) in cases() {
        let mut values = vec!["attributes.code"];
        for condition in &filter.conditions {
            let key: &'static str = condition.key.clone().leak();
            if !values.contains(&key) {
                values.push(key);
            }
        }
        all.push((
            format!("filter: {name}"),
            StatsCase {
                filter,
                step: 5,
                origin: 2,
                by: Some("level"),
                values,
                by_limit: MANY,
                values_limit: MANY,
            },
        ));
    }

    // Per kind of page, how many of them cover a part with a match.
    let mut with_matches: BTreeMap<&str, usize> = BTreeMap::new();
    let mut pages = 0;
    for (stage, source) in &file_sources(&fixture) {
        for (name, case) in &all {
            let whole = count_part_of(source, case, (AFTER, BEFORE));
            for (kind, limit, halve) in [
                ("one row", 1, false),
                ("forty rows", 40, false),
                ("seven hundred rows", 700, false),
                ("cut at its bytes", 700, true),
                ("every row", 5000, false),
            ] {
                let at = format!("{stage}: {name}: {kind}");
                let (covered, got) = walk_counts(source, case, limit, halve);
                let part = (i64::from(covered.start), i64::from(covered.end));
                assert_eq!(part.1, BEFORE, "{at}");
                assert_eq!(got, count_part_of(source, case, part), "{at}");
                pages += 1;
                if !got.timeline.as_ref().unwrap().buckets.is_empty() {
                    *with_matches.entry(kind).or_insert(0) += 1;
                }
                if case.by_limit < MANY {
                    // A cut breakdown is not additive by series.
                    continue;
                }
                let rest = count_part_of(source, case, (AFTER, part.0));
                assert_eq!(
                    add_calls(&[got, rest], case.step, case.origin),
                    add_calls(std::slice::from_ref(&whole), case.step, case.origin),
                    "{at}"
                );
            }
        }
    }
    // The equality is not held by empty parts alone: but for the pages of
    // one and of forty rows, which end near the window's end, most pages
    // cover a part with a match.
    let most = pages / 5 * 3 / 4;
    assert!(
        with_matches["seven hundred rows"] > most
            && with_matches["cut at its bytes"] > most
            && with_matches["every row"] > most,
        "{with_matches:?} of {pages} pages"
    );
}
