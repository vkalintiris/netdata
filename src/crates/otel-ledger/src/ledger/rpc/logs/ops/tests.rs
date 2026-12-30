//! Tests of the operations: the dispatch between them and the existing
//! request, the validation of their requests, the file set of a call over
//! registries of generated files, admission, and `fields`.
//!
//! The files are real: logs WALs written with the production writer and
//! frame encoding, indexed with the production indexing into sealed files,
//! kept as write-ahead files through the registry's events, or placed in a
//! remote store behind a catalog.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use file_lifecycle::registry::TenantRegistries;
use file_lifecycle::remote_read::RemoteRead;
use file_registry::{ByteSize, FileId, Identity, InstanceId, MachineId, TenantId, TimestampNs};
use netdata_plugin_protocol::FunctionCall;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value as Av};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use otel_bridge::function::{
    FunctionCallContext, FunctionContext, FunctionHandler, HandlerAdapter, ProgressState,
    RawFunctionHandler,
};
use otel_logs_identity::ServiceStream;
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::admission::Admission;
use super::fileset::{FileSets, RemotePolicy, StreamFilter, Unread, UnreadReason};
use super::handler::LogsOpsHandler;
use super::route::{LogsFunction, has_op};
use crate::ledger::rpc::logs::handler::OtelLogsHandler;

const T: u64 = 1_700_000_000;
const NS: u64 = 1_000_000_000;

// ── Generated files ─────────────────────────────────────────────────

/// One record: its second (from `T`), its attributes (string values) and
/// its body.
#[derive(Clone)]
struct Rec {
    at: u64,
    /// Nanoseconds past `at`.
    ns: u64,
    attributes: Vec<(&'static str, Av)>,
    /// `None`: the body "a message".
    body: Option<String>,
}

fn rec(at: u64, attributes: Vec<(&'static str, Av)>) -> Rec {
    Rec {
        at,
        ns: 0,
        attributes,
        body: None,
    }
}

fn s(text: &str) -> Av {
    Av::StringValue(text.to_string())
}

fn identity() -> Identity {
    Identity::new(
        MachineId::new(Uuid::from_u128(0x11)).unwrap(),
        InstanceId::new(Uuid::from_u128(0x22)).unwrap(),
    )
}

fn file_id(stream: &ServiceStream, seq: u64) -> FileId {
    FileId::new(identity(), 0, seq, stream.ns_hash())
}

/// A logs WAL of `stream` under a fresh directory, one frame per entry of
/// `frames`. Returns its path, durable length and frame count.
fn write_wal(stream: &ServiceStream, frames: Vec<Vec<Rec>>) -> (PathBuf, u64, u64) {
    let dir = tempfile::tempdir().unwrap().keep();
    let (partition_key, content_meta) = crate::test_helpers::identity_for(stream);
    let mut writer = wal::Writer::new(
        &dir,
        wal::Config::default(),
        Arc::new(wal::SeqAllocator::ephemeral(0)),
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: ng_flatten::LOG_FRAME_PAYLOAD_FORMAT,
        },
        wal::test_identity(),
    )
    .unwrap();
    let mut resource_attributes = vec![KeyValue {
        key: "service.name".to_string(),
        value: Some(AnyValue {
            value: Some(s(&stream.name)),
        }),
        ..Default::default()
    }];
    if !stream.namespace.is_empty() {
        resource_attributes.push(KeyValue {
            key: "service.namespace".to_string(),
            value: Some(AnyValue {
                value: Some(s(&stream.namespace)),
            }),
            ..Default::default()
        });
    }
    let frame_count = frames.len() as u64;
    for records in frames {
        let entry_count = records.len();
        let log_records = records
            .into_iter()
            .map(|r| LogRecord {
                time_unix_nano: (T + r.at) * NS + r.ns,
                body: Some(AnyValue {
                    value: Some(s(r.body.as_deref().unwrap_or("a message"))),
                }),
                attributes: r
                    .attributes
                    .into_iter()
                    .map(|(key, value)| KeyValue {
                        key: key.to_string(),
                        value: Some(AnyValue { value: Some(value) }),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            })
            .collect();
        let request = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(opentelemetry_proto::tonic::resource::v1::Resource {
                    attributes: resource_attributes.clone(),
                    ..Default::default()
                }),
                scope_logs: vec![ScopeLogs {
                    log_records,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let (flattened, _) = ng_flatten::flatten_log_request(request);
        writer
            .write_frame(
                partition_key,
                &content_meta,
                &ng_flatten::encode_log_frame(&flattened).unwrap(),
                wal::FrameMeta {
                    entry_count,
                    ingestion_ns: TimestampNs(1),
                    log_ts_range: None,
                },
            )
            .unwrap();
    }
    writer.shutdown_all().unwrap();
    let path = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "wal"))
        .expect("a wal file was written");
    let len = std::fs::metadata(&path).unwrap().len();
    (path, len, frame_count)
}

/// The sealed file the indexing makes of a WAL: its summary and bytes.
fn seal(wal: &Path, len: u64) -> (sfst::Summary, Vec<u8>) {
    ng_index::index_logs_range(wal, wal::FrameRange::new(wal::HEADER_SIZE as u64, len)).unwrap()
}

fn records_range(frames: &[Vec<Rec>]) -> (u64, u64) {
    let mut min = u64::MAX;
    let mut max = 0;
    for r in frames.iter().flatten() {
        min = min.min(r.at);
        max = max.max(r.at);
    }
    (min, max)
}

/// A sealed file of `stream` at `seq` in the tenant `default`.
fn install_sealed(
    tr: &mut TenantRegistries,
    stream: &ServiceStream,
    seq: u64,
    frames: Vec<Vec<Rec>>,
) {
    let (wal, len, _) = write_wal(stream, frames);
    let (summary, bytes) = seal(&wal, len);
    let id = file_id(stream, seq);
    let reg = tr.get_or_create(&TenantId::from("default"));
    let path = reg.sfst.file_path(id);
    std::fs::write(&path, &bytes).unwrap();
    reg.sfst.track(id, ByteSize(bytes.len() as u64), summary);
}

/// A write-ahead file of `stream` at `seq`, durable to its end, as the
/// writer's events report it to a live ledger.
fn install_wal(tr: &mut TenantRegistries, stream: &ServiceStream, seq: u64, frames: Vec<Vec<Rec>>) {
    let (min, max) = records_range(&frames);
    let entry_count = frames.iter().map(Vec::len).sum::<usize>() as u64;
    let (written, len, frame_count) = write_wal(stream, frames);
    let id = file_id(stream, seq);
    let reg = tr.get_or_create(&TenantId::from("default"));
    let path = reg.wal.file_path(id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::copy(&written, &path).unwrap();
    let (_, content_meta) = crate::test_helpers::identity_for(stream);
    reg.wal
        .apply_event(&wal::FileEvent::Created {
            file_id: id,
            created_at_ns: TimestampNs(1),
            content_meta,
        })
        .unwrap();
    reg.wal
        .apply_event(&wal::FileEvent::Synced {
            file_id: id,
            valid_up_to: ByteSize(len),
            frame_count,
            entry_count,
            min_timestamp_ns: TimestampNs((T + min) * NS),
            max_timestamp_ns: TimestampNs((T + max) * NS),
        })
        .unwrap();
}

/// A sealed file of `stream` at `seq` that only the remote store under
/// `remote_dir` holds, listed in a catalog.
fn install_remote(
    tr: &mut TenantRegistries,
    remote_dir: &Path,
    stream: &ServiceStream,
    seq: u64,
    frames: Vec<Vec<Rec>>,
) {
    let entry = store_remote(remote_dir, stream, seq, frames);
    crate::test_helpers::track_catalog_entry(tr, "default", entry);
}

/// The sealed file of `stream` at `seq`, put into the store; its catalog entry.
fn store_remote(
    remote_dir: &Path,
    stream: &ServiceStream,
    seq: u64,
    frames: Vec<Vec<Rec>>,
) -> otel_catalog::CatalogEntry {
    let (wal, len, _) = write_wal(stream, frames);
    let (summary, bytes) = seal(&wal, len);
    let remote_key = file_lifecycle::remote_keys::sfst(
        "logs",
        &TenantId::from("default"),
        crate::test_helpers::catalog_date(),
        file_id(stream, seq),
    );
    let object = remote_dir.join(&remote_key);
    std::fs::create_dir_all(object.parent().unwrap()).unwrap();
    std::fs::write(&object, &bytes).unwrap();
    otel_catalog::CatalogEntry {
        id: file_id(stream, seq),
        remote_key,
        min_timestamp_s: summary.min_timestamp_s,
        max_timestamp_s: summary.max_timestamp_s,
        record_count: summary.record_count,
        content_meta: summary.content_meta.clone(),
        size: ByteSize(bytes.len() as u64),
        uploaded_at_ns: TimestampNs(0),
        remote_etag: None,
    }
}

/// The sealed file of the write-ahead file of `stream` at `seq`, made by the
/// indexing from its bytes and tracked: it wins over the write-ahead file.
fn seal_installed(tr: &mut TenantRegistries, stream: &ServiceStream, seq: u64) {
    let id = file_id(stream, seq);
    let reg = tr.get_or_create(&TenantId::from("default"));
    let wal = reg.wal.file_path(id);
    let len = std::fs::metadata(&wal).unwrap().len();
    let (summary, bytes) = seal(&wal, len);
    let path = reg.sfst.file_path(id);
    std::fs::write(&path, &bytes).unwrap();
    reg.sfst.track(id, ByteSize(bytes.len() as u64), summary);
}

/// A write-ahead file sealed as the ledger seals it, through to the end:
/// the sealed file tracked, the write-ahead file unlinked and its entry
/// removed (the cleaner's confirmation).
fn seal_and_unlink(tr: &mut TenantRegistries, stream: &ServiceStream, seq: u64) {
    seal_installed(tr, stream, seq);
    let reg = tr.get_or_create(&TenantId::from("default"));
    std::fs::remove_file(reg.wal.file_path(file_id(stream, seq))).unwrap();
    reg.wal.remove_by_seq(seq);
}

fn registries() -> TenantRegistries {
    TenantRegistries::new(
        tempfile::tempdir().unwrap().keep(),
        tempfile::tempdir().unwrap().keep(),
        tempfile::tempdir().unwrap().keep(),
    )
}

fn checkout() -> ServiceStream {
    ServiceStream::new("prod", "checkout")
}
fn cart() -> ServiceStream {
    ServiceStream::new("prod", "cart")
}
fn payments() -> ServiceStream {
    ServiceStream::new("prod", "payments")
}
fn unnamed() -> ServiceStream {
    ServiceStream::new("", "")
}
fn archive() -> ServiceStream {
    ServiceStream::new("prod", "archive")
}

/// The registries of the tests:
///
/// - seq 1, `prod/checkout`, sealed: seconds 0 to 9, `http.route` and an
///   integer `code`;
/// - seq 2, `prod/cart`, sealed: seconds 20 to 29 and a late record at
///   second 5, `http.route` and `user.id`;
/// - seq 3, `prod/payments`, write-ahead: seconds 40 to 44 in frames of
///   2, 2 and 1 records (two chunks of at least two records and a tail),
///   `retry` (a boolean) and `tail.only` in the last frame alone;
/// - seq 4, the stream without a name, sealed: seconds 30 to 31, `pid`;
/// - seq 5, `prod/archive`, only in remote storage: seconds 10 to 15 and
///   a late record at second 3, `old`.
fn generated() -> (TenantRegistries, PathBuf) {
    let mut tr = registries();
    let remote_dir = tempfile::tempdir().unwrap().keep();
    install_sealed(
        &mut tr,
        &checkout(),
        1,
        vec![
            (0..5)
                .map(|i| {
                    rec(
                        i,
                        vec![("http.route", s("/pay")), ("code", Av::IntValue(200))],
                    )
                })
                .collect(),
            (5..10)
                .map(|i| {
                    rec(
                        i,
                        vec![("http.route", s("/cart")), ("code", Av::IntValue(500))],
                    )
                })
                .collect(),
        ],
    );
    let mut cart_records: Vec<Rec> = (20..30)
        .map(|i| rec(i, vec![("http.route", s("/cart")), ("user.id", s("u1"))]))
        .collect();
    cart_records.push(rec(5, vec![("user.id", s("u2"))]));
    install_sealed(&mut tr, &cart(), 2, vec![cart_records]);
    install_wal(
        &mut tr,
        &payments(),
        3,
        vec![
            vec![
                rec(40, vec![("retry", Av::BoolValue(true))]),
                rec(41, vec![]),
            ],
            vec![
                rec(42, vec![]),
                rec(43, vec![("retry", Av::BoolValue(false))]),
            ],
            vec![rec(44, vec![("tail.only", s("x"))])],
        ],
    );
    install_sealed(
        &mut tr,
        &unnamed(),
        4,
        vec![vec![rec(30, vec![("pid", s("7"))]), rec(31, vec![])]],
    );
    install_remote(
        &mut tr,
        &remote_dir,
        &archive(),
        5,
        vec![
            (10..16)
                .map(|i| rec(i, vec![("old", s("y"))]))
                .chain([rec(3, vec![])])
                .collect(),
        ],
    );
    (tr, remote_dir)
}

fn remote_read(remote_dir: &Path) -> RemoteRead {
    let storage =
        file_lifecycle::storage::OpendalStorage::new(&format!("fs://{}", remote_dir.display()))
            .unwrap();
    let cache =
        file_cache::FileCache::open(tempfile::tempdir().unwrap().keep(), 64 * 1024 * 1024).unwrap();
    RemoteRead::new(storage, cache)
}

/// The file sets over `tr`, with chunks of at least two records, and
/// remote storage when `remote_dir` is given.
fn file_sets(tr: TenantRegistries, remote_dir: Option<&Path>) -> FileSets {
    FileSets::new(
        Arc::new(RwLock::new(tr)),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        remote_dir.map(remote_read),
    )
}

fn ops_handler(tr: TenantRegistries, remote_dir: Option<&Path>) -> LogsOpsHandler {
    LogsOpsHandler::new(file_sets(tr, remote_dir), Duration::from_secs(24 * 3600))
}

fn ctx() -> FunctionCallContext {
    FunctionCallContext::new(
        "t".to_string(),
        ProgressState::new(),
        CancellationToken::new(),
    )
}

/// The answer of `handler` to `body` as JSON, its time-dependent members
/// (`took_ms`, `settled_before`) set to zero; or the body of its 400.
async fn answer(handler: &LogsOpsHandler, body: Value) -> Result<Value, Value> {
    match handler.on_call(ctx(), body).await {
        Ok(response) => {
            let mut v = serde_json::to_value(response).unwrap();
            if let Some(status) = v.get_mut("status").and_then(Value::as_object_mut)
                && status.contains_key("took_ms")
            {
                status.insert("took_ms".to_string(), json!(0));
                status.insert("settled_before".to_string(), json!(0));
            }
            Ok(v)
        }
        Err(netdata_plugin_error::NetdataPluginError::BadRequestJson { body }) => {
            Err(serde_json::from_str(&body).unwrap())
        }
        Err(e) => Err(json!({"other": e.to_string()})),
    }
}

// ── Dispatch ────────────────────────────────────────────────────────

/// Every request of the phase-1 judge's corpus (copied from its corpus
/// directory) carries no `op`.
const JUDGE_CORPUS: &str = include_str!("judge_corpus.ndjson");

#[test]
fn only_a_top_level_op_chooses_the_operations() {
    let mut existing: Vec<Option<Vec<u8>>> = Vec::new();
    for line in JUDGE_CORPUS.lines() {
        existing.push(Some(line.as_bytes().to_vec()));
    }
    assert_eq!(existing.len(), 59, "the judge's corpus");
    existing.extend([
        None,
        Some(b"".to_vec()),
        Some(b"{".to_vec()),
        Some(b"[]".to_vec()),
        Some(b"\"op\"".to_vec()),
        Some(br#"{"info":true}"#.to_vec()),
        Some(br#"{"selections":{"op":["x"]}}"#.to_vec()),
        Some(br#"{"query":"op"}"#.to_vec()),
        crate::ledger::rpc::patch_args_into_payload(&["info".to_string()], None),
        crate::ledger::rpc::patch_args_into_payload(
            &["after:1".to_string(), "before:2".to_string()],
            None,
        ),
    ]);
    for body in &existing {
        assert!(
            !has_op(body.as_deref()),
            "{:?}",
            body.as_deref().map(String::from_utf8_lossy)
        );
    }

    for body in [
        br#"{"op":"fields"}"#.as_slice(),
        br#"{"after":1,"op":"nope"}"#,
        br#"{"op":null}"#,
        br#"{"op":7,"info":true}"#,
    ] {
        assert!(has_op(Some(body)), "{}", String::from_utf8_lossy(body));
    }
}

fn call(payload: &[u8]) -> Arc<FunctionContext> {
    let (outbound_tx, _) = tokio::sync::mpsc::unbounded_channel();
    Arc::new(FunctionContext {
        function_call: Box::new(FunctionCall {
            transaction: "tx".to_string(),
            timeout: 10,
            name: "otel-logs".to_string(),
            args: Vec::new(),
            access: None,
            source: None,
            payload: Some(payload.to_vec()),
        }),
        cancellation_token: CancellationToken::new(),
        outbound_tx,
    })
}

fn existing_handler(tr: TenantRegistries) -> OtelLogsHandler {
    OtelLogsHandler::new(
        Arc::new(RwLock::new(tr)),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        None,
    )
}

// A body without `op` gets the existing handler's answer byte for byte,
// its refusals included; a body with `op` reaches the operations.
#[tokio::test]
async fn the_existing_request_is_answered_as_before() {
    let function = LogsFunction::new(
        existing_handler(generated().0),
        ops_handler(registries(), None),
    );
    let alone = HandlerAdapter::new(existing_handler(generated().0));
    let window = format!(r#""after":{},"before":{}"#, T, T + 100);
    for body in [
        format!("{{{window}}}"),
        format!(r#"{{{window},"selections":{{"severity_text":["x"]}},"last":3}}"#),
        format!(r#"{{{window},"query":"("}}"#),
        r#"{"after":"x"}"#.to_string(),
        "{".to_string(),
        "[1]".to_string(),
        r#"{"info":true}"#.to_string(),
    ] {
        let through = function.handle_raw(call(body.as_bytes())).await;
        let direct = alone.handle_raw(call(body.as_bytes())).await;
        assert_eq!(
            (through.status, &through.format, &through.payload),
            (direct.status, &direct.format, &direct.payload),
            "{body}"
        );
    }

    let ops = function.handle_raw(call(br#"{"op":"nope"}"#)).await;
    assert_eq!(ops.status, 400);
    let body: Value = serde_json::from_slice(&ops.payload).unwrap();
    assert_eq!(body["error"]["code"], "unknown_op");
}

// ── Validation ──────────────────────────────────────────────────────

fn q(extra: Value) -> Value {
    let mut query = json!({"after": T, "before": T + 100});
    for (k, v) in extra.as_object().unwrap() {
        query[k] = v.clone();
    }
    query
}

fn refusal(code: &str, at: &str, message: &str) -> Value {
    json!({"error": {"code": code, "message": message, "at": at}})
}

#[tokio::test]
async fn requests_that_cannot_be_understood_are_refused_with_where_and_why() {
    let w = |conditions: Value| json!({"op": "rows", "query": q(json!({"where": conditions}))});
    let cases: HashMap<&str, (Value, Value)> = HashMap::from([
        (
            "not an object",
            (
                json!([1]),
                json!({"error": {"code": "invalid_request", "message": "the request is not a JSON object"}}),
            ),
        ),
        (
            "unknown op",
            (
                json!({"op": "list"}),
                refusal(
                    "unknown_op",
                    "/op",
                    "`list` is not an operation; the operations are rows, stats, search, fields, suggest and record",
                ),
            ),
        ),
        (
            "op not a string",
            (
                json!({"op": 1}),
                refusal("invalid_request", "/op", "`op` must be a string"),
            ),
        ),
        (
            "no query",
            (
                json!({"op": "rows"}),
                refusal("invalid_request", "/query", "`query` is required"),
            ),
        ),
        (
            "an unknown member",
            (
                json!({"op": "rows", "query": q(json!({})), "last": 5}),
                refusal(
                    "invalid_request",
                    "/last",
                    "`last` is not a member of this request",
                ),
            ),
        ),
        (
            "an unknown member of the query",
            (
                json!({"op": "rows", "query": q(json!({"filter": []}))}),
                refusal(
                    "invalid_request",
                    "/query/filter",
                    "`filter` is not a member of this request",
                ),
            ),
        ),
        (
            "an empty window",
            (
                json!({"op": "rows", "query": {"after": T, "before": T}}),
                refusal(
                    "invalid_window",
                    "/query/after",
                    &format!("the window [{T}, {T}) is empty"),
                ),
            ),
        ),
        (
            "a window not in seconds",
            (
                json!({"op": "rows", "query": {"after": -1, "before": T}}),
                refusal(
                    "invalid_window",
                    "/query/after",
                    "`after` must be whole seconds since the epoch",
                ),
            ),
        ),
        (
            "an unknown operator",
            (
                w(json!([{"key": "body", "op": "like", "value": "x"}])),
                refusal(
                    "unknown_operator",
                    "/query/where/0/op",
                    "`like` is not an operator; the operators are in, not_in, contains, regex, gt, gte, lt and lte",
                ),
            ),
        ),
        (
            "in without values",
            (
                w(json!([{"key": "body", "op": "in", "value": "x"}])),
                refusal(
                    "invalid_request",
                    "/query/where/0/values",
                    "`in` takes `values`, a list",
                ),
            ),
        ),
        (
            "a value that is a number",
            (
                w(json!([{"key": "body", "op": "in", "values": ["a", 5]}])),
                refusal(
                    "invalid_request",
                    "/query/where/0/values/1",
                    "a value must be a string or null",
                ),
            ),
        ),
        (
            "a comparison without its value",
            (
                w(json!([{"key": "attributes.code", "op": "gte"}])),
                refusal(
                    "invalid_request",
                    "/query/where/0/value",
                    "`value` is required",
                ),
            ),
        ),
        (
            "a condition with an unknown member",
            (
                w(json!([{"key": "body", "op": "contains", "value": "x", "case": true}])),
                refusal(
                    "invalid_request",
                    "/query/where/0/case",
                    "`case` is not a member of this request",
                ),
            ),
        ),
        (
            "an unknown key",
            (
                w(
                    json!([{"key": "body", "op": "contains", "value": "x"}, {"key": "service", "op": "in", "values": ["a"]}]),
                ),
                refusal(
                    "unknown_key",
                    "/query/where/1",
                    "`service` is not a key that can be filtered",
                ),
            ),
        ),
        (
            "two conditions of one family on one key",
            (
                w(
                    json!([{"key": "attributes.code", "op": "gt", "value": "1"}, {"key": "attributes.code", "op": "gte", "value": "2"}]),
                ),
                refusal(
                    "repeated_condition",
                    "/query/where/1",
                    "`attributes.code` has a second `gte` condition of the same kind",
                ),
            ),
        ),
        (
            "not a number",
            (
                w(json!([{"key": "attributes.code", "op": "gt", "value": "five"}])),
                refusal(
                    "invalid_number",
                    "/query/where/0",
                    "`five` in the condition on `attributes.code` is not a number",
                ),
            ),
        ),
        (
            "an unknown level",
            (
                w(json!([{"key": "level", "op": "gte", "value": "loud"}])),
                refusal("unknown_level", "/query/where/0", "`loud` is not a level"),
            ),
        ),
        (
            "a trace id of the wrong length",
            (
                w(json!([{"key": "trace_id", "op": "in", "values": ["abc"]}])),
                refusal(
                    "invalid_id",
                    "/query/where/0",
                    "`abc` is not a `trace_id`: 32 hexadecimal digits are expected",
                ),
            ),
        ),
        (
            "an empty text",
            (
                json!({"op": "rows", "query": q(json!({"text": {"value": ""}}))}),
                refusal("empty_term", "/query/text", "the free text is empty"),
            ),
        ),
        (
            "a text of an unknown scope",
            (
                json!({"op": "rows", "query": q(json!({"text": {"value": "x", "scope": "keys"}}))}),
                refusal(
                    "invalid_request",
                    "/query/text/scope",
                    "`keys` is not a scope; it is body or all",
                ),
            ),
        ),
        (
            "more than 64 conditions",
            (
                w(Value::Array(
                    (0..65)
                        .map(|i| json!({"key": format!("attributes.k{i}"), "op": "regex", "value": "x"}))
                        .collect(),
                )),
                refusal(
                    "out_of_range",
                    "/query/where",
                    "`where` takes at most 64 conditions",
                ),
            ),
        ),
        (
            "a limit over 500",
            (
                json!({"op": "rows", "query": q(json!({})), "limit": 501}),
                refusal(
                    "out_of_range",
                    "/limit",
                    "`limit` must be a whole number from 1 to 500",
                ),
            ),
        ),
        (
            "an anchor with both forms",
            (
                json!({"op": "rows", "query": q(json!({})), "anchor": {"time": "1", "id": "x"}}),
                refusal(
                    "invalid_anchor",
                    "/anchor",
                    "`anchor` takes one of `id` and `time`",
                ),
            ),
        ),
        (
            "an anchor outside the window",
            (
                json!({"op": "rows", "query": q(json!({})), "anchor": {"time": (T * NS - 1).to_string()}}),
                refusal(
                    "invalid_anchor",
                    "/anchor",
                    "the anchor is outside the window of the query",
                ),
            ),
        ),
        (
            "an anchor that is not an identity",
            (
                json!({"op": "rows", "query": q(json!({})), "anchor": {"id": "1:2:3"}}),
                refusal(
                    "invalid_anchor",
                    "/anchor/id",
                    "`id` is not the identity of a record",
                ),
            ),
        ),
        (
            "stats without a section",
            (
                json!({"op": "stats", "query": q(json!({}))}),
                refusal(
                    "invalid_request",
                    "/timeline",
                    "`stats` asks for a `timeline`, `values`, or both",
                ),
            ),
        ),
        (
            "a timeline of too many buckets",
            (
                json!({"op": "stats", "query": {"after": 0, "before": 20_000}, "timeline": {"step": 1}}),
                refusal(
                    "out_of_range",
                    "/timeline/step",
                    "the window would have more than 10000 buckets of this step",
                ),
            ),
        ),
        (
            "a timeline by a key of too many buckets",
            (
                json!({"op": "stats", "query": {"after": 0, "before": 2_001}, "timeline": {"step": 1, "by": "level"}}),
                refusal(
                    "out_of_range",
                    "/timeline/step",
                    "with `by`, the window would have more than 2000 buckets of this step",
                ),
            ),
        ),
        (
            "a timeline by an id",
            (
                json!({"op": "stats", "query": q(json!({})), "timeline": {"step": 60, "by": "span_id"}}),
                refusal(
                    "key_not_allowed",
                    "/timeline/by",
                    "`span_id` holds ids; its values are not counted",
                ),
            ),
        ),
        (
            "a key asked twice for values",
            (
                json!({"op": "stats", "query": q(json!({})), "values": [{"key": "level"}, {"key": "level"}]}),
                refusal("repeated_key", "/values/1", "`level` is asked twice"),
            ),
        ),
        (
            "fields with a condition on another key",
            (
                json!({"op": "fields", "after": T, "before": T + 1, "where": [{"key": "body", "op": "in", "values": ["x"]}]}),
                refusal(
                    "condition_not_allowed",
                    "/where/0",
                    "`fields` takes only `in` and `not_in` on the service name and namespace",
                ),
            ),
        ),
        (
            "fields with an empty list",
            (
                json!({"op": "fields", "after": T, "before": T + 1, "where": [{"key": "resource.attributes.service.name", "op": "in", "values": []}]}),
                refusal(
                    "no_values",
                    "/where/0",
                    "the condition on `resource.attributes.service.name` lists no values",
                ),
            ),
        ),
        (
            "suggest on an id",
            (
                json!({"op": "suggest", "after": T, "before": T + 1, "key": "trace_id"}),
                refusal("key_not_allowed", "/key", "`trace_id` has no completion"),
            ),
        ),
        (
            "a record that is not an identity",
            (
                json!({"op": "record", "id": "nope"}),
                refusal("invalid_id", "/id", "`id` is not the identity of a record"),
            ),
        ),
    ]);

    let handler = ops_handler(registries(), None);
    for (name, (body, expected)) in cases {
        assert_eq!(answer(&handler, body).await, Err(expected), "{name}");
    }
}

// Every operation takes valid requests of every operator family and
// answers.
#[tokio::test]
async fn valid_requests_of_every_operation_are_answered() {
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 5) * NS) as i64,
        file: file_id(&checkout(), 1),
        rank: 0,
    }
    .encode();
    let query = q(json!({
        "tenant": "default",
        "where": [
            {"key": "resource.attributes.service.name", "op": "in", "values": ["checkout", null]},
            {"key": "level", "op": "gte", "value": "warn"},
            {"key": "attributes.code", "op": "gte", "value": "500"},
            {"key": "attributes.code", "op": "lt", "value": "600"},
            {"key": "attributes.user.id", "op": "not_in", "values": [null]},
        ],
        "text": {"value": "timeout", "match": "contains", "scope": "body"},
    }));
    let bodies = [
        json!({"op": "rows", "query": query, "limit": 500, "direction": "forward",
               "anchor": {"id": id}, "max_bytes": 1024}),
        json!({"op": "stats", "query": query,
               "timeline": {"step": 3600, "origin": 0, "by": "level"},
               "values": [{"key": "attributes.http.route"}]}),
        json!({"op": "suggest", "after": T, "before": T + 100, "key": "level", "term": "w"}),
        json!({"op": "suggest", "after": T, "before": T + 100, "key": "attributes.http.route"}),
        json!({"op": "record", "id": id}),
    ];
    let handler = ops_handler(registries(), None);
    for body in bodies {
        assert!(answer(&handler, body.clone()).await.is_ok(), "{body}");
    }
}

// ── The file set ────────────────────────────────────────────────────

fn conditions(body: Value) -> Vec<sfsq::logs::Condition> {
    let mut out = Vec::new();
    for c in body.as_array().unwrap() {
        let values: Vec<Option<String>> = serde_json::from_value(c["values"].clone()).unwrap();
        let operator = match c["op"].as_str().unwrap() {
            "in" => sfsq::logs::Operator::In(values),
            _ => sfsq::logs::Operator::NotIn(values),
        };
        out.push(sfsq::logs::Condition {
            key: c["key"].as_str().unwrap().to_string(),
            operator,
        });
    }
    out
}

#[test]
fn a_stream_filter_rules_out_only_files_that_cannot_match() {
    let name = "resource.attributes.service.name";
    let namespace = "resource.attributes.service.namespace";
    let cases: HashMap<&str, (Value, Vec<ServiceStream>)> = HashMap::from([
        (
            "no condition",
            (json!([]), vec![checkout(), cart(), unnamed()]),
        ),
        (
            "in a name",
            (
                json!([{"key": name, "op": "in", "values": ["checkout"]}]),
                vec![checkout(), unnamed()],
            ),
        ),
        (
            "in no name",
            (
                json!([{"key": name, "op": "in", "values": [null, ""]}]),
                vec![unnamed()],
            ),
        ),
        (
            "not in a name",
            (
                json!([{"key": name, "op": "not_in", "values": ["checkout"]}]),
                vec![cart(), unnamed()],
            ),
        ),
        (
            "set",
            (
                json!([{"key": name, "op": "not_in", "values": [null]}]),
                vec![checkout(), cart(), unnamed()],
            ),
        ),
        (
            "a namespace and a name",
            (
                json!([{"key": namespace, "op": "in", "values": ["prod"]},
                       {"key": name, "op": "not_in", "values": ["cart"]}]),
                vec![checkout(), unnamed()],
            ),
        ),
        (
            "another namespace",
            (
                json!([{"key": namespace, "op": "in", "values": ["dev"]}]),
                vec![unnamed()],
            ),
        ),
    ]);
    for (case, (body, expected)) in cases {
        let filter = StreamFilter::from_conditions(&conditions(body));
        let mut admitted = Vec::new();
        for stream in [checkout(), cart(), unnamed()] {
            if filter.admits(&stream) {
                admitted.push(stream);
            }
        }
        assert_eq!(admitted, expected, "{case}");
    }
}

/// The described files of `set` as `(seq, min, max, kind)`, seconds from
/// `T`, in the order the registries gave them.
type Described = (u64, u32, u32, &'static str);

fn described(set: &super::fileset::WindowFiles) -> Vec<Described> {
    let mut out = Vec::new();
    for f in &set.files {
        let kind = match f.kind {
            sfsq::logs::FileKind::Sealed => "sealed",
            sfsq::logs::FileKind::Wal => "wal",
            sfsq::logs::FileKind::Remote => "remote",
        };
        out.push((f.id.seq, f.min_s - T as u32, f.max_s - T as u32, kind));
    }
    out.sort();
    out
}

#[tokio::test]
async fn the_file_set_describes_every_file_of_the_window_by_tenant_time_and_service() {
    let (tr, remote_dir) = generated();
    let sets = file_sets(tr, Some(&remote_dir));
    let tenant = TenantId::from("default");
    let t = T as u32;
    let everything = vec![
        (1, 0, 9, "sealed"),
        (2, 5, 29, "sealed"),
        (3, 40, 44, "wal"),
        (4, 30, 31, "sealed"),
        (5, 3, 15, "remote"),
    ];
    let cases: HashMap<&str, (std::ops::Range<u32>, Value, Vec<Described>)> = HashMap::from([
        ("the whole window", (t..t + 100, json!([]), everything)),
        (
            "a file of late records reaches back",
            (
                t + 4..t + 7,
                json!([]),
                vec![
                    (1, 0, 9, "sealed"),
                    (2, 5, 29, "sealed"),
                    (5, 3, 15, "remote"),
                ],
            ),
        ),
        (
            "the present only",
            (t + 44..t + 45, json!([]), vec![(3, 40, 44, "wal")]),
        ),
        (
            "one service",
            (
                t..t + 100,
                json!([{"key": "resource.attributes.service.name", "op": "in", "values": ["cart"]}]),
                vec![(2, 5, 29, "sealed"), (4, 30, 31, "sealed")],
            ),
        ),
    ]);
    for (name, (window, body, expected)) in cases {
        let set = sets
            .describe(
                &tenant,
                window,
                &StreamFilter::from_conditions(&conditions(body)),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(described(&set), expected, "{name}");
        assert!(!set.unlisted.any(), "{name}");
    }

    let other = sets
        .describe(
            &TenantId::from("other"),
            t..t + 100,
            &StreamFilter::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(described(&other), Vec::new(), "another tenant has no files");
}

/// The parts of each opened file: `(seq, indexed records per part, tail)`.
fn parts(opened: &super::fileset::Opened) -> Vec<(u64, Vec<u32>, bool)> {
    let mut out = Vec::new();
    for (_, f) in &opened.files {
        let mut indexed = Vec::new();
        for part in &f.indexed {
            indexed.push(part.summary.record_count);
        }
        out.push((f.file.id.seq, indexed, f.tail.is_some()));
    }
    out
}

#[tokio::test]
async fn a_call_opens_the_newest_files_and_fetches_remote_ones_only_when_asked() {
    let (tr, remote_dir) = generated();
    let sets = file_sets(tr, Some(&remote_dir));
    let tenant = TenantId::from("default");
    let window = T as u32..T as u32 + 100;
    let set = sets
        .describe(
            &tenant,
            window.clone(),
            &StreamFilter::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let cancel = CancellationToken::new();

    // The three newest: the write-ahead file, the unnamed stream, cart.
    let newest = sfsq::logs::select_newest(&set.files, window.clone(), 3);
    assert_eq!(newest.covered, T as u32 + 16..window.end);
    let opened = sets
        .open(&set, &newest.taken, RemotePolicy::Fetch, &cancel)
        .await
        .unwrap();
    assert_eq!(
        parts(&opened),
        vec![
            (3, vec![2, 2], true),
            (4, vec![2], false),
            (2, vec![11], false)
        ]
    );
    assert_eq!(opened.unread, Vec::new());

    // Everything: the remote file is fetched, or reported unread.
    let all = sfsq::logs::select_newest(&set.files, window, 10);
    let fetched = sets
        .open(&set, &all.taken, RemotePolicy::Fetch, &cancel)
        .await
        .unwrap();
    assert_eq!(
        parts(&fetched),
        vec![
            (3, vec![2, 2], true),
            (4, vec![2], false),
            (2, vec![11], false),
            (5, vec![7], false),
            (1, vec![10], false),
        ]
    );
    assert_eq!(fetched.pins.len(), 1);
    let skipped = sets
        .open(&set, &all.taken, RemotePolicy::Skip, &cancel)
        .await
        .unwrap();
    let remote = set.files.iter().position(|f| f.id.seq == 5).unwrap();
    assert_eq!(
        skipped.unread,
        vec![Unread {
            file: remote,
            reason: UnreadReason::RemoteUnavailable(
                "files in remote storage are not fetched for this operation".to_string()
            ),
        }]
    );
    assert_eq!(skipped.files.len(), 4);
}

// ── Admission ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_call_over_the_limit_is_answered_busy() {
    let handler = ops_handler(registries(), None)
        .with_admission(Admission::with_limit(0, Duration::from_millis(10)));
    let body = json!({"op": "fields", "after": T, "before": T + 100});
    assert_eq!(
        answer(&handler, body).await,
        Ok(json!({"status": {"busy": true, "retry_after_ms": 1000}}))
    );
}

// A cancelled call keeps its place until its blocking work has stopped:
// the bridge drops the call's future when the agent cancels, but the work
// runs on until it next checks the call's token. Here the work is held in
// opening a file that is a FIFO no one writes: while it is, a second call is
// busy; once the FIFO opens and the work ends, the place is free again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_call_keeps_its_place_until_its_work_stops() {
    let mut tr = registries();
    install_sealed(&mut tr, &checkout(), 1, vec![vec![rec(10, vec![])]]);
    let path = tr
        .get_or_create(&TenantId::from("default"))
        .sfst
        .file_path(file_id(&checkout(), 1));
    std::fs::remove_file(&path).unwrap();
    crate::test_helpers::mkfifo(&path);
    let _unblock = crate::test_helpers::FifoUnblocker(path.clone());
    let handler = Arc::new(
        ops_handler(tr, None).with_admission(Admission::with_limit(1, Duration::from_millis(20))),
    );
    let stats = |after: u64| {
        json!({"op": "stats", "query": {"after": T + after, "before": T + after + 100},
               "timeline": {"step": 100}})
    };
    let busy = json!({"status": {"busy": true, "retry_after_ms": 1000}});

    let progress = ProgressState::new();
    let call = tokio::spawn({
        let handler = Arc::clone(&handler);
        let ctx =
            FunctionCallContext::new("t".to_string(), progress.clone(), CancellationToken::new());
        let body = stats(0);
        async move { handler.on_call(ctx, body).await }
    });
    // The call sets its total right before it starts its blocking work.
    let mut polls = 0;
    while progress.load().1 == 0 {
        polls += 1;
        assert!(polls < 500, "the call did not start its work");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());

    // The work is still opening the FIFO: the place is still taken.
    assert_eq!(answer(&handler, stats(1_000)).await, Ok(busy.clone()));

    drop(crate::test_helpers::open_fifo_writer(&path, Duration::from_secs(5)).await);
    let mut polls = 0;
    loop {
        polls += 1;
        assert!(polls < 250, "the place did not come back");
        if answer(&handler, stats(1_000)).await != Ok(busy.clone()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ── fields ──────────────────────────────────────────────────────────

fn field(key: &str, kinds: &[&str], class: &str, services: usize) -> Value {
    json!({"key": key, "kinds": kinds, "class": class, "services": services})
}

fn status(covered: (u64, u64), issues: Value) -> Value {
    json!({
        "complete": true,
        "covered": {"after": covered.0, "before": covered.1},
        "remaining": {"files": 0},
        "settled_before": 0,
        "searched": [],
        "issues": issues,
        "took_ms": 0,
    })
}

#[tokio::test]
async fn fields_lists_the_names_of_the_window_by_how_many_services_carry_them() {
    let (tr, remote_dir) = generated();
    let handler = ops_handler(tr, Some(&remote_dir));
    let remote_issue = json!([{
        "kind": "remote_unavailable",
        "files": 1,
        "detail": "files in remote storage are not fetched for this operation",
    }]);
    let all_fields = vec![
        field("body", &["str"], "low", 4),
        field("resource.attributes.service.name", &["str"], "low", 4),
        field("resource.attributes.service.namespace", &["str"], "low", 3),
        field("attributes.http.route", &["str"], "low", 2),
        field("attributes.code", &["int"], "low", 1),
        field("attributes.pid", &["str"], "low", 1),
        field("attributes.retry", &["bool"], "low", 1),
        field("attributes.tail.only", &[], "low", 1),
        field("attributes.user.id", &["str"], "low", 1),
    ];

    let cases: HashMap<&str, (Value, Value)> = HashMap::from([
        (
            "every file of the window, the remote one not fetched",
            (
                json!({"op": "fields", "after": T, "before": T + 100}),
                json!({
                    "fields": all_fields,
                    "matched": 9,
                    "truncated": false,
                    "status": status((T, T + 100), remote_issue.clone()),
                }),
            ),
        ),
        (
            "a term and a limit",
            (
                json!({"op": "fields", "after": T, "before": T + 100, "term": "SERVICE", "limit": 1}),
                json!({
                    "fields": [field("resource.attributes.service.name", &["str"], "low", 4)],
                    "matched": 2,
                    "truncated": true,
                    "status": status((T, T + 100), remote_issue.clone()),
                }),
            ),
        ),
        (
            "one service and the stream without a name",
            (
                json!({"op": "fields", "after": T, "before": T + 100,
                       "where": [{"key": "resource.attributes.service.name", "op": "in", "values": ["checkout"]}]}),
                json!({
                    "fields": [
                        field("body", &["str"], "low", 2),
                        field("resource.attributes.service.name", &["str"], "low", 2),
                        field("attributes.code", &["int"], "low", 1),
                        field("attributes.http.route", &["str"], "low", 1),
                        field("attributes.pid", &["str"], "low", 1),
                        field("resource.attributes.service.namespace", &["str"], "low", 1),
                    ],
                    "matched": 6,
                    "truncated": false,
                    "status": status((T, T + 100), json!([])),
                }),
            ),
        ),
    ]);
    for (name, (body, expected)) in cases {
        assert_eq!(answer(&handler, body).await, Ok(expected), "{name}");
    }
}

/// A name as the files' metadata gives it to `fields`.
fn tallied(name: String, services: usize) -> sfsq::logs::TalliedField {
    sfsq::logs::TalliedField {
        name,
        tier: sfst::FieldTier::Low,
        kinds: sfst::ValueKinds::default(),
        services,
    }
}

// The list ends at `limit` or at its byte budget, whichever comes first, in
// the same order; a name too long to list is left out and the list marked
// truncated, never cut.
#[test]
fn fields_lists_what_fits_its_byte_budget_and_no_name_it_would_cut() {
    use super::handler::listed_fields;
    use super::wire::{FIELDS_LIST_BYTES, FIELDS_NAME_MAX_BYTES};

    let long = |c: &str, bytes: usize| format!("attributes.{}", c.repeat(bytes - 11));
    // Names of 1,000 bytes, more services first: past the budget well
    // before 10,000.
    let mut many = Vec::new();
    for i in 0..10_000 {
        let name = format!("attributes.{i:04}{}", "x".repeat(1_000 - 15));
        many.push(tallied(name, 10_000 - i));
    }
    let many_keys: Vec<String> = many.iter().map(|f| f.name.clone()).collect();

    struct Case {
        fields: Vec<sfsq::logs::TalliedField>,
        term: Option<&'static str>,
        limit: usize,
        /// The keys listed, how many matched, whether truncated.
        expected: (Vec<String>, usize, bool),
    }
    let cases: HashMap<&str, Case> = HashMap::from([
        (
            "names that fit, in the order of services then name",
            Case {
                fields: vec![
                    tallied("b".to_string(), 1),
                    tallied("a".to_string(), 1),
                    tallied("c".to_string(), 2),
                ],
                term: None,
                limit: 10,
                expected: (
                    vec!["c".to_string(), "a".to_string(), "b".to_string()],
                    3,
                    false,
                ),
            },
        ),
        (
            "a name at the bound is listed, one past it is left out",
            Case {
                fields: vec![
                    tallied(long("x", FIELDS_NAME_MAX_BYTES), 1),
                    tallied(long("y", FIELDS_NAME_MAX_BYTES + 1), 3),
                    tallied("short".to_string(), 2),
                ],
                term: None,
                limit: 10,
                expected: (
                    vec!["short".to_string(), long("x", FIELDS_NAME_MAX_BYTES)],
                    3,
                    true,
                ),
            },
        ),
        (
            "a name too long left out under a term",
            Case {
                fields: vec![
                    tallied(long("y", FIELDS_NAME_MAX_BYTES + 1), 3),
                    tallied("attributes.yes".to_string(), 1),
                    tallied("attributes.no".to_string(), 2),
                ],
                term: Some("y"),
                limit: 10,
                expected: (vec!["attributes.yes".to_string()], 2, true),
            },
        ),
        (
            "the limit ends the list before the budget",
            Case {
                fields: many.clone(),
                term: None,
                limit: 100,
                expected: (many_keys[..100].to_vec(), 10_000, true),
            },
        ),
        (
            "the budget ends the list before the limit",
            Case {
                fields: many.clone(),
                term: None,
                limit: 10_000,
                expected: (many_keys[..7_973].to_vec(), 10_000, true),
            },
        ),
    ]);
    for (name, case) in cases {
        let (listed, matched, truncated) = listed_fields(&case.fields, case.term, case.limit);
        let keys: Vec<String> = listed.iter().map(|f| f.key.clone()).collect();
        assert_eq!((keys, matched, truncated), case.expected, "{name}");
        let bytes = serde_json::to_vec(&listed).unwrap().len();
        assert!(bytes <= FIELDS_LIST_BYTES, "{name}: {bytes} bytes");
    }
}

// The largest `fields` answer the limits allow: the most names, each of the
// longest length listed and escaped at six bytes a byte, every kind, the
// largest counts, and a status of every kind of issue.
#[test]
fn the_largest_fields_answer_fits_the_link() {
    use super::handler::listed_fields;
    use super::wire::{
        Covered, FIELDS_LIMIT_MAX, FIELDS_LIST_BYTES, FIELDS_NAME_MAX_BYTES, FieldsAnswer, Issue,
        Next, RemainingWire, Status,
    };

    let mut fields = Vec::new();
    for i in 0..FIELDS_LIMIT_MAX {
        let name = format!("{i:05}{}", "\u{1}".repeat(FIELDS_NAME_MAX_BYTES - 5));
        fields.push(sfsq::logs::TalliedField {
            name,
            tier: sfst::FieldTier::High,
            kinds: sfst::ValueKinds::LEAF_ORDER.into_iter().collect(),
            services: usize::MAX,
        });
    }
    let (listed, matched, truncated) = listed_fields(&fields, None, FIELDS_LIMIT_MAX);
    let list_bytes = serde_json::to_vec(&listed).unwrap().len();
    assert!(truncated && matched == FIELDS_LIMIT_MAX && list_bytes <= FIELDS_LIST_BYTES);

    let detail = "x".repeat(4096);
    let answer = FieldsAnswer {
        fields: listed,
        matched: usize::MAX,
        truncated,
        status: Status {
            complete: false,
            covered: Covered {
                after: u32::MAX,
                before: u32::MAX,
            },
            next: Some(Next {
                v: u32::MAX,
                op: "fields".to_string(),
                query: "f".repeat(16),
                at: None,
                after: None,
                before: u32::MAX,
                files: usize::MAX,
            }),
            remaining: RemainingWire { files: u64::MAX },
            settled_before: u32::MAX,
            searched: Vec::new(),
            issues: vec![
                Issue::SourceFailed {
                    files: u64::MAX,
                    again: 0,
                    detail: detail.clone(),
                },
                Issue::RemoteUnavailable {
                    files: u64::MAX,
                    again: 0,
                    detail: detail.clone(),
                },
                Issue::RemoteUnavailable {
                    files: u64::MAX,
                    again: 0,
                    detail: detail.clone(),
                },
                Issue::Budget { detail },
            ],
            took_ms: u64::MAX,
        },
    };
    let bytes = serde_json::to_vec(&answer).unwrap().len();
    eprintln!("the largest fields answer: {bytes} bytes (its list {list_bytes})");
    assert!(
        bytes < otel_bridge::IPC_MAX_MESSAGE_SIZE,
        "{bytes} bytes do not fit the link"
    );
}

// A question answered in parts: each part says what it covered and what
// remains, its continuation is accepted, the parts join, and a file
// spanning parts (cart's late record) is read by each part it reaches.
#[tokio::test]
async fn fields_continues_a_question_part_by_part() {
    let (tr, remote_dir) = generated();
    let handler = ops_handler(tr, Some(&remote_dir));
    let request = json!({"op": "fields", "after": T, "before": T + 100});

    let fingerprint = super::wire::fingerprint(&json!([T, T + 100, "default", []]));
    let mut next =
        json!({"v": 1, "op": "fields", "query": fingerprint, "before": T + 100, "files": 2});
    let mut parts = Vec::new();
    loop {
        let mut body = request.clone();
        body["next"] = next.clone();
        let v = answer(&handler, body).await.unwrap();
        let status = &v["status"];
        let mut keys: Vec<String> = Vec::new();
        // The name every service carries is counted once per service read.
        let mut services = 0;
        for f in v["fields"].as_array().unwrap() {
            keys.push(f["key"].as_str().unwrap().to_string());
            services = services.max(f["services"].as_u64().unwrap());
        }
        keys.sort();
        parts.push((
            status["covered"]["after"].as_u64().unwrap() - T,
            status["covered"]["before"].as_u64().unwrap() - T,
            status["remaining"]["files"].as_u64().unwrap(),
            services,
            status["issues"].as_array().unwrap().len(),
            status["issues"][0]["again"].as_u64(),
        ));
        if status["complete"] == true {
            assert!(status.get("next").is_none());
            break;
        }
        assert_eq!(status["next"]["before"], status["covered"]["after"]);
        next = status["next"].clone();
        // Two files per part, whatever the pace of this machine.
        next["files"] = json!(2);
    }
    // Part 1: the WAL and the unnamed stream, down to cart's newest record.
    // Part 2: cart and the remote file (not fetched: one issue, plus the
    // budget). Part 3: checkout, and cart and the remote file again for
    // their late records; the remote file is reported as named before.
    assert_eq!(
        parts,
        vec![
            (30, 100, 3, 2, 1, None),
            (10, 30, 3, 1, 2, None),
            (0, 10, 0, 2, 1, Some(1))
        ]
    );
}

#[tokio::test]
async fn a_continuation_of_another_question_is_refused() {
    let handler = ops_handler(registries(), None);
    let fingerprint = super::wire::fingerprint(&json!([T, T + 100, "default", []]));
    let base = json!({"v": 1, "op": "fields", "query": fingerprint, "before": T + 50, "files": 4});
    let with = |key: &str, value: Value| {
        let mut next = base.clone();
        next[key] = value;
        json!({"op": "fields", "after": T, "before": T + 100, "next": next})
    };
    let cases: HashMap<&str, (Value, &str)> = HashMap::from([
        (
            "another version",
            (
                with("v", json!(2)),
                "`next` is of another version; ask the question again",
            ),
        ),
        (
            "another operation",
            (
                with("op", json!("stats")),
                "`next` belongs to another question",
            ),
        ),
        (
            "another query",
            (
                with("query", json!("0000000000000000")),
                "`next` belongs to another question",
            ),
        ),
        (
            "outside the window",
            (
                with("before", json!(T + 101)),
                "`next` continues outside the window of the query",
            ),
        ),
        (
            "at the window's start",
            (
                with("before", json!(T)),
                "`next` continues outside the window of the query",
            ),
        ),
        (
            "no files",
            (with("files", json!(0)), "`next` takes no files"),
        ),
        (
            "another tenant",
            (
                json!({"op": "fields", "after": T, "before": T + 100, "tenant": "other", "next": base.clone()}),
                "`next` belongs to another question",
            ),
        ),
    ]);
    for (name, (body, message)) in cases {
        assert_eq!(
            answer(&handler, body).await,
            Err(refusal("invalid_next", "/next", message)),
            "{name}"
        );
    }

    let accepted = json!({"op": "fields", "after": T, "before": T + 100, "next": base});
    assert!(answer(&handler, accepted).await.is_ok());
}

mod catalogs;
mod record;
mod remote;
mod rows;
mod rows_check;
mod search;
mod stage;
mod stats;
mod stats_check;
mod suggest;

// A continuation's file count is the client's to send back: one larger than
// the server writes is clamped to it, so a forged count cannot make a call
// take every file of its window.
#[test]
fn a_continuation_takes_no_more_files_than_the_server_writes() {
    let fingerprint = super::wire::fingerprint(&json!([T, T + 100, "default", []]));
    let body = |files: u64| {
        json!({"op": "fields", "after": T, "before": T + 100,
               "next": {"v": 1, "op": "fields", "query": fingerprint, "before": T + 50,
                        "files": files}})
    };
    let max = super::wire::MAX_FILES_PER_CALL as u64;
    let cases: HashMap<&str, (u64, usize)> = HashMap::from([
        ("a few", (4, 4)),
        ("the most", (max, max as usize)),
        ("one more", (max + 1, max as usize)),
        ("a billion", (1_000_000_000, max as usize)),
    ]);
    for (name, (sent, taken)) in cases {
        let files = match super::wire::parse_request(&body(sent)) {
            Ok(super::wire::OpRequest::Fields(request)) => request.next.map(|next| next.files),
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!(files, Some(taken), "{name}");
    }
}
