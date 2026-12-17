//! Tests of `record` through the handler: every row `rows` returns, read
//! again by its id at every stage of its file, whole; records that no longer
//! exist; a body of megabytes; remote and unreadable files.

use super::*;

/// The write-ahead file of these tests, `prod/payments` at seq 7: 30
/// records over seconds 60 to 62, most in one nanosecond so that ranks
/// matter; every third one with an attribute over 16 KiB, and one with a
/// body of three megabytes.
fn frames() -> Vec<Vec<Rec>> {
    let big = "é".repeat(10_000);
    let mut frames = Vec::new();
    for f in 0..6 {
        let mut frame = Vec::new();
        for k in 0..5 {
            let n = f * 5 + k;
            let mut attributes = vec![("n", Av::IntValue(n))];
            if n % 3 == 0 {
                attributes.push(("big", s(&big)));
            }
            frame.push(Rec {
                at: 60 + (n as u64 % 3) / 2,
                ns: if n % 7 == 0 { 250 } else { 0 },
                attributes,
                body: (n == 17).then(|| "x".repeat(3 * 1024 * 1024)),
            });
        }
        frames.push(frame);
    }
    frames
}

/// A handler over `registries` whose write-ahead files have chunks of at
/// least `min_entries` records.
fn handler_over(registries: &Arc<RwLock<TenantRegistries>>, min_entries: u64) -> LogsOpsHandler {
    LogsOpsHandler::new(
        FileSets::new(
            Arc::clone(registries),
            Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024)),
            min_entries,
            None,
        ),
        Duration::from_secs(24 * 3600),
    )
}

/// One row of a `rows` page, with the resource and scope it references.
#[derive(Debug, Clone)]
struct PageRow {
    row: Value,
    resource: Value,
    scope: Value,
}

/// Every row of `[T, T + 100)`, walked backward in pages of 4 with `next`
/// alone.
async fn walk_rows(handler: &LogsOpsHandler) -> Vec<PageRow> {
    let body = json!({"op": "rows", "query": {"after": T, "before": T + 100}, "limit": 4});
    let mut out = Vec::new();
    let mut next: Option<Value> = None;
    for _ in 0..100 {
        let mut call = body.clone();
        if let Some(n) = &next {
            call["next"] = n.clone();
        }
        let v = answer(handler, call).await.unwrap();
        for row in v["rows"].as_array().unwrap() {
            out.push(PageRow {
                row: row.clone(),
                resource: v["resources"][row["resource"].as_u64().unwrap() as usize].clone(),
                scope: v["scopes"][row["scope"].as_u64().unwrap() as usize].clone(),
            });
        }
        if v["status"]["complete"] == true {
            return out;
        }
        let n = v["status"]["next"].clone();
        assert_ne!(Some(&n), next.as_ref(), "the walk did not move");
        next = Some(n);
    }
    panic!("the walk did not end");
}

/// What `record` must answer for `row` of a `rows` page, which references
/// `resource` and `scope`: the same row, every value whole, with its
/// resource and scope beside it. A value the page cut (listed in its `cut`
/// with its full length) must come back at that length, starting with what
/// the page gave, and is then taken from `record`'s answer. With the number
/// of such values.
fn expected_record(
    row: &Value,
    resource: &Value,
    scope: &Value,
    record: &Value,
) -> Result<(Value, usize), String> {
    let mut row = row.clone();
    let mut resource = resource.clone();
    let mut scope = scope.clone();
    let object = row.as_object_mut().ok_or("a row is not an object")?;
    let cuts = object.remove("cut").unwrap_or(json!([]));
    object.insert("resource".to_string(), json!(0));
    object.insert("scope".to_string(), json!(0));

    let mut long = 0;
    for cut in cuts.as_array().ok_or("`cut` is not a list")? {
        let key = cut[0].as_str().ok_or("a cut has no key")?;
        let len = cut[1].as_u64().ok_or("a cut has no length")? as usize;
        let nth = cut[2].as_u64().ok_or("a cut has no place")? as usize;
        let whole = |given: &mut Value, full: &Value| -> Result<(), String> {
            let full = full
                .as_str()
                .ok_or_else(|| format!("{key}: no whole value"))?;
            let shown = given.as_str().ok_or_else(|| format!("{key}: no value"))?;
            if full.len() != len || !full.starts_with(shown) {
                return Err(format!(
                    "{key}: the whole value ({} bytes) is not the cut one ({len} bytes)",
                    full.len()
                ));
            }
            *given = json!(full);
            Ok(())
        };
        // Where the cut value is: a member of the row, its resource or scope
        // (keys without their prefix there), or its fields.
        let (pairs, whole_pairs, name) =
            if let Some(rest) = key.strip_prefix("resource.attributes.") {
                (&mut resource, &record["resource"], rest)
            } else if let Some(rest) = key.strip_prefix("scope.attributes.") {
                (
                    &mut scope["attributes"],
                    &record["scope"]["attributes"],
                    rest,
                )
            } else if let Some(rest) = key.strip_prefix("scope.") {
                whole(&mut scope[rest], &record["scope"][rest])?;
                long += 1;
                continue;
            } else if let Some(given) = row.get_mut(key) {
                whole(given, &record["record"][key])?;
                long += 1;
                continue;
            } else {
                (&mut row["fields"], &record["record"]["fields"], key)
            };
        let pairs = pairs.as_array_mut().ok_or("no pairs to hold a cut value")?;
        let named = pairs.iter_mut().enumerate().filter(|(_, p)| p[0] == name);
        let (i, pair) = { named }
            .nth(nth)
            .ok_or_else(|| format!("{key}: no value {nth}"))?;
        whole(&mut pair[1], &whole_pairs[i][1])?;
        long += 1;
    }
    let expected = json!({"record": row, "resource": resource, "scope": scope});
    Ok((expected, long))
}

/// `record` of every row of `pages` through `handler` gives that row whole.
async fn check_records(handler: &LogsOpsHandler, pages: &[PageRow], stage: &str) {
    for page in pages {
        let body = json!({"op": "record", "id": page.row["id"]});
        let got = answer(handler, body).await.unwrap();
        let (expected, _) = expected_record(&page.row, &page.resource, &page.scope, &got).unwrap();
        assert_eq!(got, expected, "{stage}: {}", page.row["id"]);
    }
}

// Every row a page returns is read again by its id, whole, at every stage
// of its file: all in the tail, in chunks and a tail, sealed, and after the
// file moved from the stage the id was read at to the next.
#[tokio::test]
async fn record_returns_every_row_of_a_page_whole_at_every_stage() {
    records_at_every_stage(sfst::TIME_BLOCK_ROWS).await;
}

// The same with the file sealed with its timestamps framed in blocks of four
// rows, which runs of one time cross.
#[tokio::test]
async fn record_returns_every_row_of_a_sealed_file_with_framed_timestamps() {
    records_at_every_stage(4).await;
}

async fn records_at_every_stage(time_block_rows: u32) {
    let mut tr = registries();
    install_wal(&mut tr, &payments(), 7, frames());
    let registries = Arc::new(RwLock::new(tr));
    let tail = handler_over(&registries, u64::MAX);
    let chunks = handler_over(&registries, 4);

    let in_tail = walk_rows(&tail).await;
    let in_chunks = walk_rows(&chunks).await;
    assert_eq!(in_tail.len(), 30);
    let ids =
        |pages: &[PageRow]| -> Vec<Value> { pages.iter().map(|p| p.row["id"].clone()).collect() };
    assert_eq!(
        ids(&in_tail),
        ids(&in_chunks),
        "the identities do not depend on the stage"
    );
    let mut cut_rows = 0;
    for page in &in_tail {
        cut_rows += usize::from(page.row.get("cut").is_some());
    }
    assert_eq!(cut_rows, 11, "the long values are cut by `rows`");

    check_records(&tail, &in_tail, "tail").await;
    check_records(&chunks, &in_chunks, "chunks").await;
    check_records(&chunks, &in_tail, "tail, then chunks").await;
    check_records(&tail, &in_chunks, "chunks, then tail").await;

    let mut sealing = registries.write().await;
    sfst::with_time_block_rows(time_block_rows, || {
        seal_installed(&mut sealing, &payments(), 7)
    });
    drop(sealing);
    let sealed = walk_rows(&tail).await;
    assert_eq!(ids(&sealed), ids(&in_tail));
    check_records(&tail, &sealed, "sealed").await;
    check_records(&tail, &in_chunks, "chunks, then sealed").await;
    check_records(&chunks, &in_tail, "tail, then sealed").await;

    // The body of three megabytes comes back whole.
    let long = in_tail
        .iter()
        .find(|p| p.row["cut"].to_string().contains("\"body\""))
        .unwrap();
    let got = answer(&tail, json!({"op": "record", "id": long.row["id"]}))
        .await
        .unwrap();
    assert_eq!(
        got["record"]["body"].as_str().unwrap().len(),
        3 * 1024 * 1024
    );
}

// A record whose file is gone (retention), a rank or a time its file has no
// row for, and a file the registries never held: `gone`.
#[tokio::test]
async fn a_record_that_no_longer_exists_is_gone() {
    let (tr, _) = generated();
    let registries = Arc::new(RwLock::new(tr));
    let handler = handler_over(&registries, 2);
    let id = |stream: &ServiceStream, seq: u64, at: u64, rank: u32| {
        sfsq::logs::RecordId {
            timestamp_ns: ((T + at) * NS) as i64,
            file: file_id(stream, seq),
            rank,
        }
        .encode()
    };
    let found = |v: &Value| v.get("record").is_some();

    let cases: HashMap<&str, (String, bool)> = HashMap::from([
        ("a sealed record", (id(&cart(), 2, 25, 0), true)),
        (
            "a record of a write-ahead file",
            (id(&payments(), 3, 44, 0), true),
        ),
        (
            "a rank past the rows of its time",
            (id(&cart(), 2, 25, 1), false),
        ),
        (
            "a time with no row in its file",
            (id(&cart(), 2, 15, 0), false),
        ),
        ("a time outside its file", (id(&cart(), 2, 90, 0), false)),
        ("a file never held", (id(&cart(), 99, 25, 0), false)),
        (
            "another instance's file",
            (
                sfsq::logs::RecordId {
                    timestamp_ns: ((T + 25) * NS) as i64,
                    file: FileId::new(
                        Identity::new(
                            MachineId::new(Uuid::from_u128(0x11)).unwrap(),
                            InstanceId::new(Uuid::from_u128(0x33)).unwrap(),
                        ),
                        0,
                        2,
                        cart().ns_hash(),
                    ),
                    rank: 0,
                }
                .encode(),
                false,
            ),
        ),
    ]);
    for (name, (id, exists)) in &cases {
        let got = answer(&handler, json!({"op": "record", "id": id}))
            .await
            .unwrap();
        match exists {
            true => assert!(found(&got), "{name}: {got}"),
            false => assert_eq!(got, json!({"gone": true}), "{name}"),
        }
    }

    // Retention removes the file after its records were read.
    registries
        .write()
        .await
        .get_or_create(&TenantId::from("default"))
        .sfst
        .remove(2);
    let got = answer(
        &handler,
        json!({"op": "record", "id": id(&cart(), 2, 25, 0)}),
    )
    .await
    .unwrap();
    assert_eq!(got, json!({"gone": true}));
}

// The answer whole, compared as JSON: a record of a sealed file with its
// resource and scope.
#[tokio::test]
async fn record_answers_the_row_with_its_resource_and_scope() {
    let handler = ops_handler(generated().0, None);
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 7) * NS) as i64,
        file: file_id(&checkout(), 1),
        rank: 0,
    }
    .encode();
    let got = answer(&handler, json!({"op": "record", "id": id})).await;
    let expected = json!({
        "record": {"id": id, "t": ((T + 7) * NS).to_string(), "t_source": "record",
                   "resource": 0, "scope": 0, "level": null, "body": "a message",
                   "fields": [["attributes.http.route", "/cart"], ["attributes.code", "500"]]},
        "resource": [["service.name", "checkout"], ["service.namespace", "prod"]],
        "scope": {"name": null, "version": null, "attributes": []},
    });
    assert_eq!(got, Ok(expected));
}

// A file only in remote storage is fetched; one whose download fails, or a
// sealed file that cannot be read, is said with its issue, not `gone`.
#[tokio::test]
async fn record_fetches_remote_files_and_says_when_a_file_cannot_be_read() {
    let (tr, remote_dir) = generated();
    let sealed_path = tr
        .tenants
        .get(&TenantId::from("default"))
        .unwrap()
        .sfst
        .file_path(file_id(&checkout(), 1));
    let handler = ops_handler(tr, Some(&remote_dir));
    let archived = sfsq::logs::RecordId {
        timestamp_ns: ((T + 12) * NS) as i64,
        file: file_id(&archive(), 5),
        rank: 0,
    }
    .encode();
    let got = answer(&handler, json!({"op": "record", "id": archived}))
        .await
        .unwrap();
    assert_eq!(got["record"]["fields"], json!([["attributes.old", "y"]]));
    assert_eq!(
        got["resource"],
        json!([["service.name", "archive"], ["service.namespace", "prod"]])
    );

    std::fs::remove_dir_all(remote_dir.join("v2")).unwrap();
    // The catalog lists the file; the remote store no longer holds it.
    let fresh = ops_handler(generated().0, Some(&remote_dir));
    let got = answer(&fresh, json!({"op": "record", "id": archived}))
        .await
        .unwrap();
    assert_eq!(
        got,
        json!({"issues": [{"kind": "remote_unavailable", "files": 1,
                           "detail": "the download failed"}]})
    );

    std::fs::remove_file(&sealed_path).unwrap();
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 7) * NS) as i64,
        file: file_id(&checkout(), 1),
        rank: 0,
    }
    .encode();
    let got = answer(&handler, json!({"op": "record", "id": id}))
        .await
        .unwrap();
    assert_eq!(got["issues"][0]["kind"], "source_failed", "{got}");
    assert_eq!(got["issues"][0]["files"], 1);
}

// A record whose answer would pass the link is answered in the operation's
// own terms: every value cut at the longest length that fits the answer's
// budget, and marked as `rows` marks its cuts; or, when its keys alone pass
// the budget, a `too_large` issue with its size.
#[tokio::test]
async fn a_record_too_large_to_answer_whole_is_cut_or_said() {
    use super::super::wire::RECORD_MAX_BYTES;

    const MB20: usize = 20 * 1024 * 1024;
    // Two values in one record: a write-ahead frame holds at most 32 MiB.
    const MB12: usize = 12 * 1024 * 1024;
    let id = sfsq::logs::RecordId {
        timestamp_ns: ((T + 60) * NS) as i64,
        file: file_id(&payments(), 7),
        rank: 0,
    }
    .encode();
    let head = |cut: Value| {
        json!({"id": id, "t": ((T + 60) * NS).to_string(), "t_source": "record",
               "resource": 0, "scope": 0, "level": null, "cut": cut})
    };
    let resource = json!([["service.name", "payments"], ["service.namespace", "prod"]]);
    let scope = json!({"name": null, "version": null, "attributes": []});
    /// What a case answers.
    enum Expected {
        /// The record with these values of this length cut, all at the
        /// length that makes the answer take exactly the budget (every byte
        /// is one in JSON).
        Cut(Vec<&'static str>, usize),
        /// The `too_large` issue.
        TooLarge,
    }
    let fitted = |cut_keys: &[&str], len: usize| {
        let build = |n: usize| {
            let mut cut = Vec::new();
            for key in cut_keys {
                cut.push(json!([key, len, 0]));
            }
            let mut record = head(json!(cut));
            record["body"] = json!("x".repeat(n));
            let mut fields = vec![json!(["attributes.n", "1"])];
            if cut_keys.contains(&"attributes.big") {
                fields.push(json!(["attributes.big", "y".repeat(n)]));
            }
            record["fields"] = json!(fields);
            json!({"record": record, "resource": resource, "scope": scope})
        };
        let empty = serde_json::to_vec(&build(0)).unwrap().len();
        build((RECORD_MAX_BYTES - empty) / cut_keys.len())
    };
    let too_large = |got: &Value| {
        let bytes = got["issues"][0]["bytes"].as_u64().unwrap_or(0);
        assert!(bytes > RECORD_MAX_BYTES as u64, "{bytes}");
        json!({"issues": [{"kind": "too_large", "bytes": bytes,
            "detail": format!("the record takes {bytes} bytes as JSON, more than the \
                {RECORD_MAX_BYTES} an answer may take even with every value cut")}]})
    };
    let mut long_keys = Vec::new();
    for i in 0..100 {
        let key: &'static str =
            Box::leak(format!("k{i:03}{}", "k".repeat(90_000)).into_boxed_str());
        long_keys.push((key, s("v")));
    }
    let cases: HashMap<&str, (Rec, Expected)> = HashMap::from([
        (
            "a body of 20 MB",
            (
                Rec {
                    at: 60,
                    ns: 0,
                    attributes: vec![("n", Av::IntValue(1))],
                    body: Some("x".repeat(MB20)),
                },
                Expected::Cut(vec!["body"], MB20),
            ),
        ),
        (
            "two values of 12 MB, cut at one length",
            (
                Rec {
                    at: 60,
                    ns: 0,
                    attributes: vec![("n", Av::IntValue(1)), ("big", s(&"y".repeat(MB12)))],
                    body: Some("x".repeat(MB12)),
                },
                Expected::Cut(vec!["body", "attributes.big"], MB12),
            ),
        ),
        (
            "keys that alone pass the budget",
            (
                Rec {
                    at: 60,
                    ns: 0,
                    attributes: long_keys,
                    body: None,
                },
                Expected::TooLarge,
            ),
        ),
    ]);
    for (name, (record, expected)) in cases {
        let mut tr = registries();
        install_wal(&mut tr, &payments(), 7, vec![vec![record]]);
        let registries = Arc::new(RwLock::new(tr));
        let handler = handler_over(&registries, u64::MAX);
        let got = answer(&handler, json!({"op": "record", "id": id}))
            .await
            .unwrap();
        let bytes = serde_json::to_vec(&got).unwrap().len();
        assert!(bytes <= RECORD_MAX_BYTES, "{name}: {bytes} bytes");
        // A failure prints sizes, not megabytes of values.
        let expected = match expected {
            Expected::Cut(keys, len) => fitted(&keys, len),
            Expected::TooLarge => too_large(&got),
        };
        assert!(
            got == expected,
            "{name}: the answer differs ({bytes} bytes)"
        );
    }
}
