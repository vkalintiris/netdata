//! Tests of `stats` through the handler, over the generated registries of
//! the parent module: the answer's shape, a question answered in parts, the
//! existing request as oracle, and a field that cannot be counted.

use std::collections::BTreeMap;

use super::*;

/// The existing handler and the operations over the same registries, the
/// operations taking `first` files on a question's first call and pacing
/// the rest against `budget`.
fn both(tr: TenantRegistries, budget: Duration, first: usize) -> (OtelLogsHandler, LogsOpsHandler) {
    let registries = Arc::new(RwLock::new(tr));
    let chunk_cache = Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024));
    let ops = LogsOpsHandler::new(
        FileSets::new(Arc::clone(&registries), Arc::clone(&chunk_cache), 2, None),
        Duration::from_secs(24 * 3600),
    )
    .with_budget(budget)
    .with_stats_first_files(first);
    (OtelLogsHandler::new(registries, chunk_cache, 2, None), ops)
}

fn status(covered: (u64, u64), issues: Value) -> Value {
    json!({"complete": true, "covered": {"after": T + covered.0, "before": T + covered.1},
           "remaining": {"files": 0, "bytes": 0}, "settled_before": 0, "searched": [],
           "issues": issues, "took_ms": 0})
}

// One call over the whole window: the buckets of the grid with a match, each
// with its breakdown, and the values of each key with their counts; the
// late record of `cart` at second 5 is in the first bucket.
#[tokio::test]
async fn stats_answers_buckets_values_and_status() {
    let handler = ops_handler(generated().0, None);
    let body = json!({"op": "stats", "query": {"after": T, "before": T + 100},
                      "timeline": {"step": 10, "origin": 0, "by": "attributes.http.route"},
                      "values": [{"key": "attributes.http.route"}, {"key": "level"}]});
    let expected = json!({
        "timeline": {"step": 10, "origin": 0, "by": "attributes.http.route", "buckets": [
            {"start": T, "end": T + 10, "count": 11, "by": [["/cart", 5], ["/pay", 5], [null, 1]]},
            {"start": T + 20, "end": T + 30, "count": 10, "by": [["/cart", 10]]},
            {"start": T + 30, "end": T + 40, "count": 2, "by": [[null, 2]]},
            {"start": T + 40, "end": T + 50, "count": 5, "by": [[null, 5]]},
        ]},
        "values": [
            {"key": "attributes.http.route", "countable": true, "matches": 28, "null": 8,
             "values": [["/cart", 15], ["/pay", 5]], "truncated": false},
            {"key": "level", "countable": true, "matches": 28, "null": 28, "values": [],
             "truncated": false},
        ],
        "status": status((0, 100), json!([])),
    });
    assert_eq!(answer(&handler, body).await, Ok(expected));

    // A condition on the route: the chart counts what matches, the route's
    // own values are counted as if it were not there.
    let body = json!({"op": "stats", "query": {"after": T, "before": T + 100, "where": [
                          {"key": "attributes.http.route", "op": "in", "values": ["/pay"]}]},
                      "timeline": {"step": 100, "origin": 0},
                      "values": [{"key": "attributes.http.route"}, {"key": "attributes.code"}]});
    let expected = json!({
        "timeline": {"step": 100, "origin": 0, "buckets": [
            {"start": T, "end": T + 100, "count": 5},
        ]},
        "values": [
            {"key": "attributes.http.route", "countable": true, "matches": 28, "null": 8,
             "values": [["/cart", 15], ["/pay", 5]], "truncated": false},
            {"key": "attributes.code", "countable": true, "matches": 5, "null": 0,
             "values": [["200", 5]], "truncated": false},
        ],
        "status": status((0, 100), json!([])),
    });
    assert_eq!(answer(&handler, body).await, Ok(expected));

    // A condition on the service chooses files, but not for the values of
    // the service itself: they are counted in every service's files.
    let body = json!({"op": "stats", "query": {"after": T, "before": T + 100, "where": [
                          {"key": "resource.attributes.service.name", "op": "in",
                           "values": ["checkout"]}]},
                      "timeline": {"step": 100, "origin": 0},
                      "values": [{"key": "resource.attributes.service.name"},
                                 {"key": "attributes.http.route"}]});
    let expected = json!({
        "timeline": {"step": 100, "origin": 0, "buckets": [
            {"start": T, "end": T + 100, "count": 10},
        ]},
        "values": [
            {"key": "resource.attributes.service.name", "countable": true, "matches": 28,
             "null": 0, "values": [["cart", 11], ["checkout", 10], ["payments", 5], ["", 2]],
             "truncated": false},
            {"key": "attributes.http.route", "countable": true, "matches": 10, "null": 0,
             "values": [["/cart", 5], ["/pay", 5]], "truncated": false},
        ],
        "status": status((0, 100), json!([])),
    });
    assert_eq!(answer(&handler, body).await, Ok(expected));
}

/// The buckets of `answers` added by grid slot (step 10, origin 0), and
/// their values added by key.
fn added(answers: &[Value]) -> (BTreeMap<u64, (u64, Value)>, BTreeMap<String, Value>) {
    let mut buckets: BTreeMap<u64, (u64, BTreeMap<String, u64>)> = BTreeMap::new();
    let mut values: BTreeMap<String, (u64, u64, BTreeMap<String, u64>)> = BTreeMap::new();
    for v in answers {
        for bucket in v["timeline"]["buckets"].as_array().unwrap() {
            let slot = bucket["start"].as_u64().unwrap() / 10;
            let entry = buckets.entry(slot).or_default();
            entry.0 += bucket["count"].as_u64().unwrap();
            for pair in bucket["by"].as_array().into_iter().flatten() {
                *entry.1.entry(pair[0].to_string()).or_insert(0) += pair[1].as_u64().unwrap();
            }
        }
        for found in v["values"].as_array().unwrap() {
            let entry = values
                .entry(found["key"].as_str().unwrap().to_string())
                .or_default();
            entry.0 += found["matches"].as_u64().unwrap();
            entry.1 += found["null"].as_u64().unwrap();
            for pair in found["values"].as_array().unwrap() {
                *entry.2.entry(pair[0].to_string()).or_insert(0) += pair[1].as_u64().unwrap();
            }
        }
    }
    let mut out_buckets = BTreeMap::new();
    for (slot, (count, by)) in buckets {
        out_buckets.insert(slot, (count, json!(by)));
    }
    let mut out_values = BTreeMap::new();
    for (key, (matches, nulls, counts)) in values {
        out_values.insert(key, json!([matches, nulls, counts]));
    }
    (out_buckets, out_values)
}

// Under a budget that allows one file per call, a question is answered in
// parts, newest first; each part is exact for what it covers, and the parts
// add up to one call's answer. `cart`, whose late record reaches below the
// edge of the call that takes it, is opened again by the call that covers
// its late record, which is counted once.
#[tokio::test]
async fn stats_continues_a_question_part_by_part() {
    let body = json!({"op": "stats", "query": {"after": T, "before": T + 100},
                      "timeline": {"step": 10, "origin": 0, "by": "attributes.http.route"},
                      "values": [{"key": "attributes.http.route"}, {"key": "attributes.user.id"}]});
    let whole = answer(&ops_handler(generated().0, None), body.clone())
        .await
        .unwrap();

    let (_, handler) = both(generated().0, Duration::ZERO, 1);
    let mut parts = Vec::new();
    let mut covered = Vec::new();
    let mut next: Option<Value> = None;
    loop {
        let mut call = body.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = answer(&handler, call).await.unwrap();
        let status = v["status"].clone();
        covered.push((
            status["covered"]["after"].as_u64().unwrap() - T,
            status["covered"]["before"].as_u64().unwrap() - T,
            status["complete"] == true,
        ));
        parts.push(v);
        if status["complete"] == true {
            break;
        }
        assert_eq!(status["next"]["files"], json!(1));
        next = Some(status["next"].clone());
        assert!(parts.len() < 10, "the walk ends");
    }
    assert_eq!(
        covered,
        vec![
            (32, 100, false),
            (30, 32, false),
            (10, 30, false),
            (0, 10, true)
        ]
    );
    // The second part's one bucket is the grid's slot clipped to it.
    assert_eq!(
        parts[1]["timeline"]["buckets"],
        json!([{"start": T + 30, "end": T + 32, "count": 2, "by": [[null, 2]]}])
    );
    assert_eq!(added(&parts), added(&[whole]));
}

// More files than a round of the pool end at one second: with no budget
// and one file asked per call, each call still reads the files of its
// newest second whole, covers at least that second, and the parts add up
// to one call's answer (decision Q-D27).
#[tokio::test]
async fn with_one_file_a_call_reads_its_newest_second_whole() {
    // More files than a round of the pool end at second 50, the others at
    // seconds 20 to 34.
    let crowded = sfsq::logs::worker_threads() * 2 + 1;
    let mut tr = registries();
    for k in 0..crowded * 2 {
        let mut records = vec![
            rec(10, vec![("http.route", s("/a"))]),
            rec(20 + (k as u64 % 15), vec![("http.route", s("/b"))]),
        ];
        if k < crowded {
            records.push(rec(50, vec![("http.route", s("/c"))]));
        }
        install_sealed(&mut tr, &checkout(), k as u64 + 1, vec![records]);
    }
    let body = json!({"op": "stats", "query": {"after": T, "before": T + 100},
                      "timeline": {"step": 10, "origin": 0, "by": "attributes.http.route"},
                      "values": [{"key": "attributes.http.route"}]});
    let registries = Arc::new(RwLock::new(tr));
    let handler = |budget: Duration| {
        let chunk_cache = Arc::new(file_lifecycle::chunk::ChunkCache::new(64 * 1024 * 1024));
        LogsOpsHandler::new(
            FileSets::new(Arc::clone(&registries), chunk_cache, 2, None),
            Duration::from_secs(24 * 3600),
        )
        .with_budget(budget)
    };
    let whole = answer(
        &handler(Duration::from_secs(3600)).with_stats_first_files(usize::MAX),
        body.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        whole["status"]["complete"],
        json!(true),
        "one call with a budget"
    );

    let tiny = handler(Duration::ZERO).with_stats_first_files(1);
    let mut parts = Vec::new();
    let mut edge = T + 100;
    let mut next: Option<Value> = None;
    loop {
        assert!(parts.len() < 40, "the walk ends");
        let mut call = body.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = answer(&tiny, call).await.unwrap();
        let status = v["status"].clone();
        let (after, before) = (
            status["covered"]["after"].as_u64().unwrap(),
            status["covered"]["before"].as_u64().unwrap(),
        );
        assert_eq!(before, edge, "the parts follow each other");
        assert!(after < before, "a call covered nothing");
        edge = after;
        parts.push(v);
        if status["complete"] == true {
            break;
        }
        next = Some(status["next"].clone());
    }
    assert_eq!(edge, T);
    assert!(parts.len() > 1, "the question took several calls");
    assert_eq!(added(&parts), added(&[whole]));
}

// The existing request is the oracle: over windows on its grid, the buckets
// of `stats`, added over the calls a budget of one file per call forces, sum
// to its histogram and total, and the values equal its facets.
#[tokio::test]
async fn stats_parts_add_up_to_what_the_existing_request_counts() {
    let (old, ops) = both(generated().0, Duration::ZERO, 1);
    let case = |after: u64, before: u64, by: &str, facets: &[&str]| {
        crate::ledger::offline::stats_check::Case {
            after: (T + after) as u32,
            before: (T + before) as u32,
            selection: None,
            by: by.to_string(),
            facets: facets.iter().map(|f| f.to_string()).collect(),
            files: None,
            old: None,
            query: None,
        }
    };
    let route = "attributes.http.route";
    let service = "resource.attributes.service.name";
    let cases: HashMap<&str, (crate::ledger::offline::stats_check::Case, u64, usize)> =
        HashMap::from([
            (
                "the window by route",
                (case(0, 60, route, &[route, "attributes.user.id"]), 28, 4),
            ),
            (
                "a wider window by service",
                (case(0, 120, service, &[service, route]), 28, 4),
            ),
            (
                "a route selected",
                (
                    crate::ledger::offline::stats_check::Case {
                        selection: Some((route.to_string(), vec!["/cart".to_string()])),
                        ..case(0, 60, service, &[route, service])
                    },
                    15,
                    4,
                ),
            ),
            (
                "a cut window",
                (case(4, 24, route, &[route, "attributes.code"]), 11, 2),
            ),
        ]);
    for (name, (case, total, calls)) in cases {
        let outcome = crate::ledger::offline::stats_check::check(&old, &ops, &case)
            .await
            .unwrap();
        assert_eq!(
            (outcome.difference, outcome.old_total, outcome.calls),
            (None, total, calls),
            "{name}"
        );
        assert!(outcome.buckets > 0 && outcome.values > 0, "{name}");
    }
}

// A field of high class in a sealed file cannot be counted there: its
// records are kept in the buckets' counts under `uncounted`, and an issue
// says how many; a write-ahead file counts the same field by its rows. When
// every file of the call holds it at high class, its values are not
// countable.
#[tokio::test]
async fn a_field_that_cannot_be_counted_is_uncounted_and_said() {
    let mut tr = registries();
    let mut sealed = Vec::new();
    for i in 0..1200u64 {
        sealed.push(rec(i / 100, vec![("req.id", s(&format!("r{i:04}")))]));
    }
    install_sealed(&mut tr, &checkout(), 1, vec![sealed]);
    install_wal(
        &mut tr,
        &cart(),
        2,
        vec![
            vec![
                rec(15, vec![("req.id", s("w1"))]),
                rec(16, vec![("req.id", s("w2"))]),
            ],
            vec![rec(17, vec![("req.id", s("w3"))]), rec(18, vec![])],
        ],
    );
    let handler = ops_handler(tr, None);

    let body = json!({"op": "stats", "query": {"after": T, "before": T + 100},
                      "timeline": {"step": 10, "origin": 0, "by": "attributes.req.id"},
                      "values": [{"key": "attributes.req.id"}]});
    let expected = json!({
        "timeline": {"step": 10, "origin": 0, "by": "attributes.req.id", "buckets": [
            {"start": T, "end": T + 10, "count": 1000, "by": [], "uncounted": 1000},
            {"start": T + 10, "end": T + 20, "count": 204,
             "by": [["w1", 1], ["w2", 1], ["w3", 1], [null, 1]], "uncounted": 200},
        ]},
        "values": [
            {"key": "attributes.req.id", "countable": true, "matches": 1204, "null": 1,
             "values": [["w1", 1], ["w2", 1], ["w3", 1]], "truncated": false},
        ],
        "status": status((0, 100), json!([
            {"kind": "uncounted", "section": "timeline", "key": "attributes.req.id",
             "records": 1200, "files": 1},
            {"kind": "uncounted", "section": "values", "key": "attributes.req.id",
             "records": 1200, "files": 1},
        ])),
    });
    assert_eq!(answer(&handler, body).await, Ok(expected));

    // Only the sealed file holds records of these ten seconds.
    let body = json!({"op": "stats", "query": {"after": T, "before": T + 10},
                      "values": [{"key": "attributes.req.id"}]});
    let expected = json!({
        "values": [
            {"key": "attributes.req.id", "countable": false, "distinct_at_least": 1200},
        ],
        "status": status((0, 10), json!([
            {"kind": "uncounted", "section": "values", "key": "attributes.req.id",
             "records": 1000, "files": 1},
        ])),
    });
    assert_eq!(answer(&handler, body).await, Ok(expected));
}
