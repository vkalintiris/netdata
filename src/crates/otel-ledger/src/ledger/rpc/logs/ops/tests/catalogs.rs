//! Tests of the operations over catalogs that only the remote store has, and
//! over a remote whose catalogs are not known yet.

use super::*;
use crate::test_helpers::{local_catalogs, remote_with_catalogs, wipe_catalogs};

/// Six files of ten records each in the store, one after another in time, each
/// in a catalog of its own; with `wiped`, only the store has the catalogs too.
fn six(wiped: bool) -> (LogsOpsHandler, Arc<RwLock<TenantRegistries>>) {
    let mut tr = registries();
    let dir = tempfile::tempdir().unwrap().keep();
    for f in 0..6u64 {
        let records = (0..10).map(|i| rec(f * 20 + i, vec![("file", s(&format!("f{f}")))]));
        install_remote(&mut tr, &dir, &archive(), f + 1, vec![records.collect()]);
    }
    if wiped {
        wipe_catalogs(&mut tr, &dir, "logs");
    }
    over_store(tr, &dir)
}

/// The operations over `tr` and the store in `dir`, with its catalogs.
fn over_store(tr: TenantRegistries, dir: &Path) -> (LogsOpsHandler, Arc<RwLock<TenantRegistries>>) {
    let registries = Arc::new(RwLock::new(tr));
    let cache =
        file_cache::FileCache::open(tempfile::tempdir().unwrap().keep(), 64 * 1024 * 1024).unwrap();
    let machine = identity().machine_id;
    let remote = remote_with_catalogs(dir, cache, &registries, "logs", machine);
    let sets = FileSets::new(
        Arc::clone(&registries),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        Some(remote),
    );
    let handler = LogsOpsHandler::new(sets, Duration::from_secs(24 * 3600));
    (handler, registries)
}

/// One question of each operation over the seconds of files 2 and 3.
fn questions() -> Vec<Value> {
    let window = json!({"after": T + 20, "before": T + 50});
    vec![
        json!({"op": "rows", "query": window, "limit": 100}),
        json!({"op": "stats", "query": window, "timeline": {"step": 10},
               "values": [{"key": "attributes.file"}]}),
        json!({"op": "search", "query": window, "limit": 5, "timeline": {"step": 10}}),
        json!({"op": "fields", "after": T + 20, "before": T + 50}),
        json!({"op": "suggest", "after": T + 20, "before": T + 50, "key": "attributes.file",
               "term": "f"}),
    ]
}

/// The answer to `body`, without how many files each `next` proposes: that
/// follows the time the call took.
async fn answer_untimed(handler: &LogsOpsHandler, body: &Value) -> Value {
    let mut got = answer(handler, body.clone()).await.unwrap();
    for next in ["/status/next", "/then/rows", "/then/stats"] {
        if let Some(files) = got.pointer_mut(&format!("{next}/files")) {
            *files = json!(0);
        }
    }
    got
}

/// Also `fields` and `suggest`, which download no index file, get the catalogs
/// of their window: what they leave out is then a number of files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_wipe_the_answers_are_the_same_and_only_the_windows_catalogs_come() {
    for body in questions() {
        let (local, _) = six(false);
        let (wiped, registries) = six(true);
        assert_eq!(local_catalogs(&registries, "default").await, 0);
        let expected = answer_untimed(&local, &body).await;
        let got = answer_untimed(&wiped, &body).await;
        assert_eq!(got, expected, "{body}");
        assert_eq!(local_catalogs(&registries, "default").await, 2, "{body}");
        let op = body["op"].as_str().unwrap();
        let issues = match op {
            "fields" | "suggest" => json!([{"kind": "remote_unavailable", "files": 2,
                "detail": "files in remote storage are not fetched for this operation \
                           (and 1 more)"}]),
            _ => json!([]),
        };
        assert_eq!(got["status"]["issues"], issues, "{op}");
    }

    // A record, found by its second alone.
    let (local, _) = six(false);
    let list = answer(&local, questions()[0].clone()).await.unwrap();
    let body = json!({"op": "record", "id": list["rows"][0]["id"]});
    let (wiped, registries) = six(true);
    let expected = answer(&local, body.clone()).await.unwrap();
    assert!(expected["record"].is_object(), "{expected}");
    assert_eq!(answer(&wiped, body).await.unwrap(), expected);
    assert_eq!(local_catalogs(&registries, "default").await, 1);
}

/// The first call over a window can wait for its catalogs longer than the
/// deadline of `suggest`, which is for the reading of files.
#[tokio::test]
async fn the_wait_for_catalogs_does_not_use_up_the_deadline_of_suggest() {
    let mut tr = registries();
    let dir = tempfile::tempdir().unwrap().keep();
    install_sealed(
        &mut tr,
        &cart(),
        1,
        vec![vec![rec(1, vec![("n", s("local"))])]],
    );
    install_remote(&mut tr, &dir, &archive(), 2, vec![vec![rec(2, vec![])]]);
    wipe_catalogs(&mut tr, &dir, "logs");
    let (handler, registries) = over_store(tr, &dir);
    // The download waits for the lock.
    let held = registries.clone().read_owned().await;
    let body = json!({"op": "suggest", "after": T, "before": T + 10, "key": "attributes.n",
                      "term": ""});
    let (got, ()) = tokio::join!(answer(&handler, body), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        drop(held);
    });
    assert_eq!(got.unwrap()["values"], json!(["local"]));
}

fn not_known() -> Value {
    json!({"kind": "remote_unavailable", "files": 0,
           "detail": "the list of the files in remote storage is not known yet"})
}

/// A local file, and a remote whose catalogs are not known yet.
fn before_the_list() -> (LogsOpsHandler, Arc<RwLock<TenantRegistries>>) {
    let mut tr = registries();
    let records = (0..100)
        .map(|i| rec(i, vec![("file", s("local"))]))
        .collect();
    install_sealed(&mut tr, &cart(), 1, vec![records]);
    tr.set_remote_catalogs_listed(false);
    over_store(tr, &tempfile::tempdir().unwrap().keep())
}

fn record_of(seq: u64) -> Value {
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 30) * NS) as i64,
        file: file_id(&cart(), seq),
        rank: 0,
    };
    json!(id.encode())
}

/// Until the remote's catalogs are known, every answer gives the local data
/// and says that it may miss remote data; a record or an anchor that is not
/// local is not taken for one that no longer exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn before_the_remotes_catalogs_are_known_every_answer_says_so() {
    let (handler, registries) = before_the_list();
    let mut bodies = questions();
    bodies.push(
        json!({"op": "rows", "query": {"after": T, "before": T + 100}, "limit": 100,
                       "anchor": {"id": record_of(9)}}),
    );
    // An unknown tenant's files can all be on the remote.
    bodies.push(
        json!({"op": "rows", "query": {"after": T, "before": T + 1, "tenant": "other"},
                       "limit": 5}),
    );
    for body in &bodies {
        let got = answer(&handler, body.clone()).await.unwrap();
        assert_eq!(got["status"]["issues"], json!([not_known()]), "{body}");
    }
    let rows = answer(&handler, bodies[0].clone()).await.unwrap();
    assert_eq!(rows["rows"].as_array().unwrap().len(), 30, "the local ones");
    let record = |seq| json!({"op": "record", "id": record_of(seq)});
    let got = answer(&handler, record(9)).await.unwrap();
    assert_eq!(got, json!({"issues": [not_known()]}));
    let got = answer(&handler, record(1)).await.unwrap();
    assert!(got["record"].is_object(), "{got}");

    registries.write().await.set_remote_catalogs_listed(true);
    let got = answer(&handler, bodies[0].clone()).await.unwrap();
    assert_eq!(got["status"]["issues"], json!([]));
    assert_eq!(
        answer(&handler, record(9)).await.unwrap(),
        json!({"gone": true})
    );
}

/// A local file that leaves during the call may be on the remote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_leaves_before_the_catalogs_are_known_is_named() {
    for op in ["rows", "record"] {
        let (handler, _) = before_the_list();
        handler
            .file_sets()
            .between_describe_and_open(Box::new(|tr| {
                let reg = tr.get_or_create(&TenantId::from("default"));
                let path = reg.sfst.file_path(file_id(&cart(), 1));
                reg.sfst.remove(1);
                std::fs::remove_file(path).unwrap();
            }));
        let body = match op {
            "rows" => json!({"op": op, "query": {"after": T, "before": T + 100}, "limit": 5}),
            _ => json!({"op": op, "id": record_of(1)}),
        };
        let got = answer(&handler, body).await.unwrap();
        let left = json!({"kind": "remote_unavailable", "files": 1,
            "detail": "no longer local, and the list of the files in remote storage is not \
                       known yet"});
        match op {
            "rows" => assert_eq!(got["status"]["issues"], json!([not_known(), left])),
            _ => assert_eq!(got, json!({"issues": [left]})),
        }
    }
}
