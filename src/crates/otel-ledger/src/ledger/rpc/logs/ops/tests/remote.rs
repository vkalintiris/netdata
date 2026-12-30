//! Tests of the operations over more remote files than the download cache
//! holds together: the answers are those of the same files on the local disk.

use std::collections::HashSet;

use super::*;

/// The seconds of each file's records.
type Files = Vec<Vec<u64>>;

/// `count` files of ten records each, one after another in time.
fn in_a_row(count: u64) -> Files {
    let mut files = Vec::new();
    for f in 0..count {
        files.push((0..10).map(|i| f * 20 + i).collect());
    }
    files
}

/// `count` files that all have a record in the window's last second.
fn in_one_second(count: u64) -> Files {
    let mut files = Vec::new();
    for f in 0..count {
        files.push(vec![f, f + 1, 999]);
    }
    files
}

/// A handler over `files` and its download cache. With `held`, only the
/// remote store has the files and the cache holds about that many of them;
/// without, they are all local.
fn handler(files: &Files, held: Option<f64>) -> (LogsOpsHandler, Option<file_cache::FileCache>) {
    let mut tr = registries();
    let dir = tempfile::tempdir().unwrap().keep();
    for (f, seconds) in files.iter().enumerate() {
        let mut records = Vec::new();
        for &at in seconds {
            records.push(rec(at, vec![("file", s(&format!("f{}", f % 3)))]));
        }
        match held {
            Some(_) => install_remote(&mut tr, &dir, &archive(), f as u64 + 1, vec![records]),
            None => install_sealed(&mut tr, &archive(), f as u64 + 1, vec![records]),
        }
    }
    match held {
        Some(held) => {
            let (handler, cache) = over(tr, &dir, held);
            (handler, Some(cache))
        }
        None => (ops_handler(tr, None), None),
    }
}

/// A handler over `tr` and the remote store in `dir`, with a download cache
/// that holds about `held` of the largest file there.
fn over(tr: TenantRegistries, dir: &Path, held: f64) -> (LogsOpsHandler, file_cache::FileCache) {
    let largest = std::fs::read_dir(dir.join("v2/logs/tenants/default/sfst/2026-04-17"))
        .unwrap()
        .map(|object| object.unwrap().metadata().unwrap().len())
        .max()
        .unwrap();
    let cache = file_cache::FileCache::open(
        tempfile::tempdir().unwrap().keep(),
        (largest as f64 * held) as u64,
    )
    .unwrap();
    let storage =
        file_lifecycle::storage::OpendalStorage::new(&format!("fs://{}", dir.display())).unwrap();
    let handler = over_remote(tr, RemoteRead::new(storage, cache.clone()));
    (handler, cache)
}

fn over_remote(tr: TenantRegistries, remote: RemoteRead) -> LogsOpsHandler {
    let sets = FileSets::new(
        Arc::new(RwLock::new(tr)),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        Some(remote),
    );
    LogsOpsHandler::new(sets, Duration::from_secs(24 * 3600))
}

fn query() -> Value {
    json!({"after": T, "before": T + 1_000})
}

/// The same records, asked with a free text they all have: then whole files
/// are read.
fn text_query() -> Value {
    json!({"after": T, "before": T + 1_000, "text": {"value": "message"}})
}

/// The answers to `body` and its continuations, to the end; none has an
/// issue but that of the budget.
async fn calls(handler: &LogsOpsHandler, mut body: Value) -> Vec<Value> {
    let mut out = Vec::new();
    for _ in 0..200 {
        let got = answer(handler, body.clone()).await.unwrap();
        for issue in got["status"]["issues"].as_array().unwrap() {
            assert_eq!(issue["kind"], "budget", "{issue}");
        }
        let complete = got["status"]["complete"] == json!(true);
        let next = got["status"]["next"].clone();
        out.push(got);
        if complete {
            return out;
        }
        assert_ne!(body.get("next"), Some(&next), "the question did not move");
        body["next"] = next;
    }
    panic!("the question did not end");
}

/// The ids of every row of the window, in the order given.
async fn row_ids(handler: &LogsOpsHandler, query: Value, direction: &str) -> Vec<Value> {
    let body = json!({"op": "rows", "query": query, "limit": 7, "direction": direction});
    let mut ids = Vec::new();
    for got in calls(handler, body).await {
        for row in got["rows"].as_array().unwrap() {
            ids.push(row["id"].clone());
        }
    }
    ids
}

/// The counts of every call of a `stats` question, added up: per bucket, and
/// per value of the attribute `file`; and how many calls it took.
async fn counts(
    handler: &LogsOpsHandler,
    query: Value,
) -> (HashMap<u64, u64>, HashMap<String, u64>, usize) {
    let body = json!({"op": "stats", "query": query, "timeline": {"step": 100},
                      "values": [{"key": "attributes.file"}]});
    let mut buckets = HashMap::new();
    let mut values = HashMap::new();
    let answers = calls(handler, body).await;
    for got in &answers {
        for bucket in got["timeline"]["buckets"].as_array().unwrap() {
            let count = bucket["count"].as_u64().unwrap();
            if count > 0 {
                let start = bucket["start"].as_u64().unwrap() / 100 * 100;
                *buckets.entry(start).or_insert(0) += count;
            }
        }
        for value in got["values"][0]["values"].as_array().unwrap() {
            let name = value[0].as_str().unwrap().to_string();
            *values.entry(name).or_insert(0) += value[1].as_u64().unwrap();
        }
    }
    (buckets, values, answers.len())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_remote_files_than_the_cache_holds_are_all_read() {
    for (name, files) in [
        ("one after another", in_a_row(24)),
        ("all in one second", in_one_second(24)),
    ] {
        let (local, _) = handler(&files, None);
        let records = files.iter().map(Vec::len).sum::<usize>();
        // Batches of two files, and of one that is over the cache's share.
        for held in [8.5, 1.5] {
            let (remote, _) = handler(&files, Some(held));
            for query in [query(), text_query()] {
                for direction in ["backward", "forward"] {
                    let expected = row_ids(&local, query.clone(), direction).await;
                    assert_eq!(expected.len(), records);
                    let got = row_ids(&remote, query.clone(), direction).await;
                    assert_eq!(got, expected, "{name}, {held}, {direction}");
                }
                let (buckets, values, _) = counts(&local, query.clone()).await;
                assert_eq!(values.values().sum::<u64>() as usize, records);
                let (got_buckets, got_values, _) = counts(&remote, query).await;
                assert_eq!(got_buckets, buckets, "{name}, {held}");
                assert_eq!(got_values, values, "{name}, {held}");
            }
        }
    }
}

// A call takes one batch of downloads, unless more files share its edge's
// second: those it must read to state any part exactly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stats_call_takes_one_batch_or_the_files_of_a_second() {
    let (row, _) = handler(&in_a_row(24), Some(8.5));
    assert_eq!(
        counts(&row.with_stats_first_files(24), text_query())
            .await
            .2,
        12
    );
    let (second, _) = handler(&in_one_second(24), Some(8.5));
    assert_eq!(
        counts(&second.with_stats_first_files(1), text_query())
            .await
            .2,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_reads_more_files_than_the_cache_holds() {
    let files = in_one_second(24);
    for query in [query(), text_query()] {
        let body = json!({"op": "search", "query": query, "limit": 100,
                          "timeline": {"step": 1_000}, "values": [{"key": "attributes.file"}]});
        let mut answers = Vec::new();
        for held in [None, Some(8.5)] {
            let (handler, _) = handler(&files, held);
            let mut got = calls(&handler, body.clone()).await;
            assert_eq!(got.len(), 1, "{held:?}");
            answers.push(got.remove(0));
        }
        assert_eq!(answers[1], answers[0]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_that_share_a_small_cache_all_answer() {
    let files = in_one_second(16);
    let (local, _) = handler(&files, None);
    let (remote, _) = handler(&files, Some(4.5));
    let rows = row_ids(&local, text_query(), "backward").await;
    let (buckets, values, _) = counts(&local, text_query()).await;
    let all = async {
        tokio::join!(
            row_ids(&remote, text_query(), "backward"),
            row_ids(&remote, text_query(), "backward"),
            counts(&remote, text_query()),
            counts(&remote, text_query()),
        )
    };
    let (a, b, c, d) = tokio::time::timeout(Duration::from_secs(60), all)
        .await
        .expect("the calls wait for each other");
    assert_eq!((&a, &b), (&rows, &rows));
    for (got_buckets, got_values, _) in [c, d] {
        assert_eq!((&got_buckets, &got_values), (&buckets, &values));
    }
}

// The newest file fills the page. The files after it are of the same wave,
// since their times overlap its own, but beyond the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_beyond_the_page_is_not_downloaded() {
    let mut files = vec![vec![1, 900, 900, 900, 900, 900]];
    for f in 0..6 {
        files.push(vec![100 + f]);
    }
    let (handler, cache) = handler(&files, Some(3.5));
    let body = json!({"op": "rows", "query": text_query(), "limit": 3});
    let got = answer(&handler, body).await.unwrap();
    assert_eq!(got["rows"].as_array().unwrap().len(), 3);
    assert_eq!(cache.unwrap().file_count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_larger_than_the_cache_costs_only_itself() {
    let mut files = in_one_second(6);
    // Many seconds, so many times the size of the others.
    files.push((200..1_000).collect());
    let (handler, cache) = handler(&files, Some(0.9));
    let mut body = json!({"op": "rows", "query": text_query(), "limit": 50});
    let mut rows = 0;
    let mut unavailable = Vec::new();
    loop {
        let got = answer(&handler, body.clone()).await.unwrap();
        rows += got["rows"].as_array().unwrap().len();
        for issue in got["status"]["issues"].as_array().unwrap() {
            if issue["kind"] == "remote_unavailable" {
                unavailable.push(issue.clone());
            }
        }
        if got["status"]["complete"] == json!(true) {
            break;
        }
        body["next"] = got["status"]["next"].clone();
    }
    assert_eq!(rows, 18);
    assert_eq!(unavailable.len(), 1, "{unavailable:?}");
    assert_eq!(unavailable[0]["files"], 1);
    let detail = unavailable[0]["detail"].as_str().unwrap();
    let capacity = cache.unwrap().capacity();
    assert!(
        detail.ends_with(&format!("exceed the read cache ({capacity} bytes)")),
        "{detail}"
    );
}

// A file evicted to remote storage after the call described it is fetched
// while the call holds its other remote file in the cache. Another call holds
// the rest, and might be waiting for this one: the wait ends.
#[tokio::test(start_paused = true)]
async fn a_fetch_that_holds_other_files_does_not_wait_for_ever() {
    let records = || vec![vec![rec(999, vec![])]];
    let mut tr = registries();
    let dir = tempfile::tempdir().unwrap().keep();
    install_remote(&mut tr, &dir, &archive(), 1, records());
    install_sealed(&mut tr, &cart(), 3, records());
    let (handler, cache) = over(tr, &dir, 2.5);
    // Of the room for 2.5 files, the other call holds one file's.
    let bytes = cache.capacity() as usize * 2 / 5;
    let other = file_cache::Want {
        filename: "other".to_string(),
        size: bytes as u64,
    };
    let _held = cache
        .acquire(
            &[other],
            |_: &str| async move { Ok(vec![0u8; bytes]) },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let store = dir.clone();
    handler
        .file_sets()
        .between_describe_and_open(Box::new(move |tr| {
            let reg = tr.get_or_create(&TenantId::from("default"));
            let path = reg.sfst.file_path(file_id(&cart(), 3));
            reg.sfst.remove(3);
            std::fs::remove_file(path).unwrap();
            install_remote(tr, &store, &cart(), 3, vec![vec![rec(999, vec![])]]);
        }));
    let body = json!({"op": "stats", "query": text_query(), "timeline": {"step": 1_000}});
    let started = tokio::time::Instant::now();
    let got = answer(&handler, body).await.unwrap();
    assert!(started.elapsed() >= Duration::from_secs(30));
    assert_eq!(got["timeline"]["buckets"][0]["count"], 1);
    assert_eq!(
        got["status"]["issues"],
        json!([{"kind": "remote_unavailable", "files": 1,
                "detail": "not downloaded within 30 s"}])
    );
}

/// Three files of 4,000 records each: a value of its own per record, a host
/// of twenty, a number, and a field that half the records have.
fn wide() -> Vec<Vec<Rec>> {
    let mut files = Vec::new();
    for f in 0..3u64 {
        let mut records = Vec::new();
        for i in 0..4_000u64 {
            let n = f * 4_000 + i;
            let mut attributes = vec![
                (
                    "id",
                    s(&format!("{:016x}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15))),
                ),
                ("host", s(&format!("host-{}", n * n % 20))),
                ("size", Av::IntValue((n % 900) as i64)),
            ];
            if n % 2 == 0 {
                attributes.push(("half", s("yes")));
            }
            records.push(rec(f * 300 + i / 10, attributes));
        }
        files.push(records);
    }
    files
}

/// Files put into a remote store once, for many handlers.
struct Store {
    dir: PathBuf,
    entries: Vec<otel_catalog::CatalogEntry>,
}

impl Store {
    fn new(files: &[Vec<Rec>]) -> Store {
        let dir = tempfile::tempdir().unwrap().keep();
        let mut entries = Vec::new();
        for (f, records) in files.iter().enumerate() {
            let frames = vec![records.clone()];
            entries.push(store_remote(&dir, &archive(), f as u64 + 1, frames));
        }
        Store { dir, entries }
    }

    /// A handler that reads the files by pieces, the first of `first` bytes,
    /// and its cache, which is empty.
    fn by_pieces(&self, first: usize) -> (LogsOpsHandler, file_cache::FileCache) {
        let mut tr = registries();
        for entry in &self.entries {
            crate::test_helpers::track_catalog_entry(&mut tr, "default", entry.clone());
        }
        let (handler, cache) = over(tr, &self.dir, 8.5);
        (handler.with_first_piece(first), cache)
    }

    /// The object of the second file.
    fn second(&self) -> PathBuf {
        self.dir.join(&self.entries[1].remote_key)
    }
}

/// A handler over the same files, local.
fn all_local(files: &[Vec<Rec>]) -> LogsOpsHandler {
    let mut tr = registries();
    for (f, records) in files.iter().enumerate() {
        install_sealed(&mut tr, &archive(), f as u64 + 1, vec![records.clone()]);
    }
    ops_handler(tr, None)
}

/// Conditions on the records of [`wide`] that read a file in different ways.
fn filters() -> [Value; 8] {
    let some_id = format!("{:016x}", 5_000u64.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    [
        json!([]),
        json!([{"key": "attributes.host", "op": "in", "values": ["host-1", "host-4"]}]),
        json!([{"key": "attributes.host", "op": "not_in", "values": ["host-1", null]}]),
        json!([{"key": "attributes.half", "op": "in", "values": [null]}]),
        json!([{"key": "attributes.id", "op": "in", "values": [some_id]}]),
        json!([{"key": "attributes.id", "op": "in", "values": ["no such id"]}]),
        json!([{"key": "attributes.id", "op": "contains", "value": "abc"}]),
        json!([{"key": "attributes.size", "op": "gt", "value": "850"},
               {"key": "attributes.host", "op": "in", "values": ["host-9"]}]),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_by_pieces_are_those_of_local_files() {
    let files = wide();
    let local = all_local(&files);
    let store = Store::new(&files);
    let mut whole = 0;
    for filter in filters() {
        // Edges inside files, and slots narrower than a file.
        let query = json!({"after": T + 37, "before": T + 811, "where": filter});
        let body = json!({"op": "stats", "query": query,
                          "timeline": {"step": 60, "by": "attributes.host"},
                          "values": [{"key": "attributes.host"}, {"key": "attributes.half"},
                                     {"key": "attributes.id"}]});
        let expected = answer(&local, body.clone()).await.unwrap();
        assert_eq!(expected["status"]["complete"], json!(true));
        for first in [64, 4 << 10, 32 << 10, 1 << 30] {
            let (remote, cache) = store.by_pieces(first);
            let got = answer(&remote, body.clone()).await.unwrap();
            for part in ["timeline", "values"] {
                assert_eq!(got[part], expected[part], "{filter}, {first}");
            }
            let status = |got: &Value| {
                (
                    got["status"]["complete"].clone(),
                    got["status"]["issues"].clone(),
                )
            };
            assert_eq!(status(&got), status(&expected), "{filter}, {first}");
            whole += cache.file_count();
        }
    }
    // Some of these need most of a file, and take it whole.
    assert!(whole > 0);
}

// The number of requests is what a count costs: a new reading that does not
// find its bytes in the first piece shows here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_count_asks_for_few_pieces_and_no_whole_file() {
    let body = json!({"op": "stats", "query": query(),
                      "timeline": {"step": 60, "by": "attributes.host"}});
    let store = Store::new(&wide());
    for (first, requests) in [(4 << 10, 9), (super::super::pieces::FIRST_PIECE, 3)] {
        let (handler, cache) = store.by_pieces(first);
        calls(&handler, body.clone()).await;
        assert_eq!(cache.file_count(), 0, "{first}");
        assert_eq!(handler.file_sets().pieces_read(), requests, "{first}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_cannot_be_read_by_pieces_is_named_once() {
    let body = json!({"op": "stats", "query": query(),
                      "timeline": {"step": 60, "by": "attributes.host"}});
    let store = Store::new(&wide());
    let object = store.second();
    let good = std::fs::read(&object).unwrap();
    for damage in ["removed", "cut", "changed"] {
        let (handler, _) = store.by_pieces(4 << 10);
        let mut bytes = good.clone();
        match damage {
            "removed" => std::fs::remove_file(&object).unwrap(),
            "cut" => std::fs::write(&object, &bytes[..5_000]).unwrap(),
            _ => {
                bytes[4 << 10..].fill(0x5a);
                std::fs::write(&object, &bytes).unwrap();
            }
        }
        let got = answer(&handler, body.clone()).await.unwrap();
        let mut counted = 0;
        for bucket in got["timeline"]["buckets"].as_array().unwrap() {
            counted += bucket["count"].as_u64().unwrap();
        }
        assert_eq!(counted, 8_000, "{damage}");
        let issues = got["status"]["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{damage}: {issues:?}");
        if damage != "changed" {
            assert_eq!(issues[0]["detail"], "the download failed");
        }
        let kind = match damage {
            "changed" => "source_failed",
            _ => "remote_unavailable",
        };
        assert_eq!(
            (&issues[0]["kind"], &issues[0]["files"]),
            (&json!(kind), &json!(1))
        );
    }
}

/// An answer without what depends on the pace of the machine.
fn steady(mut answer: Value) -> Value {
    for at in ["/status/next", "/then/rows", "/then/stats"] {
        if let Some(next) = answer.pointer_mut(at).and_then(Value::as_object_mut) {
            next.remove("files");
        }
    }
    answer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lines_by_pieces_are_those_of_local_files() {
    let files = wide();
    let slow = Duration::from_secs(600);
    let local = all_local(&files).with_budget(slow);
    let store = Store::new(&files);
    for filter in filters() {
        let query = json!({"after": T + 37, "before": T + 811, "where": filter});
        let mut bodies = vec![json!({"op": "search", "query": query, "limit": 20,
                                     "timeline": {"step": 60, "by": "attributes.host"},
                                     "values": [{"key": "attributes.half"}]})];
        for direction in ["backward", "forward"] {
            for limit in [1, 150] {
                bodies.push(json!({"op": "rows", "query": query, "limit": limit,
                                   "direction": direction}));
            }
        }
        for mut body in bodies {
            // The page and the one after it.
            for page in 0..2 {
                let expected = steady(answer(&local, body.clone()).await.unwrap());
                for first in [64, 4 << 10, 32 << 10] {
                    let (remote, _) = store.by_pieces(first);
                    let got = answer(&remote.with_budget(slow), body.clone())
                        .await
                        .unwrap();
                    assert_eq!(steady(got), expected, "{body}, {first}, {page}");
                }
                let next = answer(&local, body.clone()).await.unwrap()["status"]["next"].clone();
                if next.is_null() || body["op"] == "search" {
                    break;
                }
                body["next"] = next;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_by_pieces_is_that_of_the_local_file() {
    let files = wide();
    let local = all_local(&files);
    let store = Store::new(&files);
    let list = json!({"op": "rows", "query": query(), "limit": 3, "direction": "forward"});
    let list = answer(&local, list).await.unwrap();
    for row in list["rows"].as_array().unwrap() {
        let body = json!({"op": "record", "id": row["id"]});
        let expected = answer(&local, body.clone()).await.unwrap();
        for first in [64, 4 << 10] {
            let (remote, _) = store.by_pieces(first);
            assert_eq!(answer(&remote, body.clone()).await.unwrap(), expected);
        }
    }
}

// Whatever part of a file is gone, the lines given are right, and a file that
// should have given one and could not is named.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_lost_a_part_gives_no_wrong_line() {
    let files = wide();
    let slow = Duration::from_secs(600);
    let local = all_local(&files).with_budget(slow);
    let query = json!({"after": T, "before": T + 1_000, "where": [
        {"key": "attributes.host", "op": "in", "values": ["host-9"]},
        {"key": "attributes.size", "op": "gt", "value": "850"}]});
    let body = json!({"op": "search", "query": query, "limit": 500, "timeline": {"step": 60}});
    let expected = answer(&local, body.clone()).await.unwrap();
    assert_eq!(expected["status"]["complete"], json!(true));
    let expected = expected["rows"].as_array().unwrap();
    let store = Store::new(&files);
    let object = store.second();
    let good = std::fs::read(&object).unwrap();
    let mut lost = HashMap::new();
    for part in 0..12 {
        for damage in ["cut", "changed"] {
            let (handler, _) = store.by_pieces(4 << 10);
            let mut bytes = good.clone();
            let at = bytes.len() * part / 12;
            let end = bytes.len() * (part + 1) / 12;
            match damage {
                "cut" => bytes.truncate(at),
                _ => bytes[at..end].fill(0x5a),
            }
            std::fs::write(&object, &bytes).unwrap();
            let got = answer(&handler.with_budget(slow), body.clone())
                .await
                .unwrap();
            let rows = got["rows"].as_array().unwrap();
            for row in rows {
                assert!(expected.contains(row), "{part}, {damage}: {row}");
            }
            let mut named = Vec::new();
            for issue in got["status"]["issues"].as_array().unwrap() {
                assert_eq!(issue["files"], 1, "{part}, {damage}");
                named.push(issue["kind"].as_str().unwrap().to_string());
            }
            if rows.len() < expected.len() {
                assert_eq!(named.len(), 1, "{part}, {damage}: {named:?}");
            }
            assert!(named.len() < 2, "{part}, {damage}: {named:?}");
            for kind in named {
                *lost.entry((damage, kind)).or_insert(0) += 1;
            }
        }
    }
    assert!(lost[&("cut", "remote_unavailable".to_string())] > 0);
    assert!(lost[&("changed", "source_failed".to_string())] > 0);
}

// Nothing of a file read by pieces stays from call to call, so the store may
// give it to one call and not to the next: that one says what it lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_fails_in_a_later_call_is_named_by_it() {
    let records = (0..2_000).map(|i| rec(i / 2, vec![])).collect::<Vec<_>>();
    let store = Store::new(&[records]);
    let object = store.dir.join(&store.entries[0].remote_key);
    let away = object.with_extension("away");
    let timeline = json!({"step": 1_000});
    for (op, then) in [("rows", "rows"), ("search", "rows"), ("search", "stats")] {
        let (handler, _) = store.by_pieces(super::super::pieces::FIRST_PIECE);
        let ask = |op: &str| match op {
            "rows" => json!({"op": op, "query": query(), "limit": 20}),
            "stats" => json!({"op": op, "query": query(), "timeline": timeline}),
            _ => json!({"op": op, "query": query(), "limit": 20, "timeline": timeline}),
        };
        let first = answer(&handler, ask(op)).await.unwrap();
        let next = match op {
            "rows" => first["status"]["next"].clone(),
            _ => first["then"][then].clone(),
        };
        assert_eq!(first["status"]["issues"], json!([]), "{op}");
        std::fs::rename(&object, &away).unwrap();
        let mut body = ask(then);
        body["next"] = next;
        let got = answer(&handler, body).await.unwrap();
        std::fs::rename(&away, &object).unwrap();
        assert_eq!(
            got["status"]["issues"],
            json!([{"kind": "remote_unavailable", "files": 1, "again": 1,
                    "detail": "the download failed"}]),
            "{op}, {then}"
        );
    }
}

// The page ends inside the second that both files share, on a row of the one
// that could be read: the other's rows before it are lost to the question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_that_ends_inside_a_second_names_the_file_it_lacked() {
    let file = |f: u64| (0..30).map(move |i| rec(999, vec![("n", s(&format!("{f}-{i}")))]));
    let store = Store::new(&[file(0).collect(), file(1).collect()]);
    let mut lost = 0;
    for entry in &store.entries {
        let object = store.dir.join(&entry.remote_key);
        let away = object.with_extension("away");
        let (handler, _) = store.by_pieces(super::super::pieces::FIRST_PIECE);
        let mut body = json!({"op": "rows", "query": query(), "limit": 20});
        std::fs::rename(&object, &away).unwrap();
        let first = answer(&handler, body.clone()).await.unwrap();
        std::fs::rename(&away, &object).unwrap();
        assert_eq!(first["status"]["issues"][0]["files"], 1);
        body["next"] = first["status"]["next"].clone();
        let mut rows = 20;
        for got in calls(&handler, body).await {
            rows += got["rows"].as_array().unwrap().len();
        }
        lost += 60 - rows;
    }
    assert!(lost > 0);
}

// Downloads that all run out of their time: the call asks for no more than run
// at once, and not for the same again.
#[tokio::test(start_paused = true)]
async fn a_store_that_hangs_on_whole_files_is_not_waited_for_file_by_file() {
    let mut files = Vec::new();
    for f in 0..10 {
        files.push(vec![rec(999, vec![("message", s(&format!("{f}")))])]);
    }
    let store = Store::new(&files);
    // Takes connections, and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((connection, _)) = listener.accept().await {
            open.push(connection);
        }
    });
    let storage = file_lifecycle::storage::OpendalStorage::new(&s3(address)).unwrap();
    let largest = store.entries.iter().map(|e| e.size.as_u64()).max().unwrap();
    // One batch; and a batch for each file, where the first proves nothing.
    for (files, held, times) in [(3, 50, 1), (10, 50, 1), (10, 2, 2)] {
        let dir = tempfile::tempdir().unwrap().keep();
        let cache = file_cache::FileCache::open(dir, largest * held).unwrap();
        for op in ["rows", "search", "stats"] {
            let mut tr = registries();
            for entry in &store.entries[..files] {
                crate::test_helpers::track_catalog_entry(&mut tr, "default", entry.clone());
            }
            let handler = over_remote(tr, RemoteRead::new(storage.clone(), cache.clone()));
            let mut body = json!({"op": op, "query": text_query()});
            if op != "stats" {
                body["limit"] = json!(20);
            }
            if op != "rows" {
                body["timeline"] = json!({"step": 1_000});
            }
            let started = tokio::time::Instant::now();
            let got = answer(&handler, body).await.unwrap();
            let took = started.elapsed().as_secs();
            let case = format!("{op}, {files} files, {held}: {took} s");
            assert!(took >= 30 * times && took < 30 * times + 10, "{case}");
            assert_eq!(got["status"]["issues"][0]["files"], files, "{case}");
            assert_eq!(got["status"]["complete"], json!(true), "{case}");
        }
    }
}

/// Serves the objects under `dir`; the one named `bad` is always a 500.
async fn serve(dir: PathBuf, bad: String) -> std::net::SocketAddr {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            let (dir, bad) = (dir.clone(), bad.clone());
            tokio::spawn(async move {
                let mut connection = BufReader::new(connection);
                loop {
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        if connection.read_line(&mut head).await.unwrap_or(0) == 0 {
                            return;
                        }
                    }
                    let path = head.split(' ').nth(1).unwrap();
                    let key = path.split('?').next().unwrap();
                    let key = key.trim_start_matches("/bucket/");
                    let answer = if key == bad {
                        b"HTTP/1.1 500 x\r\ncontent-length: 0\r\n\r\n".to_vec()
                    } else {
                        let data = std::fs::read(dir.join(key)).unwrap();
                        let head = head.to_lowercase();
                        let range = head.split_once("range: bytes=").unwrap().1;
                        let (a, b) = range.lines().next().unwrap().split_once('-').unwrap();
                        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                        let mut answer = format!(
                            "HTTP/1.1 206 x\r\ncontent-length: {}\r\n\
                             content-range: bytes {a}-{b}/{}\r\n\r\n",
                            b - a + 1,
                            data.len()
                        )
                        .into_bytes();
                        answer.extend_from_slice(&data[a..=b]);
                        answer
                    };
                    if connection.write_all(&answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    address
}

// The first round of a list is one file, when files follow one another in time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_object_that_the_store_cannot_give_costs_only_itself() {
    let mut files = Vec::new();
    for seconds in in_a_row(20) {
        files.push(seconds.into_iter().map(|at| rec(at, vec![])).collect());
    }
    let store = Store::new(&files);
    let bad = store.entries[19].remote_key.clone();
    let address = serve(store.dir.clone(), bad).await;
    let storage = file_lifecycle::storage::OpendalStorage::new(&s3(address)).unwrap();
    for op in ["rows", "search"] {
        let mut tr = registries();
        for entry in &store.entries {
            crate::test_helpers::track_catalog_entry(&mut tr, "default", entry.clone());
        }
        let dir = tempfile::tempdir().unwrap().keep();
        let cache = file_cache::FileCache::open(dir, 1 << 30).unwrap();
        let handler = over_remote(tr, RemoteRead::new(storage.clone(), cache))
            .with_budget(Duration::from_secs(600));
        let mut body = json!({"op": op, "query": query(), "limit": 20});
        if op == "search" {
            body["timeline"] = json!({"step": 1_000});
        }
        let got = answer(&handler, body).await.unwrap();
        assert_eq!(got["rows"].as_array().unwrap().len(), 20, "{op}");
        assert_eq!(
            got["status"]["issues"],
            json!([{"kind": "remote_unavailable", "files": 1,
                    "detail": "the download failed"}]),
            "{op}"
        );
    }
}

/// A file in the store and a local one of the same hundred seconds, the
/// handler over them, and the catalog that lists the first.
fn one_of_each() -> (LogsOpsHandler, PathBuf) {
    let records = |n: &str| (0..100).map(|i| rec(i, vec![("n", s(n))])).collect();
    let dir = tempfile::tempdir().unwrap().keep();
    let mut tr = registries();
    install_sealed(&mut tr, &cart(), 1, vec![records("local")]);
    let entry = store_remote(&dir, &archive(), 2, vec![records("remote")]);
    let catalog = crate::test_helpers::track_catalog_entry(&mut tr, "default", entry);
    (ops_handler(tr, Some(&dir)), catalog)
}

fn unlisted() -> Value {
    json!({"kind": "remote_unavailable", "files": 0,
           "detail": "1 catalog(s) of remote files could not be read; the files they list are unknown"})
}

// Every call reads the catalogs for itself, so each says when it could not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_catalog_that_cannot_be_read_is_named_by_every_call() {
    let (handler, catalog) = one_of_each();
    let good = std::fs::read(&catalog).unwrap();
    let window = json!({"after": T, "before": T + 100});
    let ask = |op: &str| match op {
        "rows" => json!({"op": op, "query": window, "limit": 20}),
        "stats" => json!({"op": op, "query": window, "timeline": {"step": 1_000}}),
        _ => json!({"op": op, "query": window, "limit": 20, "timeline": {"step": 1_000}}),
    };
    let mut bodies = vec![ask("rows")];
    for direction in ["backward", "forward"] {
        let mut body = ask("rows");
        body["direction"] = json!(direction);
        body["anchor"] = json!({"time": ((T + 50) * NS).to_string()});
        bodies.push(body);
    }
    for (op, then) in [("rows", "rows"), ("search", "rows"), ("search", "stats")] {
        let first = answer(&handler, ask(op)).await.unwrap();
        assert_eq!(first["status"]["issues"], json!([]), "{op}");
        let mut body = ask(then);
        body["next"] = match op {
            "rows" => first["status"]["next"].clone(),
            _ => first["then"][then].clone(),
        };
        assert!(body["next"].is_object(), "{op}, {then}");
        bodies.push(body);
    }
    let list = answer(&handler, ask("rows")).await.unwrap();
    let mut ids = HashMap::new();
    for row in list["rows"].as_array().unwrap() {
        let of = if row.to_string().contains("remote") {
            "remote"
        } else {
            "local"
        };
        ids.insert(of, row["id"].clone());
    }

    let mut body = ask("rows");
    body["anchor"] = json!({"id": ids["remote"]});
    bodies.push(body);

    std::fs::write(&catalog, b"damaged").unwrap();
    for body in bodies {
        let got = answer(&handler, body.clone()).await.unwrap();
        assert_eq!(got["status"]["issues"], json!([unlisted()]), "{body}");
    }
    let record = |of: &str| json!({"op": "record", "id": ids[of]});
    let got = answer(&handler, record("remote")).await.unwrap();
    assert_eq!(got, json!({"issues": [unlisted()]}));
    let got = answer(&handler, record("local")).await.unwrap();
    assert!(got["record"].is_object(), "{got}");
    std::fs::write(&catalog, &good).unwrap();
    let got = answer(&handler, record("remote")).await.unwrap();
    assert!(got["record"].is_object(), "{got}");
}

// A local file that left during the call may have gone to the store: when the
// catalogs cannot tell, it is not taken for one that no longer exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_left_while_a_catalog_cannot_be_read_is_named() {
    for op in ["rows", "record"] {
        let (handler, catalog) = one_of_each();
        std::fs::write(&catalog, b"damaged").unwrap();
        handler
            .file_sets()
            .between_describe_and_open(Box::new(|tr| {
                let reg = tr.get_or_create(&TenantId::from("default"));
                let path = reg.sfst.file_path(file_id(&cart(), 1));
                reg.sfst.remove(1);
                std::fs::remove_file(path).unwrap();
            }));
        let id = sfsq::logs::RecordId {
            timestamp_ns: (T * NS) as i64,
            file: file_id(&cart(), 1),
            rank: 0,
        };
        let body = match op {
            "rows" => json!({"op": op, "query": query(), "limit": 5}),
            _ => json!({"op": op, "id": id.encode()}),
        };
        let got = answer(&handler, body).await.unwrap();
        let left = json!({"kind": "remote_unavailable", "files": 1,
            "detail": "no longer local, and a catalog of remote files could not be read"});
        match op {
            "rows" => assert_eq!(got["status"]["issues"], json!([unlisted(), left])),
            _ => assert_eq!(got, json!({"issues": [left]})),
        }
    }
}

/// The issues about files of every call of `body`, to the end.
async fn issues(handler: &LogsOpsHandler, mut body: Value) -> Vec<Vec<Value>> {
    let mut out = Vec::new();
    loop {
        let got = answer(handler, body.clone()).await.unwrap();
        let mut of_files = Vec::new();
        for issue in got["status"]["issues"].as_array().unwrap() {
            if issue["kind"] != "budget" {
                of_files.push(issue.clone());
            }
        }
        out.push(of_files);
        if got["status"]["complete"] == json!(true) {
            return out;
        }
        body["next"] = got["status"]["next"].clone();
    }
}

/// How many files the calls that made `issues` name, each once.
fn named_once(issues: &[Vec<Value>]) -> u64 {
    let mut files = 0;
    for issue in issues.iter().flatten() {
        files += issue["files"].as_u64().unwrap() - issue["again"].as_u64().unwrap_or(0);
    }
    files
}

// Two files, one after the other in time, each with a part damaged that only
// the printing of its rows reads. Some damage costs every page of a file its
// rows, some only a page that is not the file's home.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_whose_rows_are_lost_is_new_to_one_page_and_has_its_name() {
    let mut files = Vec::new();
    for f in 0..2u64 {
        let mut records = Vec::new();
        for i in 0..3_000u64 {
            let id = (f * 3_000 + i).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            records.push(rec(
                f * 100 + i / 30,
                vec![("id", s(&format!("{id:016x}")))],
            ));
        }
        files.push(records);
    }
    let store = Store::new(&files);
    let mut good = Vec::new();
    for entry in &store.entries {
        good.push(std::fs::read(store.dir.join(&entry.remote_key)).unwrap());
    }
    let mut names = HashSet::new();
    for entry in &store.entries {
        names.insert(entry.id.to_filename("sfst"));
    }
    let mut new_once = 0;
    for part in 0..24 {
        for (entry, good) in store.entries.iter().zip(&good) {
            let mut bytes = good.clone();
            let n = bytes.len();
            bytes[n * part / 24..n * (part + 1) / 24].fill(0x5a);
            std::fs::write(store.dir.join(&entry.remote_key), bytes).unwrap();
        }
        let (handler, _) = store.by_pieces(4 << 10);
        let body = json!({"op": "rows", "query": query(), "limit": 500});
        let calls = issues(&handler, body).await;
        let mut lost = HashSet::new();
        for issue in calls.iter().flatten() {
            let detail = issue["detail"].as_str().unwrap();
            if let Some((file, _)) = detail.split_once(": cannot read its rows") {
                lost.insert(file.rsplit('/').next().unwrap().to_string());
            }
        }
        if lost.is_empty() {
            continue;
        }
        assert_eq!(lost, names, "{part}");
        assert!(named_once(&calls) <= 2, "{part}: {calls:?}");
        new_once += usize::from(named_once(&calls) == 2);
    }
    assert!(new_once > 0);
}

// Two files that can never be read: one spans the anchor, the other is beyond
// the first page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_spans_the_anchor_is_new_to_one_page() {
    let mut tr = registries();
    let run = |from: u64, to: u64| vec![(from..to).map(|i| rec(i, vec![])).collect()];
    install_sealed(&mut tr, &cart(), 1, run(0, 100));
    install_sealed(&mut tr, &archive(), 2, run(40, 60));
    install_sealed(&mut tr, &archive(), 3, run(5, 15));
    install_sealed(&mut tr, &archive(), 4, run(85, 95));
    let reg = tr.get_or_create(&TenantId::from("default"));
    for seq in [2, 3, 4] {
        std::fs::remove_file(reg.sfst.file_path(file_id(&archive(), seq))).unwrap();
    }
    let handler = ops_handler(tr, None);
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 50) * NS) as i64,
        file: file_id(&cart(), 1),
        rank: 0,
    };
    let time = |ns: u64| json!({"time": ns.to_string()});
    for anchor in [
        time((T + 50) * NS),
        time((T + 50) * NS + 1),
        json!({"id": id.encode()}),
    ] {
        for direction in ["backward", "forward"] {
            let body = json!({"op": "rows", "query": query(), "limit": 25,
                              "direction": direction, "anchor": anchor});
            let calls = issues(&handler, body).await;
            assert!(calls.len() > 1);
            assert_eq!(named_once(&calls), 2, "{anchor}, {direction}: {calls:?}");
        }
    }
}

/// The address of a bucket behind the stand-in server at `address`.
fn s3(address: std::net::SocketAddr) -> String {
    format!(
        "s3://bucket/?endpoint=http://{address}&region=here&access_key_id=a\
         &secret_access_key=b&disable_config_load=true&disable_ec2_metadata=true"
    )
}

// The files of one second, more than one round takes: the rounds after the
// first would each wait for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_that_does_not_answer_is_asked_for_one_round() {
    let files = super::super::pieces::FILES_AT_ONCE + 44;
    let mut tr = registries();
    for f in 1..=files as u64 {
        let entry = otel_catalog::CatalogEntry {
            id: file_id(&archive(), f),
            remote_key: format!("{f}"),
            min_timestamp_s: T as u32,
            max_timestamp_s: T as u32,
            record_count: 1,
            content_meta: Default::default(),
            size: ByteSize(1 << 20),
            uploaded_at_ns: TimestampNs(0),
            remote_etag: None,
        };
        crate::test_helpers::track_catalog_entry(&mut tr, "default", entry);
    }
    // The address of a listener that is gone.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let storage = file_lifecycle::storage::OpendalStorage::new(&s3(address)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache = file_cache::FileCache::open(dir.path().to_path_buf(), 1 << 20).unwrap();
    let handler = over_remote(tr, RemoteRead::new(storage, cache));
    let body = json!({"op": "stats", "query": query(), "timeline": {"step": 1_000}});
    let got = answer(&handler, body).await.unwrap();
    assert_eq!(
        got["status"]["issues"],
        json!([{"kind": "remote_unavailable", "files": files,
                "detail": "the download failed (and 299 more)"}])
    );
    assert_eq!(
        handler.file_sets().pieces_read(),
        super::super::pieces::FILES_AT_ONCE
    );
}

// A file already in the download cache is read from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cached_file_is_not_asked_for() {
    let (handler, cache) = Store::new(&wide()).by_pieces(4 << 10);
    let list = json!({"op": "rows", "query": text_query(), "limit": 1});
    answer(&handler, list).await.unwrap();
    let cached = cache.file_count();
    assert!(cached > 0);
    let body = json!({"op": "stats", "query": query(), "timeline": {"step": 1_000}});
    let got = answer(&handler, body).await.unwrap();
    assert_eq!(got["timeline"]["buckets"][0]["count"], 12_000);
    let (other, _) = Store::new(&wide()[..3 - cached]).by_pieces(4 << 10);
    let body = json!({"op": "stats", "query": query(), "timeline": {"step": 1_000}});
    answer(&other, body).await.unwrap();
    assert_eq!(
        handler.file_sets().pieces_read(),
        other.file_sets().pieces_read()
    );
}
