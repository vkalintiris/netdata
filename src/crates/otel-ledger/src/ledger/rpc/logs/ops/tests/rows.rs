//! Tests of `rows` through the handler, over the generated registries of
//! the parent module: the answer's shape, the existing request as oracle,
//! the continuation under a budget, the byte budget and the cuts, an anchor
//! whose file is gone, and remote files.

use super::*;

/// The existing handler and the operations over the same registries.
fn both(tr: TenantRegistries) -> (OtelLogsHandler, LogsOpsHandler) {
    let registries = Arc::new(RwLock::new(tr));
    let chunk_cache = Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024));
    let ops = LogsOpsHandler::new(
        FileSets::new(Arc::clone(&registries), Arc::clone(&chunk_cache), 2, None),
        Duration::from_secs(24 * 3600),
    );
    (OtelLogsHandler::new(registries, chunk_cache, 2, None), ops)
}

fn id(stream: &ServiceStream, seq: u64, at: u64, rank: u32) -> String {
    sfsq::logs::RecordId {
        timestamp_ns: ((T + at) * NS) as i64,
        file: file_id(stream, seq),
        rank,
    }
    .encode()
}

fn rows_fingerprint(direction: &str) -> String {
    let query = super::super::wire::fingerprint(&json!([T, T + 100, "default", [], null]));
    super::super::wire::fingerprint(&json!([query, direction]))
}

/// `v` with what depends on this machine's pace or the files' sizes set to
/// zero: the continuation's file count and the remaining bytes.
fn paced(mut v: Value) -> Value {
    if let Some(next) = v["status"].get_mut("next") {
        next["files"] = json!(0);
    }
    v["status"]["remaining"]["bytes"] = json!(0);
    v
}

fn row(id: String, at: u64, fields: Value) -> Value {
    json!({"id": id, "t": ((T + at) * NS).to_string(), "t_source": "record",
           "resource": 0, "scope": 0, "level": null, "body": "a message", "fields": fields})
}

// A page holds the records nearest the anchor, each with its own fields;
// what they share is in the tables. A full page continues after its last
// row and covers the whole seconds above it.
#[tokio::test]
async fn rows_answers_a_page_with_shared_resources_and_scopes() {
    let handler = ops_handler(generated().0, None);
    let body = json!({"op": "rows", "query": {"after": T, "before": T + 100}, "limit": 3});
    let expected = json!({
        "rows": [
            row(id(&payments(), 3, 44, 0), 44, json!([["attributes.tail.only", "x"]])),
            row(id(&payments(), 3, 43, 0), 43, json!([["attributes.retry", "false"]])),
            row(id(&payments(), 3, 42, 0), 42, json!([])),
        ],
        "resources": [[["service.name", "payments"], ["service.namespace", "prod"]]],
        "scopes": [{"name": null, "version": null, "attributes": []}],
        "status": {
            "complete": false,
            "covered": {"after": T + 43, "before": T + 100},
            "next": {"v": 1, "op": "rows", "query": rows_fingerprint("backward"),
                     "before": T + 43, "files": 0},
            "remaining": {"files": 4, "bytes": 0},
            "settled_before": 0,
            "searched": [],
            "issues": [],
            "took_ms": 0,
        },
    });
    assert_eq!(answer(&handler, body).await.map(paced), Ok(expected));

    // An id column is read row by row in sealed files: searched.
    let body = json!({"op": "rows", "query": {"after": T, "before": T + 100, "where": [
        {"key": "trace_id", "op": "in", "values": ["0102030405060708090a0b0c0d0e0f10"]}]}});
    let v = answer(&handler, body).await.unwrap();
    assert_eq!(
        (
            &v["rows"],
            &v["status"]["searched"],
            &v["status"]["complete"]
        ),
        (&json!([]), &json!(["trace_id"]), &json!(true))
    );
}

// The existing request is the oracle: walked page by page to the end of the
// window, both give the same records (see `offline::rows_check`).
#[tokio::test]
async fn rows_walked_page_by_page_return_what_the_existing_request_returns() {
    let (old, ops) = both(generated().0);
    let case = |after: u64, before: u64, forward: bool| crate::ledger::offline::rows_check::Case {
        after: (T + after) as u32,
        before: (T + before) as u32,
        selection: None,
        forward,
        anchor_us: None,
        limit: 2,
    };
    let route = Some((
        "attributes.http.route".to_string(),
        vec!["/cart".to_string()],
    ));
    let at_us = |at: u64| Some((T + at) * 1_000_000);

    let cases: HashMap<&str, (crate::ledger::offline::rows_check::Case, usize)> = HashMap::from([
        ("the window, backward", (case(0, 100, false), 28)),
        ("the window, forward", (case(0, 100, true), 28)),
        (
            "a route, backward",
            (
                crate::ledger::offline::rows_check::Case {
                    selection: route.clone(),
                    ..case(0, 100, false)
                },
                15,
            ),
        ),
        (
            "a route, forward",
            (
                crate::ledger::offline::rows_check::Case {
                    selection: route,
                    ..case(0, 100, true)
                },
                15,
            ),
        ),
        ("a cut window, backward", (case(5, 30, false), 16)),
        ("a cut window, forward", (case(5, 30, true), 16)),
        (
            "from an instant, backward",
            (
                crate::ledger::offline::rows_check::Case {
                    anchor_us: at_us(25),
                    ..case(0, 100, false)
                },
                17,
            ),
        ),
        (
            "from an instant, forward",
            (
                crate::ledger::offline::rows_check::Case {
                    anchor_us: at_us(5),
                    ..case(0, 100, true)
                },
                21,
            ),
        ),
    ]);
    for (name, (case, records)) in cases {
        let outcome = crate::ledger::offline::rows_check::check(&old, &ops, &case)
            .await
            .unwrap();
        assert_eq!(
            (outcome.old_rows, outcome.new_rows, outcome.difference),
            (records, records, None),
            "{name}"
        );
    }
}

/// A question walked call by call must move each call (its anchor or its
/// continuation changes) and each call must end within twice the
/// operation's budget, so a walk that stops moving fails by assertion
/// instead of hanging the run.
struct Walk {
    seen: Vec<(Option<Value>, Option<Value>)>,
}

impl Walk {
    fn new() -> Self {
        Self { seen: Vec::new() }
    }

    /// Answer `call`, checking the call's time; `place` is where it starts.
    async fn call(
        &mut self,
        handler: &LogsOpsHandler,
        call: Value,
        place: (Option<Value>, Option<Value>),
    ) -> Value {
        assert!(
            !self.seen.contains(&place),
            "the walk did not move: {place:?} asked again"
        );
        assert!(self.seen.len() < 100, "the walk did not end");
        self.seen.push(place);
        let started = std::time::Instant::now();
        let v = answer(handler, call).await.unwrap();
        assert!(
            started.elapsed() < 2 * super::super::handler::CALL_BUDGET,
            "a call passed its budget: {:?}",
            started.elapsed()
        );
        v
    }
}

/// One call's part: the covered part (from `T`), the rows' times (from `T`),
/// and `complete`.
type Part = (u64, u64, Vec<u64>, bool);

/// The parts of a question asked with `body` until complete: per call the
/// covered part (from `T`), the rows' times (from `T`), and `complete`; and
/// every row's id in order.
async fn parts(handler: &LogsOpsHandler, body: Value) -> (Vec<Part>, Vec<String>) {
    let mut parts = Vec::new();
    let mut ids = Vec::new();
    let mut anchor: Option<Value> = None;
    let mut next: Option<Value> = None;
    let mut walk = Walk::new();
    loop {
        let mut call = body.clone();
        if let Some(anchor) = &anchor {
            call["anchor"] = anchor.clone();
        }
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = walk
            .call(handler, call, (anchor.clone(), next.clone()))
            .await;
        let mut times = Vec::new();
        for row in v["rows"].as_array().unwrap() {
            let t: u64 = row["t"].as_str().unwrap().parse().unwrap();
            times.push(t / NS - T);
            ids.push(row["id"].as_str().unwrap().to_string());
            anchor = Some(json!({"id": row["id"]}));
        }
        let status = &v["status"];
        let complete = status["complete"] == true;
        parts.push((
            status["covered"]["after"].as_u64().unwrap() - T,
            status["covered"]["before"].as_u64().unwrap() - T,
            times,
            complete,
        ));
        if complete {
            assert!(status.get("next").is_none());
            return (parts, ids);
        }
        next = Some(status["next"].clone());
    }
}

// With no budget each call reads one wave of files: the parts cover the
// window in the page's direction without gap or overlap, each says what
// it covered, only the last is complete, and together they give what one
// call with a budget gives.
#[tokio::test]
async fn under_a_tiny_budget_a_question_is_answered_in_parts() {
    let cases: HashMap<&str, (&str, Vec<Part>)> = HashMap::from([
        (
            "backward",
            (
                "backward",
                vec![
                    (32, 100, vec![44, 43, 42, 41, 40], false),
                    (30, 32, vec![31, 30], false),
                    (
                        0,
                        30,
                        vec![
                            29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 9, 8, 7, 6, 5, 5, 4, 3, 2, 1, 0,
                        ],
                        true,
                    ),
                ],
            ),
        ),
        (
            "forward",
            (
                "forward",
                vec![
                    (
                        0,
                        30,
                        vec![
                            0, 1, 2, 3, 4, 5, 5, 6, 7, 8, 9, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
                        ],
                        false,
                    ),
                    (30, 40, vec![30, 31], false),
                    (40, 100, vec![40, 41, 42, 43, 44], true),
                ],
            ),
        ),
    ]);
    for (name, (direction, expected)) in cases {
        let body = json!({"op": "rows", "query": {"after": T, "before": T + 100},
                          "limit": 500, "direction": direction});
        let tiny = ops_handler(generated().0, None).with_budget(Duration::ZERO);
        let (got, ids) = parts(&tiny, body.clone()).await;
        assert_eq!(got, expected, "{name}");

        let whole = ops_handler(generated().0, None);
        let (one, whole_ids) = parts(&whole, body).await;
        assert_eq!(one.len(), 1, "{name}: one call with a budget");
        assert_eq!(ids, whole_ids, "{name}");
    }
}

// A value over 16 KiB is cut and listed with its length; a page ends at
// `max_bytes`, always with one row, whose own values are cut further when
// it alone passes the budget; the next page continues after it.
#[tokio::test]
async fn a_page_ends_at_its_byte_budget_and_cuts_long_values() {
    let mut tr = registries();
    let big = "é".repeat(10_000);
    install_sealed(
        &mut tr,
        &checkout(),
        1,
        vec![
            (1..4)
                .map(|i| rec(i, vec![("big", s(&big)), ("n", Av::IntValue(i as i64))]))
                .collect(),
        ],
    );
    let handler = ops_handler(tr, None);

    // Per page: per row its time, the length of `big` as returned, its cut.
    let pages = |max_bytes: usize| {
        let body = json!({"op": "rows", "query": {"after": T, "before": T + 100},
                          "max_bytes": max_bytes});
        let handler = &handler;
        async move {
            let mut out = Vec::new();
            let mut anchor: Option<Value> = None;
            let mut next: Option<Value> = None;
            let mut walk = Walk::new();
            loop {
                let mut call = body.clone();
                if let Some(a) = &anchor {
                    call["anchor"] = a.clone();
                }
                if let Some(n) = &next {
                    call["next"] = n.clone();
                }
                let v = walk
                    .call(handler, call, (anchor.clone(), next.clone()))
                    .await;
                let mut page = Vec::new();
                for row in v["rows"].as_array().unwrap() {
                    let t: u64 = row["t"].as_str().unwrap().parse().unwrap();
                    let mut len = 0;
                    for pair in row["fields"].as_array().unwrap() {
                        if pair[0] == "attributes.big" {
                            len = pair[1].as_str().unwrap().len();
                        }
                    }
                    page.push((t / NS - T, len, row["cut"].clone()));
                    anchor = Some(json!({"id": row["id"]}));
                }
                out.push(page);
                if v["status"]["complete"] == true {
                    return out;
                }
                next = Some(v["status"]["next"].clone());
            }
        }
    };

    let cut = json!([["attributes.big", 20_000]]);
    // 16 KiB of two-byte characters: 8,192 of them.
    let whole = vec![vec![
        (3, 16_384, cut.clone()),
        (2, 16_384, cut.clone()),
        (1, 16_384, cut.clone()),
    ]];
    assert_eq!(pages(8 * 1024 * 1024).await, whole);
    // One row per page, cut to 256 bytes: 1 KiB holds no more.
    let small = vec![
        vec![(3, 256, cut.clone())],
        vec![(2, 256, cut.clone())],
        vec![(1, 256, cut.clone())],
    ];
    assert_eq!(pages(1024).await, small);
}

// An anchor whose file no longer exists: the page continues from its time
// and identity, and says so.
#[tokio::test]
async fn an_anchor_whose_file_is_gone_continues_from_its_time() {
    let handler = ops_handler(generated().0, None);
    let gone = sfsq::logs::RecordId {
        timestamp_ns: ((T + 25) * NS + NS / 2) as i64,
        file: file_id(&cart(), 99),
        rank: 0,
    }
    .encode();
    let body = json!({"op": "rows", "query": {"after": T, "before": T + 100}, "limit": 2,
                      "anchor": {"id": gone}});
    let v = answer(&handler, body).await.unwrap();
    let mut times = Vec::new();
    for row in v["rows"].as_array().unwrap() {
        let t: u64 = row["t"].as_str().unwrap().parse().unwrap();
        times.push(t / NS - T);
    }
    assert_eq!(
        (times, &v["status"]["issues"]),
        (
            vec![25, 24],
            &json!([{"kind": "anchor_gone",
                     "detail": "the anchor's record no longer exists (its file is gone); the page continues from its place in the order"}])
        )
    );
}

// A file only in remote storage is fetched for the part that needs it.
#[tokio::test]
async fn rows_fetch_files_in_remote_storage() {
    let (tr, remote_dir) = generated();
    let handler = ops_handler(tr, Some(&remote_dir));
    let body = json!({"op": "rows", "query": {"after": T + 10, "before": T + 16}});
    let v = answer(&handler, body).await.unwrap();
    let mut times = Vec::new();
    for row in v["rows"].as_array().unwrap() {
        let t: u64 = row["t"].as_str().unwrap().parse().unwrap();
        times.push(t / NS - T);
    }
    assert_eq!(
        (times, &v["status"]["issues"], &v["status"]["complete"]),
        (vec![15, 14, 13, 12, 11, 10], &json!([]), &json!(true))
    );
}

// A backward and a forward page from one anchor partition the rows around
// it: from a time anchor with the same `inclusive`, from an id anchor with
// `inclusive` on one side. Second 5 holds two records of two files.
#[tokio::test]
async fn pages_both_ways_from_one_anchor_partition_the_rows() {
    let handler = ops_handler(generated().0, None);
    let times_of = |v: &Value| {
        let mut out = Vec::new();
        for row in v["rows"].as_array().unwrap() {
            out.push(row["id"].as_str().unwrap().to_string());
        }
        out
    };
    let page = |direction: &str, anchor: Value| {
        json!({"op": "rows", "query": {"after": T, "before": T + 100}, "limit": 500,
               "direction": direction, "anchor": anchor})
    };
    let all = times_of(
        &answer(
            &handler,
            json!({"op": "rows", "query": {"after": T, "before": T + 100},
                                 "limit": 500, "direction": "forward"}),
        )
        .await
        .unwrap(),
    );
    let five = ((T + 5) * NS).to_string();
    let cart_five = id(&cart(), 2, 5, 0);

    // Per case: the backward anchor, the forward anchor, and how many rows
    // the backward page holds.
    let cases: HashMap<&str, (Value, Value, usize)> = HashMap::from([
        (
            "a time, exclusive",
            (json!({"time": five}), json!({"time": five}), 5),
        ),
        (
            "a time, inclusive",
            (
                json!({"time": five, "inclusive": true}),
                json!({"time": five, "inclusive": true}),
                7,
            ),
        ),
        (
            "an id, inclusive forward",
            (
                json!({"id": cart_five}),
                json!({"id": cart_five, "inclusive": true}),
                all.iter().position(|i| *i == cart_five).unwrap(),
            ),
        ),
        (
            "an id, inclusive backward",
            (
                json!({"id": cart_five, "inclusive": true}),
                json!({"id": cart_five}),
                all.iter().position(|i| *i == cart_five).unwrap() + 1,
            ),
        ),
    ]);
    for (name, (back, forth, before)) in cases {
        let mut backward = times_of(&answer(&handler, page("backward", back)).await.unwrap());
        let forward = times_of(&answer(&handler, page("forward", forth)).await.unwrap());
        assert_eq!(backward.len(), before, "{name}");
        backward.reverse();
        backward.extend(forward);
        assert_eq!(backward, all, "{name}");
    }
}
