//! Tests of `search` through the handler, over the generated registries of
//! the parent module: the answer's shape in each ending of a call, the
//! refusals, and `rows` and `stats` as oracles of a question asked with
//! `search` until it hands over, at no budget and at an hour's.

use super::rows::{crowded, id};
use super::stats::added;
use super::*;

const HOUR: Duration = Duration::from_secs(3_600);

/// The operations over `tr`, a call of `search` and `rows` ending at
/// `budget`, a first call of `stats` taking every file.
fn handler(tr: TenantRegistries, budget: Duration) -> LogsOpsHandler {
    ops_handler(tr, None)
        .with_budget(budget)
        .with_stats_first_files(usize::MAX)
}

/// What a continuation of the query `[T, T + 100)` without conditions is
/// tied to, for `search` and `stats` alike: `grid` is `[step, origin, by]`.
fn fingerprint(grid: Value, values: Value) -> String {
    let query = super::super::wire::fingerprint(&json!([T, T + 100, "default", [], null]));
    super::super::wire::fingerprint(&json!([query, grid, values]))
}

fn rows_fingerprint() -> String {
    let query = super::super::wire::fingerprint(&json!([T, T + 100, "default", [], null]));
    super::super::wire::fingerprint(&json!([query, "backward"]))
}

/// `v` with what depends on this machine's pace or the files' sizes set to
/// zero: the file count of every continuation and the remaining bytes.
fn paced(mut v: Value) -> Value {
    if let Some(next) = v["status"].get_mut("next") {
        next["files"] = json!(0);
    }
    if let Some(then) = v.get_mut("then") {
        then["rows"]["files"] = json!(0);
        then["stats"]["files"] = json!(0);
    }
    v["status"]["remaining"]["bytes"] = json!(0);
    v
}

fn row(id: String, at: u64, fields: Value) -> Value {
    json!({"id": id, "t": ((T + at) * NS).to_string(), "t_source": "record",
           "resource": 0, "scope": 0, "level": null, "body": "a message", "fields": fields})
}

// The three endings of a call, each answer whole: a full list hands over
// with `then` and no `next`; a call stopped at its budget continues with its
// own `next`; a call that read its window is complete. In each the sections
// count the part `covered` and nothing else: the full list ends at second
// 42, which is not counted.
#[tokio::test]
async fn search_answers_the_lines_and_the_counts_of_the_part_they_cover() {
    let route = "attributes.http.route";
    let scopes = json!([{"name": null, "version": null, "attributes": []}]);
    let payments_resource = json!([[["service.name", "payments"], ["service.namespace", "prod"]]]);
    let grid = json!([10, 0, route]);
    let keys = json!([route]);

    let body = json!({"op": "search", "query": {"after": T, "before": T + 100}, "limit": 3,
                      "timeline": {"step": 10, "origin": 0, "by": route},
                      "values": [{"key": route}]});
    let full = json!({
        "rows": [
            row(id(&payments(), 3, 44, 0), 44, json!([["attributes.tail.only", "x"]])),
            row(id(&payments(), 3, 43, 0), 43, json!([["attributes.retry", "false"]])),
            row(id(&payments(), 3, 42, 0), 42, json!([])),
        ],
        "resources": payments_resource,
        "scopes": scopes,
        "timeline": {"step": 10, "origin": 0, "by": route, "series": [null], "buckets": [
            {"start": T + 43, "end": T + 50, "count": 2, "by": [[0, 2]]},
        ]},
        "values": [
            {"key": route, "countable": true, "matches": 2, "null": 2, "values": [],
             "truncated": false},
        ],
        "status": {
            "complete": false,
            "covered": {"after": T + 43, "before": T + 100},
            "remaining": {"files": 4, "bytes": 0},
            "settled_before": 0,
            "searched": [],
            "issues": [],
            "took_ms": 0,
        },
        "then": {
            "rows": {"v": 1, "op": "rows", "query": rows_fingerprint(),
                     "at": id(&payments(), 3, 42, 0), "before": T + 43, "files": 0},
            "stats": {"v": 1, "op": "stats", "query": fingerprint(grid.clone(), keys.clone()),
                      "before": T + 43, "files": 0},
        },
    });
    let whole = handler(generated().0, HOUR);
    assert_eq!(answer(&whole, body.clone()).await.map(paced), Ok(full));

    // No budget: the call reads the files of its leading second and stops.
    let mut body = body;
    body["limit"] = json!(500);
    let stopped = json!({
        "rows": [
            row(id(&payments(), 3, 44, 0), 44, json!([["attributes.tail.only", "x"]])),
            row(id(&payments(), 3, 43, 0), 43, json!([["attributes.retry", "false"]])),
            row(id(&payments(), 3, 42, 0), 42, json!([])),
            row(id(&payments(), 3, 41, 0), 41, json!([])),
            row(id(&payments(), 3, 40, 0), 40, json!([["attributes.retry", "true"]])),
        ],
        "resources": payments_resource,
        "scopes": scopes,
        "timeline": {"step": 10, "origin": 0, "by": route, "series": [null], "buckets": [
            {"start": T + 40, "end": T + 50, "count": 5, "by": [[0, 5]]},
        ]},
        "values": [
            {"key": route, "countable": true, "matches": 5, "null": 5, "values": [],
             "truncated": false},
        ],
        "status": {
            "complete": false,
            "covered": {"after": T + 32, "before": T + 100},
            "next": {"v": 1, "op": "search", "query": fingerprint(grid.clone(), keys.clone()),
                     "before": T + 32, "files": 0},
            "remaining": {"files": 3, "bytes": 0},
            "settled_before": 0,
            "searched": [],
            "issues": [{"kind": "budget",
                        "detail": "the walk stopped at its budget; `next` continues it"}],
            "took_ms": 0,
        },
    });
    let tiny = handler(generated().0, Duration::ZERO);
    assert_eq!(
        answer(&tiny, body.clone()).await.map(paced),
        Ok(stopped.clone())
    );

    // Its `next` continues it; the part below holds the file without a name.
    body["next"] = stopped["status"]["next"].clone();
    body["next"]["files"] = json!(1);
    let next = answer(&tiny, body.clone()).await.map(paced).unwrap();
    assert_eq!(
        (&next["status"]["covered"], &next["status"]["next"]),
        (
            &json!({"after": T + 30, "before": T + 32}),
            &json!({"v": 1, "op": "search", "query": fingerprint(grid, keys),
                    "before": T + 30, "files": 0}),
        )
    );

    // The window read to its start: complete, neither `next` nor `then`.
    let body = json!({"op": "search", "query": {"after": T + 30, "before": T + 40},
                      "timeline": {"step": 10}, "values": [{"key": "attributes.pid"}]});
    let complete = json!({
        "rows": [
            row(id(&unnamed(), 4, 31, 0), 31, json!([])),
            row(id(&unnamed(), 4, 30, 0), 30, json!([["attributes.pid", "7"]])),
        ],
        "resources": [[["service.name", ""]]],
        "scopes": scopes,
        "timeline": {"step": 10, "origin": 0, "buckets": [
            {"start": T + 30, "end": T + 40, "count": 2},
        ]},
        "values": [
            {"key": "attributes.pid", "countable": true, "matches": 2, "null": 1,
             "values": [["7", 1]], "truncated": false},
        ],
        "status": {
            "complete": true,
            "covered": {"after": T + 30, "before": T + 40},
            "remaining": {"files": 0, "bytes": 0},
            "settled_before": 0,
            "searched": [],
            "issues": [],
            "took_ms": 0,
        },
    });
    assert_eq!(answer(&whole, body).await.map(paced), Ok(complete));
}

// A first page that covers no whole second: the list is full inside the
// window's last second, so nothing is counted yet. The sections are those of
// a part without records, and `then.stats` starts at the window's end.
#[tokio::test]
async fn a_first_page_inside_the_last_second_counts_nothing_and_hands_over() {
    let handler = handler(crowded(), HOUR);
    let body = json!({"op": "search", "query": {"after": T, "before": T + 52}, "limit": 2,
                      "timeline": {"step": 10, "origin": 0, "by": "attributes.n"},
                      "values": [{"key": "attributes.n"}, {"key": "level"}]});
    let v = answer(&handler, body.clone()).await.unwrap();
    let rows = v["rows"].as_array().unwrap();
    let mut times = Vec::new();
    for row in rows {
        let t: u64 = row["t"].as_str().unwrap().parse().unwrap();
        times.push(t / NS - T);
    }
    let query = super::super::wire::fingerprint(&json!([T, T + 52, "default", [], null]));
    let stats = super::super::wire::fingerprint(&json!([
        query,
        [10, 0, "attributes.n"],
        ["attributes.n", "level"]
    ]));
    let rows_query = super::super::wire::fingerprint(&json!([query, "backward"]));
    assert_eq!(
        (
            times,
            &v["timeline"],
            &v["values"],
            &v["status"]["covered"],
            v["status"].get("next"),
            &v["status"]["complete"],
            paced(v.clone()).get("then"),
        ),
        (
            vec![51, 51],
            &json!({"step": 10, "origin": 0, "by": "attributes.n", "series": [],
                    "buckets": []}),
            &json!([
                {"key": "attributes.n", "countable": true, "matches": 0, "null": 0,
                 "values": [], "truncated": false},
                {"key": "level", "countable": true, "matches": 0, "null": 0, "values": [],
                 "truncated": false},
            ]),
            &json!({"after": T + 52, "before": T + 52}),
            None,
            &json!(false),
            Some(&json!({
                "rows": {"v": 1, "op": "rows", "query": rows_query, "at": rows[1]["id"],
                         "before": T + 52, "files": 0},
                "stats": {"v": 1, "op": "stats", "query": stats, "before": T + 52,
                          "files": 0},
            })),
        )
    );

    // `stats` from there counts the whole range, as when asked alone.
    let mut ask = body;
    ask["op"] = json!("stats");
    ask.as_object_mut().unwrap().remove("limit");
    let alone = answer(&handler, ask.clone()).await.unwrap();
    ask["next"] = v["then"]["stats"].clone();
    let continued = answer(&handler, ask).await.unwrap();
    assert_eq!(continued, alone);
    assert_eq!(continued["timeline"]["buckets"][0]["count"], json!(72));
}

#[tokio::test]
async fn search_refuses_what_is_not_the_default_list_with_statistics() {
    let handler = ops_handler(registries(), None);
    let search = |extra: Value| {
        let mut body = json!({"op": "search", "query": {"after": T, "before": T + 100},
                              "timeline": {"step": 10}});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let own = fingerprint(json!([10, 0, null]), json!([]));
    let next = |op: &str, query: String| json!({"next": {"v": 1, "op": op, "query": query, "before": T + 50, "files": 4}});
    let another = "`next` belongs to another question";
    let cases: HashMap<&str, (Value, Value)> = HashMap::from([
        (
            "a direction",
            (
                search(json!({"direction": "backward"})),
                refusal(
                    "invalid_request",
                    "/direction",
                    "`direction` is not a member of this request",
                ),
            ),
        ),
        (
            "an anchor",
            (
                search(json!({"anchor": {"time": ((T + 5) * NS).to_string()}})),
                refusal(
                    "invalid_request",
                    "/anchor",
                    "`anchor` is not a member of this request",
                ),
            ),
        ),
        (
            "no statistics",
            (
                json!({"op": "search", "query": {"after": T, "before": T + 100}}),
                refusal(
                    "invalid_request",
                    "/timeline",
                    "`search` asks for a `timeline`, `values`, or both",
                ),
            ),
        ),
        (
            "a page too long",
            (
                search(json!({"limit": 501})),
                refusal(
                    "out_of_range",
                    "/limit",
                    "`limit` must be a whole number from 1 to 500",
                ),
            ),
        ),
        (
            "the values of an id",
            (
                search(json!({"values": [{"key": "trace_id"}]})),
                refusal(
                    "key_not_allowed",
                    "/values/0/key",
                    "`trace_id` holds ids; its values are not counted",
                ),
            ),
        ),
        (
            "a continuation of rows",
            (
                search(next("rows", rows_fingerprint())),
                refusal("invalid_next", "/next", another),
            ),
        ),
        (
            "a continuation of stats",
            (
                search(next("stats", own.clone())),
                refusal("invalid_next", "/next", another),
            ),
        ),
        (
            "a continuation of other statistics",
            (
                search(next("search", fingerprint(json!([20, 0, null]), json!([])))),
                refusal("invalid_next", "/next", another),
            ),
        ),
        (
            "a continuation from a record",
            (
                search(
                    json!({"next": {"v": 1, "op": "search", "query": own.clone(),
                                       "at": id(&checkout(), 1, 5, 0), "before": T + 50,
                                       "files": 4}}),
                ),
                refusal(
                    "invalid_next",
                    "/next/at",
                    "`at` continues a page of rows only",
                ),
            ),
        ),
    ]);
    for (name, (body, expected)) in cases {
        assert_eq!(answer(&handler, body).await, Err(expected), "{name}");
    }
    assert!(
        answer(&handler, search(next("search", own))).await.is_ok(),
        "its own continuation"
    );
}

/// A question asked with `search` until it is complete or hands over: the
/// answers in order. Each call must end in exactly one way; one that goes on
/// with `next` must have covered at least one more second (decision Q-D27),
/// and the parts must follow each other down from the window's end.
async fn series(handler: &LogsOpsHandler, body: &Value) -> Vec<Value> {
    let mut answers: Vec<Value> = Vec::new();
    let mut next: Option<Value> = None;
    let mut edge = body["query"]["before"].as_u64().unwrap();
    loop {
        assert!(answers.len() < 100, "the series did not end");
        let mut call = body.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = answer(handler, call).await.unwrap();
        let status = &v["status"];
        let after = status["covered"]["after"].as_u64().unwrap();
        let before = status["covered"]["before"].as_u64().unwrap();
        let goes_on = status.get("next").cloned();
        assert_eq!(
            (
                before,
                status["complete"] == true,
                goes_on.is_some(),
                v.get("then").is_some()
            ),
            match (&goes_on, v.get("then")) {
                (Some(_), _) => (edge, false, true, false),
                (None, Some(_)) => (edge, false, false, true),
                (None, None) => (edge, true, false, false),
            },
            "a call ends in one way, where the call before ended"
        );
        if let Some(n) = &goes_on {
            assert!(after < before, "a call that goes on covered no second");
            assert_eq!(
                (&n["op"], &n["before"], n.get("at")),
                (&json!("search"), &json!(after), None)
            );
        }
        edge = after;
        answers.push(v);
        match goes_on {
            Some(n) => next = Some(n),
            None => return answers,
        }
    }
}

/// `body`, a `search` request, as the request of `op` over the same query.
fn as_op(body: &Value, op: &str) -> Value {
    let mut out = json!({"op": op, "query": body["query"]});
    let members: &[&str] = match op {
        "rows" => &["limit", "max_bytes"],
        _ => &["timeline", "values"],
    };
    for member in members {
        if let Some(value) = body.get(*member) {
            out[*member] = value.clone();
        }
    }
    out
}

/// The answers of `ask` continued from `next` (or from the start) until
/// complete.
async fn to_the_end(handler: &LogsOpsHandler, ask: &Value, mut next: Option<Value>) -> Vec<Value> {
    let mut answers = Vec::new();
    loop {
        assert!(answers.len() < 200, "the walk did not end");
        let mut call = ask.clone();
        if let Some(next) = &next {
            call["next"] = next.clone();
        }
        let v = answer(handler, call).await.unwrap();
        let complete = v["status"]["complete"] == true;
        next = Some(v["status"]["next"].clone());
        answers.push(v);
        if complete {
            return answers;
        }
    }
}

fn ids(answers: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for v in answers {
        for row in v["rows"].as_array().unwrap() {
            out.push(row["id"].as_str().unwrap().to_string());
        }
    }
    out
}

fn uncounted(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for issue in v["status"]["issues"].as_array().unwrap() {
        if issue["kind"] == "uncounted" {
            out.push(issue.clone());
        }
    }
    out
}

/// Ask `body` with `search` under `budget` and compare with `rows` and
/// `stats`, which answer the same files under a budget of an hour:
///
/// - the sections of each answer are those of `stats` asked over exactly the
///   part the answer covers;
/// - the lines of the series, then of `rows` continued from `then.rows`, are
///   the lines of `rows` alone;
/// - the counts of the series, then of `stats` continued from `then.stats`,
///   add up to one `stats` answer over the range.
///
/// Returns the answers of the series.
async fn checked(tr: &dyn Fn() -> TenantRegistries, body: &Value, budget: Duration) -> Vec<Value> {
    let asked = handler(tr(), budget);
    let oracle = handler(tr(), HOUR);
    let answers = series(&asked, body).await;

    for v in &answers {
        let covered = &v["status"]["covered"];
        if covered["after"] == covered["before"] {
            assert_eq!(v["timeline"]["buckets"], json!([]), "an empty part");
            for found in v["values"].as_array().unwrap() {
                assert_eq!(found["matches"], json!(0), "an empty part");
            }
            continue;
        }
        let mut ask = as_op(body, "stats");
        ask["query"]["after"] = covered["after"].clone();
        ask["query"]["before"] = covered["before"].clone();
        let stats = answer(&oracle, ask).await.unwrap();
        assert_eq!(stats["status"]["complete"], json!(true));
        assert_eq!(
            (&v["timeline"], &v["values"], uncounted(v)),
            (&stats["timeline"], &stats["values"], uncounted(&stats)),
            "the counts of the part {covered}"
        );
    }

    let then = answers.last().unwrap().get("then");
    let mut lines = ids(&answers);
    if let Some(then) = then {
        let rest = to_the_end(&asked, &as_op(body, "rows"), Some(then["rows"].clone())).await;
        lines.extend(ids(&rest));
    }
    let alone = to_the_end(&oracle, &as_op(body, "rows"), None).await;
    assert_eq!(lines, ids(&alone), "the lines");

    let mut parts = answers.clone();
    if let Some(then) = then {
        parts.extend(to_the_end(&asked, &as_op(body, "stats"), Some(then["stats"].clone())).await);
    }
    let whole = answer(&oracle, as_op(body, "stats")).await.unwrap();
    assert_eq!(whole["status"]["complete"], json!(true));
    assert_eq!(added(&parts), added(&[whole]), "the counts added");
    answers
}

/// More files than a first wave reads end at second 50, and more files
/// than the second wave has room for after them end at seconds 20 to 34;
/// all hold a record at second 10. A call with no budget reads its first two
/// waves, which hold the files of second 50, and stops with files unread.
fn crowded_leading_second() -> TenantRegistries {
    let wave = sfsq::logs::RowsWalk::wave_size();
    let crowded = wave * 2 + 1;
    let mut tr = registries();
    for k in 0..crowded + wave * 8 {
        let mut records = vec![
            rec(10, vec![("http.route", s("/a"))]),
            rec(20 + (k as u64 % 15), vec![("http.route", s("/b"))]),
        ];
        if k < crowded {
            records.push(rec(50, vec![("http.route", s("/c"))]));
        }
        install_sealed(&mut tr, &checkout(), k as u64 + 1, vec![records]);
    }
    tr
}

/// A sealed file that holds `req.id` at high class, which it cannot count,
/// and a write-ahead file that counts it by its rows.
fn uncountable() -> TenantRegistries {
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
    tr
}

// `rows` and `stats` are the oracles (see `checked`), with no budget (every
// call reads the files of its leading second and stops: the most parts, the
// same on every machine) and with an hour's (a part ends only when the list
// is full or the window is read). Per case: the calls of the `search` series
// under each budget, and whether it hands over with `then`.
#[tokio::test]
async fn search_gives_the_lines_of_rows_and_the_counts_of_stats() {
    let route = "attributes.http.route";
    let service = "resource.attributes.service.name";
    let window = json!({"after": T, "before": T + 100});
    let ask = |query: Value, limit: usize, by: Option<&str>, values: &[&str]| {
        let mut keys = Vec::new();
        for key in values {
            keys.push(json!({"key": key}));
        }
        let mut body = json!({"op": "search", "query": query, "limit": limit,
                              "timeline": {"step": 10, "origin": 0}, "values": keys});
        if let Some(by) = by {
            body["timeline"]["by"] = json!(by);
        }
        body
    };
    type Fixture = fn() -> TenantRegistries;
    let whole: Fixture = || generated().0;
    // The calls with no budget, the calls with an hour's, handing over.
    type Expected = (usize, usize, bool);
    let cases: HashMap<&str, (Fixture, Value, Expected)> = HashMap::from([
        (
            "a list that never fills",
            (
                whole,
                ask(
                    window.clone(),
                    500,
                    Some(route),
                    &[route, "attributes.user.id"],
                ),
                (3, 1, false),
            ),
        ),
        (
            "a list full at once",
            (
                whole,
                ask(window.clone(), 3, Some(route), &[route, "level"]),
                (1, 1, true),
            ),
        ),
        (
            "a list full in a later part",
            (whole, ask(window.clone(), 6, None, &[route]), (3, 1, true)),
        ),
        (
            "a condition on a key of values",
            (
                whole,
                ask(
                    json!({"after": T, "before": T + 100, "where": [
                        {"key": route, "op": "in", "values": ["/cart"]}]}),
                    4,
                    Some(route),
                    &[route, "attributes.code"],
                ),
                (3, 1, true),
            ),
        ),
        // The files of every service are read for the values of the service,
        // as `stats` reads them; the lines are those of `checkout` alone.
        (
            "a service chosen and its values asked",
            (
                whole,
                ask(
                    json!({"after": T, "before": T + 100, "where": [
                        {"key": service, "op": "in", "values": ["checkout"]}]}),
                    4,
                    Some(service),
                    &[service, route],
                ),
                (3, 1, true),
            ),
        ),
        (
            "free text",
            (
                whole,
                ask(
                    json!({"after": T, "before": T + 100, "text": {"value": "message"}}),
                    8,
                    None,
                    &[route],
                ),
                (3, 1, true),
            ),
        ),
        (
            "a crowded second and nanosecond",
            (
                crowded as Fixture,
                ask(window.clone(), 2, Some("attributes.n"), &["attributes.n"]),
                (1, 1, true),
            ),
        ),
        (
            "more files in the leading second than a wave reads",
            (
                crowded_leading_second,
                ask(window.clone(), 500, Some(route), &[route]),
                (2, 1, false),
            ),
        ),
        (
            "a field one file cannot count",
            (
                uncountable,
                ask(window.clone(), 500, Some("attributes.req.id"), &["level"]),
                (2, 1, true),
            ),
        ),
    ]);
    for (name, (fixture, body, (tiny, hour, hands_over))) in cases {
        let mut got = Vec::new();
        for budget in [Duration::ZERO, HOUR] {
            let answers = checked(&fixture, &body, budget).await;
            got.push((answers.len(), answers.last().unwrap().get("then").is_some()));
        }
        assert_eq!(got, vec![(tiny, hands_over), (hour, hands_over)], "{name}");
    }
}

// The byte budget ends the list before its limit: the part covered, and so
// the part counted, ends above the last line kept, and the answer hands
// over as a full list does.
#[tokio::test]
async fn a_list_cut_at_its_byte_budget_counts_down_to_its_last_line() {
    let big = "é".repeat(10_000);
    let fixture = move || {
        let mut tr = registries();
        let mut records = Vec::new();
        for i in 1..5 {
            records.push(rec(
                i,
                vec![("big", s(&big)), ("n", Av::IntValue(i as i64))],
            ));
        }
        install_sealed(&mut tr, &checkout(), 1, vec![records]);
        tr
    };
    // Each line takes about 16 KiB: two fit.
    let body = json!({"op": "search", "query": {"after": T, "before": T + 100},
                      "max_bytes": 40_000, "timeline": {"step": 10, "origin": 0},
                      "values": [{"key": "attributes.n"}]});
    for budget in [Duration::ZERO, HOUR] {
        let answers = checked(&fixture, &body, budget).await;
        let v = &answers[0];
        let mut times = Vec::new();
        for row in v["rows"].as_array().unwrap() {
            let t: u64 = row["t"].as_str().unwrap().parse().unwrap();
            times.push(t / NS - T);
        }
        assert_eq!(
            (
                answers.len(),
                times,
                &v["status"]["covered"],
                &v["timeline"]["buckets"],
                &v["values"],
                &v["then"]["stats"]["before"],
                v["status"].get("next"),
            ),
            (
                1,
                vec![4, 3],
                &json!({"after": T + 4, "before": T + 100}),
                &json!([{"start": T + 4, "end": T + 10, "count": 1}]),
                &json!([{"key": "attributes.n", "countable": true, "matches": 1, "null": 0,
                         "values": [["4", 1]], "truncated": false}]),
                &json!(T + 4),
                None,
            ),
            "budget {budget:?}"
        );
    }
}

/// A `search` request over `seconds` seconds with a timeline of step one by
/// the first of `keys`, and the values of them all.
fn bounded(seconds: u64, step: u64, keys: &[String], max_bytes: Option<usize>) -> Value {
    let mut values = Vec::new();
    for key in keys {
        values.push(json!({"key": key}));
    }
    let mut body = json!({"op": "search", "query": {"after": T, "before": T + seconds},
                          "timeline": {"step": step, "by": keys[0]}, "values": values});
    if let Some(max_bytes) = max_bytes {
        body["max_bytes"] = json!(max_bytes);
    }
    body
}

/// As many keys as `values` takes, each of `bytes` bytes.
fn long_keys(bytes: usize) -> Vec<String> {
    let mut keys = Vec::new();
    for i in 0..super::super::wire::STATS_VALUES_KEYS_MAX {
        keys.push(format!("attributes.{}{i:03}", "k".repeat(bytes - 14)));
    }
    keys
}

// The lines and the statistics share the link: the lines get `max_bytes`
// unless the most the request's statistics can take leaves less, and a
// request whose statistics leave no room for a line is refused. A page's
// request keeps the budget it asks.
#[test]
fn the_lines_of_search_get_what_the_statistics_leave_of_the_link() {
    use super::super::wire::{OpRequest, ROWS_MAX_BYTES_MAX, parse_request};

    let page: Vec<String> = [
        "attributes.http.route",
        "resource.attributes.service.name",
        "level",
        "attributes.user.id",
        "attributes.code",
    ]
    .iter()
    .map(|k| k.to_string())
    .collect();
    let cases: HashMap<&str, (Value, Result<usize, Value>)> = HashMap::from([
        (
            "a page's request",
            (bounded(3_000, 10, &page, None), Ok(2 * 1024 * 1024)),
        ),
        (
            "a page's request with the largest budget",
            (
                bounded(3_000, 10, &page, Some(ROWS_MAX_BYTES_MAX)),
                Ok(ROWS_MAX_BYTES_MAX),
            ),
        ),
        (
            "the largest statistics",
            (
                bounded(2_000, 1, &long_keys(250), Some(ROWS_MAX_BYTES_MAX)),
                Ok(921_136),
            ),
        ),
        (
            "the largest statistics and the smallest budget",
            (bounded(2_000, 1, &long_keys(250), Some(1024)), Ok(1024)),
        ),
        (
            "keys that leave no room",
            (
                bounded(2_000, 1, &long_keys(20_000), None),
                Err(json!({"error": {"code": "out_of_range", "message":
                    "the statistics of this request can take 17159580 of the 16777216 bytes an \
                     answer may take, which leaves no room for lines; ask fewer buckets (a larger \
                     `timeline.step`), no `timeline.by`, fewer `values`, or shorter keys"}})),
            ),
        ),
    ]);
    for (name, (body, expected)) in cases {
        let got = match parse_request(&body) {
            Ok(OpRequest::Search(request)) => Ok(request.rows.max_bytes),
            Ok(other) => panic!("{name}: {other:?}"),
            Err(e) => Err(json!({"error": e})),
        };
        assert_eq!(got, expected, "{name}");
    }
}

// The largest `search` answer the limits allow fits the link: the largest
// statistics (as `the_largest_stats_answer_fits_the_link` builds them), a
// status with every kind of issue, both continuations, and as many lines of
// escaped text as the budget the request is given holds. With the budget
// the request asked, the same answer would not fit.
#[test]
fn the_largest_search_answer_fits_the_link() {
    use super::super::wire::{
        Covered, Issue, Next, OpRequest, ROWS_MAX_BYTES_MAX, RemainingWire, STATS_BY_VALUES_MAX,
        STATS_CELLS_MAX, SearchAnswer, Status, Then, parse_request,
    };

    let keys = long_keys(250);
    let buckets = STATS_CELLS_MAX / STATS_BY_VALUES_MAX as u64;
    let body = bounded(buckets, 1, &keys, Some(ROWS_MAX_BYTES_MAX));
    let given = match parse_request(&body) {
        Ok(OpRequest::Search(request)) => request.rows.max_bytes,
        other => panic!("{other:?}"),
    };

    // Lines whose body is cut at 16 KiB of control characters, each escaped
    // as six bytes: more of them than the largest budget holds.
    let mut lines = Vec::new();
    for rank in 0..200 {
        lines.push(sfsq::logs::LogRow {
            id: sfsq::logs::RecordId {
                timestamp_ns: (T * NS) as i64,
                file: file_id(&checkout(), 1),
                rank,
            },
            time_source: sfsq::logs::TimeSource::Record,
            observed_ns: None,
            trace_id: None,
            span_id: None,
            flags: None,
            level: None,
            resource: vec![("service.name".to_string(), "checkout".to_string())],
            scope: sfsq::logs::RowScope::default(),
            severity_text: None,
            severity_number: None,
            event_name: None,
            body: Some("\u{1}".repeat(20_000)),
            fields: Vec::new(),
        });
    }
    let size = |max_bytes: usize| {
        let rows = super::super::rows::build(&lines, max_bytes);
        let (timeline, values, mut issues) = super::stats::largest_sections(buckets, &keys);
        let detail = "x".repeat(4096);
        issues.extend([
            Issue::SourceFailed {
                files: u64::MAX,
                detail: detail.clone(),
            },
            Issue::RemoteUnavailable {
                files: 0,
                detail: detail.clone(),
            },
            Issue::RemoteUnavailable {
                files: u64::MAX,
                detail: detail.clone(),
            },
            Issue::Budget { detail },
        ]);
        let next = |op: &str, at: Option<String>| Next {
            v: 1,
            op: op.to_string(),
            query: "f".repeat(16),
            at,
            after: None,
            before: u32::MAX,
            files: usize::MAX,
        };
        let answer = SearchAnswer {
            rows: rows.rows,
            resources: rows.resources,
            scopes: rows.scopes,
            timeline: Some(timeline),
            values: Some(values),
            status: Status {
                complete: false,
                covered: Covered {
                    after: u32::MAX,
                    before: u32::MAX,
                },
                next: None,
                remaining: RemainingWire {
                    files: u64::MAX,
                    bytes: u64::MAX,
                },
                settled_before: u32::MAX,
                searched: Vec::new(),
                issues,
                took_ms: u64::MAX,
            },
            then: Some(Then {
                rows: next("rows", Some(lines[0].id.encode())),
                stats: next("stats", None),
            }),
        };
        (
            answer.rows.len(),
            serde_json::to_vec(&answer).unwrap().len(),
        )
    };
    let link = otel_bridge::IPC_MAX_MESSAGE_SIZE;
    let (fitted, asked) = (size(given), size(ROWS_MAX_BYTES_MAX));
    eprintln!("the largest search answer: given {given}: {fitted:?}; as asked: {asked:?}");
    assert!(
        fitted.0 > 1 && fitted.1 < link,
        "{} lines, {} bytes do not fit the link",
        fitted.0,
        fitted.1
    );
    assert!(
        asked.1 > link,
        "the budget asked would have fitted: {} bytes",
        asked.1
    );
}
