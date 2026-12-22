//! Tests of the operations over more remote files than the download cache
//! holds together: the answers are those of the same files on the local disk.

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
    let largest = std::fs::read_dir(dir.join("v2/logs/tenants/default/sfst"))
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
    let sets = FileSets::new(
        Arc::new(RwLock::new(tr)),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        Some(RemoteRead::new(storage, cache.clone())),
    );
    (
        LogsOpsHandler::new(sets, Duration::from_secs(24 * 3600)),
        cache,
    )
}

fn query() -> Value {
    json!({"after": T, "before": T + 1_000})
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
async fn row_ids(handler: &LogsOpsHandler, direction: &str) -> Vec<Value> {
    let body = json!({"op": "rows", "query": query(), "limit": 7, "direction": direction});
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
async fn counts(handler: &LogsOpsHandler) -> (HashMap<u64, u64>, HashMap<String, u64>, usize) {
    let body = json!({"op": "stats", "query": query(), "timeline": {"step": 100},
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
        // Batches of two files, and of one that is over the cache's share.
        for held in [8.5, 1.5] {
            let (remote, _) = handler(&files, Some(held));
            for direction in ["backward", "forward"] {
                let expected = row_ids(&local, direction).await;
                assert_eq!(expected.len(), files.iter().map(Vec::len).sum::<usize>());
                let got = row_ids(&remote, direction).await;
                assert_eq!(got, expected, "{name}, {held}, {direction}");
            }
            let (buckets, values, _) = counts(&local).await;
            let (got_buckets, got_values, _) = counts(&remote).await;
            assert_eq!(got_buckets, buckets, "{name}, {held}");
            assert_eq!(got_values, values, "{name}, {held}");
        }
    }
}

// A call takes one batch of downloads, unless more files share its edge's
// second: those it must read to state any part exactly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stats_call_takes_one_batch_or_the_files_of_a_second() {
    let (row, _) = handler(&in_a_row(24), Some(8.5));
    assert_eq!(counts(&row.with_stats_first_files(24)).await.2, 12);
    let (second, _) = handler(&in_one_second(24), Some(8.5));
    assert_eq!(counts(&second.with_stats_first_files(1)).await.2, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_reads_more_files_than_the_cache_holds() {
    let files = in_one_second(24);
    let body = json!({"op": "search", "query": query(), "limit": 100, "timeline": {"step": 1_000},
                      "values": [{"key": "attributes.file"}]});
    let mut answers = Vec::new();
    for held in [None, Some(8.5)] {
        let (handler, _) = handler(&files, held);
        let mut got = calls(&handler, body.clone()).await;
        assert_eq!(got.len(), 1, "{held:?}");
        answers.push(got.remove(0));
    }
    assert_eq!(answers[1], answers[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_that_share_a_small_cache_all_answer() {
    let files = in_one_second(16);
    let (local, _) = handler(&files, None);
    let (remote, _) = handler(&files, Some(4.5));
    let rows = row_ids(&local, "backward").await;
    let (buckets, values, _) = counts(&local).await;
    let all = async {
        tokio::join!(
            row_ids(&remote, "backward"),
            row_ids(&remote, "backward"),
            counts(&remote),
            counts(&remote),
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
    let body = json!({"op": "rows", "query": query(), "limit": 3});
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
    let mut body = json!({"op": "rows", "query": query(), "limit": 50});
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
    let body = json!({"op": "stats", "query": query(), "timeline": {"step": 1_000}});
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
