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

pub(super) fn id(stream: &ServiceStream, seq: u64, at: u64, rank: u32) -> String {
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

/// `v` with what depends on this machine's pace set to zero: the
/// continuation's file count.
fn paced(mut v: Value) -> Value {
    if let Some(next) = v["status"].get_mut("next") {
        next["files"] = json!(0);
    }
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
                     "at": id(&payments(), 3, 42, 0), "before": T + 43, "files": 0},
            "remaining": {"files": 4},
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
// window, both give the same records (see `rows_check`, which
// continues with the answer's `next` alone).
#[tokio::test]
async fn rows_walked_page_by_page_return_what_the_existing_request_returns() {
    let (old, ops) = both(generated().0);
    let case = |after: u64, before: u64, forward: bool| rows_check::Case {
        after: (T + after) as u32,
        before: (T + before) as u32,
        selection: None,
        forward,
        anchor_us: None,
        limit: 2,
        max_rows: None,
    };
    let route = Some((
        "attributes.http.route".to_string(),
        vec!["/cart".to_string()],
    ));
    let at_us = |at: u64| Some((T + at) * 1_000_000);

    let cases: HashMap<&str, (rows_check::Case, usize)> = HashMap::from([
        ("the window, backward", (case(0, 100, false), 28)),
        ("the window, forward", (case(0, 100, true), 28)),
        (
            "a route, backward",
            (
                rows_check::Case {
                    selection: route.clone(),
                    ..case(0, 100, false)
                },
                15,
            ),
        ),
        (
            "a route, forward",
            (
                rows_check::Case {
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
                rows_check::Case {
                    anchor_us: at_us(25),
                    ..case(0, 100, false)
                },
                17,
            ),
        ),
        (
            "from an instant, forward",
            (
                rows_check::Case {
                    anchor_us: at_us(5),
                    ..case(0, 100, true)
                },
                21,
            ),
        ),
    ]);
    for (name, (case, records)) in cases {
        let outcome = rows_check::check(&old, &ops, &case).await.unwrap();
        assert_eq!(
            (outcome.old_rows, outcome.new_rows, outcome.difference),
            (records, records, None),
            "{name}"
        );
    }

    // Walks stopped at a number of records compare the instants both read
    // whole: the existing request's pages hold more than `rows`' pages of two.
    for forward in [false, true] {
        let case = rows_check::Case {
            max_rows: Some(9),
            ..case(0, 100, forward)
        };
        let outcome = rows_check::check(&old, &ops, &case).await.unwrap();
        assert_eq!(
            (outcome.old_rows, outcome.new_rows, outcome.difference),
            (28, 10, None),
            "forward: {forward}"
        );
        assert!(
            outcome.compared > 0 && outcome.compared < 10,
            "forward: {forward}: {}",
            outcome.compared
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
///
/// With `by_anchor` each call also carries the last row's id as its anchor;
/// without, the answer's `next` alone continues.
async fn parts(handler: &LogsOpsHandler, body: Value, by_anchor: bool) -> (Vec<Part>, Vec<String>) {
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
            if by_anchor {
                anchor = Some(json!({"id": row["id"]}));
            }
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
        let whole = ops_handler(generated().0, None);
        let (one, whole_ids) = parts(&whole, body.clone(), false).await;
        assert_eq!(one.len(), 1, "{name}: one call with a budget");
        for by_anchor in [false, true] {
            let tiny = ops_handler(generated().0, None).with_budget(Duration::ZERO);
            let (got, ids) = parts(&tiny, body.clone(), by_anchor).await;
            assert_eq!(got, expected, "{name}, by anchor: {by_anchor}");
            assert_eq!(ids, whole_ids, "{name}, by anchor: {by_anchor}");
        }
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
            // The answer's `next` alone continues.
            let mut out = Vec::new();
            let anchor: Option<Value> = None;
            let mut next: Option<Value> = None;
            let mut walk = Walk::new();
            loop {
                let mut call = body.clone();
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
                }
                out.push(page);
                if v["status"]["complete"] == true {
                    return out;
                }
                next = Some(v["status"]["next"].clone());
            }
        }
    };

    let cut = json!([["attributes.big", 20_000, 0]]);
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

/// Three files (two sealed, one write-ahead with chunks and a tail) whose
/// records crowd one nanosecond (second 50) and one second (51, at
/// nanoseconds that repeat across the files).
pub(super) fn crowded() -> TenantRegistries {
    let mut tr = registries();
    let records = |file: i64| -> Vec<Rec> {
        let mut out = Vec::new();
        for k in 0..12 {
            out.push(rec(50, vec![("n", Av::IntValue(file * 100 + k))]));
            out.push(Rec {
                at: 51,
                ns: (k as u64 % 4) * 250_000_000,
                attributes: vec![("n", Av::IntValue(file * 100 + 50 + k))],
                body: None,
            });
        }
        out
    };
    install_sealed(&mut tr, &checkout(), 1, vec![records(1)]);
    install_sealed(&mut tr, &cart(), 2, vec![records(2)]);
    let mut frames = Vec::new();
    for chunk in records(3).chunks(5) {
        let mut frame = Vec::new();
        for r in chunk {
            frame.push(Rec {
                at: r.at,
                ns: r.ns,
                attributes: vec![("n", r.attributes[0].1.clone())],
                body: None,
            });
        }
        frames.push(frame);
    }
    install_wal(&mut tr, &payments(), 3, frames);
    tr
}

// Pages of two over records crowding one nanosecond and one second across
// three files, continued with `next` alone: the same records as the
// existing request, both ways.
#[tokio::test]
async fn next_alone_continues_through_a_crowded_second() {
    let (old, ops) = both(crowded());
    for forward in [false, true] {
        let case = rows_check::Case {
            after: T as u32,
            before: (T + 100) as u32,
            selection: None,
            forward,
            anchor_us: None,
            limit: 2,
            max_rows: None,
        };
        let outcome = rows_check::check(&old, &ops, &case).await.unwrap();
        assert_eq!(
            (outcome.old_rows, outcome.new_rows, outcome.difference),
            (72, 72, None),
            "forward: {forward}"
        );
    }
}

// More files than a wave reads hold the oldest and the newest second: with
// no budget every call still reads the files of its leading second, covers
// at least one more second, and the parts give what one call gives
// (decision Q-D27).
#[tokio::test]
async fn with_no_budget_a_crowded_second_is_read_whole_by_one_call() {
    let files = sfsq::logs::worker_threads() * 2 + 1;
    let mut tr = registries();
    for k in 0..files {
        let records = vec![
            rec(10, vec![]),
            rec(20 + (k as u64 % 15), vec![]),
            rec(50, vec![]),
        ];
        install_sealed(&mut tr, &checkout(), k as u64 + 1, vec![records]);
    }
    let registries = Arc::new(RwLock::new(tr));
    let handler = || {
        let chunk_cache = Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024));
        LogsOpsHandler::new(
            FileSets::new(Arc::clone(&registries), chunk_cache, 2, None),
            Duration::from_secs(24 * 3600),
        )
    };
    let whole = handler();
    let tiny = handler().with_budget(Duration::ZERO);
    for direction in ["backward", "forward"] {
        let body = json!({"op": "rows", "query": {"after": T, "before": T + 100},
                          "limit": 500, "direction": direction});
        let (one, whole_ids) = parts(&whole, body.clone(), false).await;
        assert_eq!(one.len(), 1, "{direction}: one call with a budget");
        let (got, ids) = parts(&tiny, body, false).await;
        // Per call the seconds it covered: each holds one more, and
        // together they are the window, without gap or overlap.
        let mut spans = Vec::new();
        for (after, before, _, _) in &got {
            assert!(after < before, "{direction}: a call covered nothing");
            spans.push((*after, *before));
        }
        if direction == "backward" {
            spans.reverse();
        }
        let mut at = 0;
        for (after, before) in spans {
            assert_eq!(after, at, "{direction}: the parts leave a gap");
            at = before;
        }
        assert_eq!((at, ids), (100, whole_ids), "{direction}");
    }
}

// `at` is checked like an anchor's id: a malformed one, one outside the
// window, and one in a continuation of another operation are refused.
#[tokio::test]
async fn a_continuation_with_a_bad_at_is_refused() {
    let handler = ops_handler(registries(), None);
    let next = |at: Value| {
        json!({"v": 1, "op": "rows", "query": rows_fingerprint("backward"), "at": at,
               "before": T + 50, "files": 4})
    };
    let rows = |at: Value| json!({"op": "rows", "query": {"after": T, "before": T + 100}, "next": next(at)});
    let fields_fingerprint = super::super::wire::fingerprint(&json!([T, T + 100, "default", []]));
    let cases: HashMap<&str, (Value, &str)> = HashMap::from([
        (
            "not an identity",
            (rows(json!("nope")), "`at` is not the identity of a record"),
        ),
        (
            "outside the window",
            (
                rows(json!(id(&checkout(), 1, 200, 0))),
                "`at` is outside the window of the query",
            ),
        ),
        (
            "another operation",
            (
                json!({"op": "fields", "after": T, "before": T + 100,
                       "next": {"v": 1, "op": "fields", "query": fields_fingerprint,
                                "at": id(&checkout(), 1, 5, 0), "before": T + 50, "files": 4}}),
                "`at` continues a page of rows only",
            ),
        ),
    ]);
    for (name, (body, message)) in cases {
        assert_eq!(
            answer(&handler, body).await,
            Err(refusal("invalid_next", "/next/at", message)),
            "{name}"
        );
    }
    let accepted = rows(json!(id(&checkout(), 1, 5, 0)));
    assert!(answer(&handler, accepted).await.is_ok());
}

/// Flip the first byte of every stream batch (`SB{i}`) of the sealed file of
/// `stream` at `seq`, so that reading its rows fails their checksums.
fn damage_rows(tr: &mut TenantRegistries, stream: &ServiceStream, seq: u64) {
    let reg = tr.get_or_create(&TenantId::from("default"));
    let path = reg.sfst.file_path(file_id(stream, seq));
    let mut bytes = std::fs::read(&path).unwrap();
    let num_chunks = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let mut offsets = Vec::new();
    let toc =
        chunk_file::Toc::parse(&bytes, chunk_file::container::HEADER_SIZE, num_chunks).unwrap();
    for chunk in toc.iter() {
        if chunk.id[..2] == *b"SB" {
            offsets.push(chunk.offset as usize);
        }
    }
    assert!(!offsets.is_empty());
    for offset in offsets {
        bytes[offset] ^= 0xff;
    }
    std::fs::write(&path, bytes).unwrap();
}

// A sealed file whose rows cannot be read leaves the pages that would hold
// its rows: each such page names it in `source_failed`, the pages hold the
// other files' rows in order, and `next` alone walks past it to the end,
// both ways.
#[tokio::test]
async fn a_file_whose_rows_cannot_be_read_leaves_the_pages() {
    let whole = ops_handler(crowded(), None);
    let mut tr = crowded();
    damage_rows(&mut tr, &cart(), 2);
    let damaged = ops_handler(tr, None);
    let stem = file_id(&cart(), 2).to_stem();
    for direction in ["backward", "forward"] {
        let body = json!({"op": "rows", "query": {"after": T, "before": T + 100},
                          "limit": 5, "direction": direction});
        let (_, all) = parts(&whole, body.clone(), false).await;
        let mut readable = Vec::new();
        for id in all {
            if sfsq::logs::RecordId::decode(&id).unwrap().file != file_id(&cart(), 2) {
                readable.push(id);
            }
        }

        let mut ids = Vec::new();
        let mut issues = Vec::new();
        let mut next: Option<Value> = None;
        let mut walk = Walk::new();
        loop {
            let mut call = body.clone();
            if let Some(next) = &next {
                call["next"] = next.clone();
            }
            let v = walk.call(&damaged, call, (None, next.clone())).await;
            for row in v["rows"].as_array().unwrap() {
                ids.push(row["id"].as_str().unwrap().to_string());
            }
            for issue in v["status"]["issues"].as_array().unwrap() {
                let detail = issue["detail"].as_str().unwrap();
                issues.push((
                    issue["kind"].as_str().unwrap().to_string(),
                    issue["files"].as_u64().unwrap(),
                    detail.contains(&stem) && detail.contains("cannot read its rows"),
                ));
            }
            if v["status"]["complete"] == true {
                break;
            }
            next = Some(v["status"]["next"].clone());
        }
        assert_eq!(ids, readable, "{direction}");
        assert!(!issues.is_empty(), "{direction}: the file was named");
        for issue in issues {
            assert_eq!(issue, ("source_failed".to_string(), 1, true), "{direction}");
        }
    }
}

fn log_row(resource: Vec<(String, String)>, fields: Vec<(String, String)>) -> sfsq::logs::LogRow {
    sfsq::logs::LogRow {
        id: sfsq::logs::RecordId {
            timestamp_ns: (T * NS) as i64,
            file: file_id(&checkout(), 1),
            rank: 0,
        },
        time_source: sfsq::logs::TimeSource::Record,
        observed_ns: None,
        trace_id: None,
        span_id: None,
        flags: None,
        level: None,
        resource,
        scope: sfsq::logs::RowScope::default(),
        severity_text: None,
        severity_number: None,
        event_name: None,
        body: None,
        fields,
    }
}

// The page's bytes hold whatever its first row is: a resource of many long
// values is cut with the row's own; a row whose keys alone pass them comes
// without its pairs, and the page says so. The next rows wait for their page.
#[test]
fn a_first_row_never_passes_the_page_bytes() {
    let max_bytes = 2 * 1024 * 1024;
    let pairs = |key: usize, value: usize| {
        let mut out = Vec::new();
        for i in 0..250 {
            out.push((format!("{i:0key$}"), "\u{1}".repeat(value)));
        }
        out
    };
    let after = log_row(Vec::new(), Vec::new());
    for (name, key, value, whole) in [
        ("a wide resource", 4, 16 * 1024, true),
        ("keys alone", 20_000, 1, false),
    ] {
        let row = log_row(pairs(key, value), vec![("attributes.a".into(), "1".into())]);
        let built = super::super::rows::build(&[row, after.clone()], max_bytes);
        let bytes = serde_json::to_vec(&(&built.rows, &built.resources, &built.scopes))
            .unwrap()
            .len();
        assert!(bytes <= max_bytes, "{name}: {bytes}");
        assert_eq!(built.rows.len(), 1, "{name}");
        assert_eq!(built.too_large.is_none(), whole, "{name}");
        assert_eq!(built.resources[0].len(), if whole { 250 } else { 0 });
        assert_eq!(built.rows[0].cut.len(), if whole { 250 } else { 0 });
        // What the page leaves is used.
        assert_eq!(bytes > max_bytes - 4096, whole, "{name}: {bytes}");
    }
}

// Of several values of one key, the cut says which it cut.
#[test]
fn a_cut_names_the_value_it_cut() {
    let long = "x".repeat(20_000);
    let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
    let row = log_row(
        vec![pair("a", &long)],
        vec![
            pair("attributes.tags", "short"),
            pair("attributes.b", &long),
            pair("attributes.tags", &long),
            pair("attributes.tags", "last"),
        ],
    );
    let built = super::super::rows::build(&[row], 2 * 1024 * 1024);
    assert_eq!(
        json!(built.rows[0].cut),
        json!([
            ["attributes.b", 20_000, 0],
            ["attributes.tags", 20_000, 1],
            ["resource.attributes.a", 20_000, 0],
        ])
    );
}
