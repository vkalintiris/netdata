//! A file that changes stage between a call's `describe` and its `open`:
//! the write-ahead file sealed (and unlinked), a sealed file removed by
//! retention, a sealed file still registered but unreadable; and a
//! write-ahead file unlinked after `open`, before its tail is read.

use super::*;

/// What a change does to the registries.
type Change = fn(&mut TenantRegistries);

/// payments' write-ahead file (seq 3) sealed and unlinked.
fn seal_payments(tr: &mut TenantRegistries) {
    seal_and_unlink(tr, &payments(), 3);
}

/// cart's sealed file (seq 2) removed by retention: untracked and deleted.
fn retire_cart(tr: &mut TenantRegistries) {
    let reg = tr.get_or_create(&TenantId::from("default"));
    let path = reg.sfst.file_path(file_id(&cart(), 2));
    reg.sfst.remove(2);
    std::fs::remove_file(path).unwrap();
}

/// cart's sealed file deleted from disk while still registered.
fn break_cart(tr: &mut TenantRegistries) {
    let reg = tr.get_or_create(&TenantId::from("default"));
    std::fs::remove_file(reg.sfst.file_path(file_id(&cart(), 2))).unwrap();
}

/// The answer to `body` when `change` happens between the call's `describe`
/// and its `open`.
async fn raced(change: Change, body: Value) -> Value {
    let handler = ops_handler(generated().0, None);
    handler
        .file_sets()
        .between_describe_and_open(Box::new(change));
    answer(&handler, body).await.unwrap()
}

/// The answer to `body` when `change` happened before the call.
async fn before(change: Change, body: Value) -> Value {
    let mut tr = generated().0;
    change(&mut tr);
    answer(&ops_handler(tr, None), body).await.unwrap()
}

/// The bodies every operation is asked with.
fn bodies() -> Vec<(&'static str, Value)> {
    let window = json!({"after": T, "before": T + 100});
    vec![
        ("rows", json!({"op": "rows", "query": window, "limit": 500})),
        (
            "stats",
            json!({"op": "stats", "query": window,
                   "timeline": {"step": 10, "by": "attributes.http.route"},
                   "values": [{"key": "attributes.retry"}, {"key": "attributes.user.id"}]}),
        ),
        (
            "fields",
            json!({"op": "fields", "after": T, "before": T + 100}),
        ),
        (
            "suggest",
            json!({"op": "suggest", "after": T, "before": T + 100,
                   "key": "attributes.tail.only"}),
        ),
        (
            "suggest",
            json!({"op": "suggest", "after": T, "before": T + 100,
                   "key": "attributes.user.id"}),
        ),
    ]
}

// A write-ahead file sealed and unlinked between `describe` and `open` is
// read in its sealed form: every operation answers as if it had been sealed
// before the call, with no issue, and a record of it is found.
#[tokio::test]
async fn a_file_sealed_during_a_call_is_read_sealed() {
    for (op, body) in bodies() {
        let got = raced(seal_payments, body.clone()).await;
        assert_eq!(got, before(seal_payments, body.clone()).await, "{op}");
        assert_eq!(got["status"]["issues"], json!([]), "{op}");
    }
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 44) * NS) as i64,
        file: file_id(&payments(), 3),
        rank: 0,
    }
    .encode();
    let body = json!({"op": "record", "id": id});
    let got = raced(seal_payments, body.clone()).await;
    assert_eq!(
        got["record"]["fields"],
        json!([["attributes.tail.only", "x"]])
    );
    assert_eq!(got, before(seal_payments, body).await);
}

// A sealed file removed by retention between `describe` and `open` is as a
// file that was never there: no issue, and a record of it is gone.
#[tokio::test]
async fn a_file_removed_during_a_call_is_gone() {
    for (op, body) in bodies() {
        let got = raced(retire_cart, body.clone()).await;
        assert_eq!(got["status"]["issues"], json!([]), "{op}");
        let mut expected = before(retire_cart, body.clone()).await;
        // The call described the file, so its part of the window counted
        // it among the files still to read; the answers agree otherwise.
        if op == "rows" || op == "fields" {
            expected["status"]["remaining"] = got["status"]["remaining"].clone();
        }
        assert_eq!(got, expected, "{op}");
    }
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 25) * NS) as i64,
        file: file_id(&cart(), 2),
        rank: 0,
    }
    .encode();
    let got = raced(retire_cart, json!({"op": "record", "id": id})).await;
    assert_eq!(got, json!({"gone": true}));
}

// A file still registered that cannot be read is said, by every operation
// that reads it.
#[tokio::test]
async fn a_registered_file_that_cannot_be_read_is_said() {
    for (op, body) in bodies() {
        let got = raced(break_cart, body.clone()).await;
        let issues = got["status"]["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{op}: {issues:?}");
        assert_eq!(issues[0]["kind"], "source_failed", "{op}");
        assert_eq!(issues[0]["files"], 1, "{op}");
    }
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 25) * NS) as i64,
        file: file_id(&cart(), 2),
        rank: 0,
    }
    .encode();
    let got = raced(break_cart, json!({"op": "record", "id": id})).await;
    assert_eq!(got["issues"][0]["kind"], "source_failed", "{got}");
}

// A write-ahead file unlinked after `open` still reads: its tail was opened
// by `open`, and its chunks are in memory.
#[tokio::test]
async fn a_tail_opened_by_a_call_reads_after_its_file_is_unlinked() {
    let registries = Arc::new(RwLock::new(generated().0));
    let sets = FileSets::new(
        Arc::clone(&registries),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        None,
    );
    let set = sets
        .describe(
            &TenantId::from("default"),
            T as u32..(T + 100) as u32,
            &StreamFilter::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let wal = set
        .files
        .iter()
        .position(|f| f.id == file_id(&payments(), 3))
        .unwrap();
    let opened = sets
        .open(&set, &[wal], RemotePolicy::Skip, &CancellationToken::new())
        .await
        .unwrap();
    // `tally_fields` takes its sources: each read gets a copy that shares
    // the held tail file.
    let names = |s: &sfsq::logs::FileSource| {
        let copy = sfsq::logs::FileSource {
            file: s.file.clone(),
            indexed: s
                .indexed
                .iter()
                .map(|p| sfsq::logs::IndexedPart {
                    summary: p.summary.clone(),
                    source: p.source.clone(),
                })
                .collect(),
            tail: s.tail.as_ref().map(|t| sfsq::logs::TailPart {
                path: t.path.clone(),
                range: t.range,
                file: t.file.clone(),
            }),
        };
        let tally =
            sfsq::logs::tally_fields(vec![(0, 0, copy)], &CancellationToken::new()).unwrap();
        assert_eq!(tally.failed, Vec::new());
        let mut fields = tally.fields;
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        fields
    };
    let before = names(&opened.files[0].1);

    seal_and_unlink(&mut *registries.write().await, &payments(), 3);
    let source = &opened.files[0].1;
    assert!(!source.tail.as_ref().unwrap().path.exists());
    assert_eq!(names(source), before);
    assert_eq!(
        source.tail.as_ref().unwrap().scan(true).unwrap().num_rows(),
        1
    );
}

// A file whose read failed after `open`: gone from the registries, it is
// dropped; still registered, it stays a failure.
#[tokio::test]
async fn a_failure_after_open_is_settled_by_the_registries() {
    let registries = Arc::new(RwLock::new(generated().0));
    let sets = FileSets::new(
        Arc::clone(&registries),
        Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
        2,
        None,
    );
    let set = sets
        .describe(
            &TenantId::from("default"),
            T as u32..(T + 100) as u32,
            &StreamFilter::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let index = |stream: &ServiceStream, seq| {
        set.files
            .iter()
            .position(|f| f.id == file_id(stream, seq))
            .unwrap()
    };
    let (cart_at, checkout_at) = (index(&cart(), 2), index(&checkout(), 1));
    retire_cart(&mut *registries.write().await);
    let failed = vec![
        (cart_at, "cannot open".to_string()),
        (checkout_at, "cannot read".to_string()),
    ];
    let (kept, moved) = sets
        .settle_failures(&set, failed, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(kept, vec![(checkout_at, "cannot read".to_string())]);
    assert_eq!(moved, Vec::new());
}
