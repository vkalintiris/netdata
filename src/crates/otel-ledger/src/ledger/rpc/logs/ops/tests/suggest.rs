//! Tests of `suggest` through the handler: the values against a plain scan
//! of the same files, the parts of a question under a tiny deadline, the
//! fixed list of `level`, the id columns, a key no file has, terms with
//! upper case and non-ASCII text, a full list, and remote files.

use std::collections::BTreeMap;

use super::*;

fn orders() -> ServiceStream {
    ServiceStream::new("prod", "orders")
}

fn audit() -> ServiceStream {
    ServiceStream::new("prod", "audit")
}

/// The generated registries, plus two sealed files whose newest record is
/// in the same second (14), `audit` first by its lower sequence:
///
/// - seq 8, `prod/audit`: seconds 13 and 14, `who`;
/// - seq 9, `prod/orders`: seconds 12 to 14, 1,500 records each with its
///   own `req.id` (a field of high class), a `label` with non-ASCII text on
///   one of them, and the route `/orders`.
fn with_orders() -> (TenantRegistries, PathBuf) {
    let (mut tr, remote_dir) = generated();
    let mut records = Vec::new();
    for i in 0..1_500u64 {
        let mut attributes = vec![
            ("req.id", s(&format!("r{i:04}"))),
            ("http.route", s("/orders")),
        ];
        if i == 7 {
            attributes.push(("label", s("Ünïcode-Größe")));
        }
        records.push(rec(12 + i % 3, attributes));
    }
    install_sealed(
        &mut tr,
        &audit(),
        8,
        vec![vec![
            rec(13, vec![("who", s("a"))]),
            rec(14, vec![("who", s("b"))]),
        ]],
    );
    install_sealed(&mut tr, &orders(), 9, vec![records]);
    (tr, remote_dir)
}

/// What a plain scan of the files finds, read with `rows` (proven against
/// the existing request): per file (by its id's file stem), the seconds of
/// its records and every value of every key of its records, keys as `where`
/// names them.
/// One file as scanned: the seconds of its oldest and newest record, and
/// its records' values as `(key, value)`.
type ScannedFile = (u64, u64, Vec<(String, String)>);

#[derive(Default)]
struct Scanned {
    files: BTreeMap<String, ScannedFile>,
}

async fn plain_scan(handler: &LogsOpsHandler) -> Scanned {
    let body = json!({"op": "rows", "query": {"after": T, "before": T + 100}, "limit": 500});
    let mut scanned = Scanned::default();
    let mut next: Option<Value> = None;
    for _ in 0..100 {
        let mut call = body.clone();
        if let Some(n) = &next {
            call["next"] = n.clone();
        }
        let v = answer(handler, call).await.unwrap();
        for row in v["rows"].as_array().unwrap() {
            let file = row["id"]
                .as_str()
                .unwrap()
                .split(':')
                .nth(1)
                .unwrap()
                .to_string();
            let second = row["t"].as_str().unwrap().parse::<u64>().unwrap() / NS;
            let entry = scanned
                .files
                .entry(file)
                .or_insert((second, second, Vec::new()));
            entry.0 = entry.0.min(second);
            entry.1 = entry.1.max(second);
            let resource = &v["resources"][row["resource"].as_u64().unwrap() as usize];
            for pair in resource.as_array().unwrap() {
                let key = format!("resource.attributes.{}", pair[0].as_str().unwrap());
                entry.2.push((key, pair[1].as_str().unwrap().to_string()));
            }
            if let Some(body) = row["body"].as_str() {
                entry.2.push(("body".to_string(), body.to_string()));
            }
            for pair in row["fields"].as_array().unwrap() {
                let key = pair[0].as_str().unwrap().to_string();
                entry.2.push((key, pair[1].as_str().unwrap().to_string()));
            }
        }
        if v["status"]["complete"] == true {
            return scanned;
        }
        next = Some(v["status"]["next"].clone());
    }
    panic!("the scan did not end");
}

impl Scanned {
    /// The values of `key` containing `term` without case, in the order of
    /// `suggest`: files reaching into `window` newest first (by their newest
    /// second in it), each file's values by bytes, each value once; at most
    /// `limit`, and whether more matched.
    fn suggest(
        &self,
        window: (u64, u64),
        key: &str,
        term: &str,
        limit: usize,
    ) -> (Vec<String>, bool) {
        let mut files: Vec<(u64, Vec<&str>)> = Vec::new();
        for (min, max, pairs) in self.files.values() {
            if *max < window.0 || *min >= window.1 {
                continue;
            }
            let mut values: Vec<&str> = Vec::new();
            for (k, v) in pairs {
                if k == key && v.to_lowercase().contains(&term.to_lowercase()) {
                    values.push(v);
                }
            }
            values.sort();
            values.dedup();
            files.push(((*max).min(window.1 - 1), values));
        }
        // A stable sort: files of one second stay in the order of their
        // stems, which is the order of their identities here (one machine,
        // instance and pipeline; sequences zero-padded).
        files.sort_by_key(|file| std::cmp::Reverse(file.0));
        let mut out: Vec<String> = Vec::new();
        for (_, values) in files {
            for v in values {
                if !out.iter().any(|seen| seen == v) {
                    out.push(v.to_string());
                }
            }
        }
        let truncated = out.len() > limit;
        out.truncate(limit);
        (out, truncated)
    }
}

fn suggest_fingerprint(window: (u64, u64), key: &str, term: &str, limit: usize) -> String {
    super::super::wire::fingerprint(&json!([window.0, window.1, "default", key, term, limit]))
}

/// The answer of a complete call: `values`, `truncated` and a status that
/// covers the window.
fn complete(values: Vec<String>, truncated: bool, window: (u64, u64), issues: Value) -> Value {
    json!({
        "values": values,
        "truncated": truncated,
        "status": {"complete": true, "covered": {"after": window.0, "before": window.1},
                   "remaining": {"files": 0, "bytes": 0}, "settled_before": 0, "searched": [],
                   "issues": issues, "took_ms": 0},
    })
}

// The values of a key are those a plain scan of the same files finds, in
// newest-first order: low, mid and high class fields, the body and a
// resource attribute, sealed files, chunks and a write-ahead tail, a file
// reaching into a narrower window with all its values, a key no file has,
// terms with upper case and non-ASCII text, and a list cut at its limit.
#[tokio::test]
async fn suggest_lists_what_a_plain_scan_of_the_files_finds() {
    let handler = ops_handler(with_orders().0, None);
    let scanned = plain_scan(&handler).await;
    assert_eq!(scanned.files.len(), 6, "the files without remote storage");

    let whole = (T, T + 100);
    // (window, key, term, limit)
    type Case<'a> = ((u64, u64), &'a str, &'a str, usize);
    let cases: HashMap<&str, Case> = HashMap::from([
        ("every route", (whole, "attributes.http.route", "", 50)),
        (
            "a term in upper case",
            (whole, "attributes.http.route", "/CA", 50),
        ),
        ("non-ASCII text", (whole, "attributes.label", "ÜNÏ", 50)),
        (
            "a field of high class, cut at the limit",
            (whole, "attributes.req.id", "7", 50),
        ),
        (
            "a field of high class, whole",
            (whole, "attributes.req.id", "r14", 200),
        ),
        ("the body", (whole, "body", "MESS", 50)),
        (
            "the service",
            (whole, "resource.attributes.service.name", "", 50),
        ),
        ("only in a tail", (whole, "attributes.tail.only", "", 50)),
        ("in chunks", (whole, "attributes.retry", "", 50)),
        (
            "a narrower window",
            ((T + 20, T + 45), "attributes.user.id", "", 50),
        ),
        ("no file has the key", (whole, "attributes.nope", "", 50)),
        (
            "nothing matches",
            (whole, "attributes.http.route", "zzz", 50),
        ),
    ]);
    for (name, (window, key, term, limit)) in cases {
        let (values, truncated) = scanned.suggest(window, key, term, limit);
        if name != "no file has the key" && name != "nothing matches" {
            assert!(!values.is_empty(), "{name}: the case finds values");
        }
        let body = json!({"op": "suggest", "after": window.0, "before": window.1,
                          "key": key, "term": term, "limit": limit});
        let got = answer(&handler, body).await;
        assert_eq!(
            got,
            Ok(complete(values, truncated, window, json!([]))),
            "{name}"
        );
    }

    // The order spelled out: the newest file's values first.
    let body = json!({"op": "suggest", "after": T, "before": T + 100,
                      "key": "attributes.http.route"});
    let got = answer(&handler, body).await.unwrap();
    assert_eq!(got["values"], json!(["/cart", "/orders", "/pay"]));
}

// `level` is the fixed list filtered by the term, read from no file; the id
// columns have no completion and are refused.
#[tokio::test]
async fn level_is_a_fixed_list_and_ids_have_no_completion() {
    let handler = ops_handler(registries(), None);
    let cases: HashMap<&str, Vec<&str>> = HashMap::from([
        (
            "",
            vec![
                "trace", "debug", "info", "warn", "error", "fatal", "unknown",
            ],
        ),
        ("ER", vec!["error"]),
        ("zzz", vec![]),
    ]);
    for (term, expected) in cases {
        let body = json!({"op": "suggest", "after": T, "before": T + 100, "key": "level",
                          "term": term});
        let expected: Vec<String> = expected.into_iter().map(String::from).collect();
        let got = answer(&handler, body).await;
        assert_eq!(
            got,
            Ok(complete(expected, false, (T, T + 100), json!([]))),
            "{term:?}"
        );
    }

    for key in ["trace_id", "span_id"] {
        let body = json!({"op": "suggest", "after": T, "before": T + 100, "key": key});
        let got = answer(&handler, body).await;
        assert_eq!(
            got,
            Err(refusal(
                "key_not_allowed",
                "/key",
                &format!("`{key}` has no completion")
            )),
            "{key}"
        );
    }
}

/// The parts of a question asked with `body` until complete: per call the
/// covered part (from `T`), its values and `complete`. Each call must cover
/// a part below the one before, and the walk ends within 20 calls.
async fn parts(handler: &LogsOpsHandler, body: Value) -> Vec<(u64, u64, Vec<String>, bool)> {
    let mut out = Vec::new();
    let mut next: Option<Value> = None;
    let mut below = u64::MAX;
    for _ in 0..20 {
        let mut call = body.clone();
        if let Some(n) = &next {
            call["next"] = n.clone();
        }
        let v = answer(handler, call).await.unwrap();
        let status = &v["status"];
        let after = status["covered"]["after"].as_u64().unwrap();
        assert!(after < below, "the walk did not move: {status}");
        below = after;
        let mut values = Vec::new();
        for value in v["values"].as_array().unwrap() {
            values.push(value.as_str().unwrap().to_string());
        }
        let complete = status["complete"] == true;
        let budget = status["issues"].to_string().contains("\"budget\"");
        assert_eq!(budget, !complete, "a part that stopped early says so");
        out.push((
            after - T,
            status["covered"]["before"].as_u64().unwrap() - T,
            values,
            complete,
        ));
        if complete {
            assert!(status.get("next").is_none());
            return out;
        }
        assert_eq!(status["next"]["op"], "suggest");
        next = Some(status["next"].clone());
    }
    panic!("the walk did not end");
}

/// The values of the parts in order, each once.
fn union(parts: &[(u64, u64, Vec<String>, bool)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, _, values, _) in parts {
        for v in values {
            if !out.contains(v) {
                out.push(v.clone());
            }
        }
    }
    out
}

// With no time each call reads the files of the newest second of its part
// and stops: the parts cover the window from the top without gap or
// overlap, and their values, in order, are the values of one call. A file
// stopped inside is read again by the next part.
#[tokio::test]
async fn under_a_tiny_deadline_the_parts_of_a_question_join() {
    let whole_handler = ops_handler(with_orders().0, None);
    for (key, term) in [
        ("attributes.http.route", ""),
        ("resource.attributes.service.name", ""),
        ("attributes.req.id", "r14"),
    ] {
        let body = json!({"op": "suggest", "after": T, "before": T + 100, "key": key,
                          "term": term, "limit": 200});
        let whole = answer(&whole_handler, body.clone()).await.unwrap();
        let tiny = ops_handler(with_orders().0, None).with_suggest_deadline(Duration::ZERO);
        let first = answer(&tiny, body.clone()).await.unwrap();
        let mut next = first["status"]["next"].clone();
        next["files"] = json!(0);
        let query = suggest_fingerprint((T, T + 100), key, term, 200);
        assert_eq!(
            next,
            json!({"v": 1, "op": "suggest", "query": query, "before": T + 32, "files": 0}),
            "{key}"
        );
        let got = parts(&tiny, body.clone()).await;
        let mut covered = Vec::new();
        for (after, before, _, _) in &got {
            covered.push((*after, *before));
        }
        // One part per newest second: payments (44), the unnamed stream
        // (31), cart (29), audit and orders (14), checkout (9).
        assert_eq!(
            covered,
            [(32, 100), (30, 32), (15, 30), (10, 15), (0, 10)],
            "{key}"
        );
        assert_eq!(json!(union(&got)), whole["values"], "{key}");
    }

    // A file stopped inside: the deadline passes at the 1,024th value of
    // orders' `req.id`, before any value with `r14`. Its second is not
    // covered, though audit, of the same second, was read; the next part,
    // which starts at that second, reads orders whole.
    let stopped = ops_handler(with_orders().0, None).with_suggest_after_values(1);
    let body = json!({"op": "suggest", "after": T, "before": T + 100,
                      "key": "attributes.req.id", "term": "r14", "limit": 200});
    let got = parts(&stopped, body.clone()).await;
    let mut shape = Vec::new();
    for (after, before, values, complete) in &got {
        shape.push((*after, *before, values.len(), *complete));
    }
    assert_eq!(shape, [(15, 100, 0, false), (0, 15, 100, true)]);
    let whole = answer(&whole_handler, body).await.unwrap();
    assert_eq!(json!(union(&got)), whole["values"]);
}

// A full list is final: once a further match is seen and its file read, no
// later file can enter, so the call covers the whole window.
#[tokio::test]
async fn a_full_list_covers_the_whole_window() {
    let handler = ops_handler(with_orders().0, None);
    let body = json!({"op": "suggest", "after": T, "before": T + 100,
                      "key": "attributes.http.route", "limit": 1});
    let got = answer(&handler, body).await;
    assert_eq!(
        got,
        Ok(complete(
            vec!["/cart".to_string()],
            true,
            (T, T + 100),
            json!([])
        ))
    );
}

// Files in remote storage are not fetched: the answer says so, once, and
// lists what the local files hold. A value over 256 bytes is listed cut.
#[tokio::test]
async fn remote_files_are_said_and_long_values_are_listed_cut() {
    let (tr, remote_dir) = generated();
    let handler = ops_handler(tr, Some(&remote_dir));
    let body = json!({"op": "suggest", "after": T, "before": T + 100, "key": "attributes.old"});
    let got = answer(&handler, body).await;
    let issues = json!([{"kind": "remote_unavailable", "files": 1,
                         "detail": "files in remote storage are not fetched for this operation"}]);
    assert_eq!(got, Ok(complete(Vec::new(), false, (T, T + 100), issues)));

    let mut tr = registries();
    let long = "é".repeat(200);
    install_sealed(
        &mut tr,
        &checkout(),
        1,
        vec![vec![
            rec(1, vec![("v", s(&format!("{long}a")))]),
            rec(2, vec![("v", s(&format!("{long}b")))]),
            rec(3, vec![("v", s("short"))]),
        ]],
    );
    let handler = ops_handler(tr, None);
    let body = json!({"op": "suggest", "after": T, "before": T + 100, "key": "attributes.v"});
    let got = answer(&handler, body).await.unwrap();
    // 128 two-byte characters: 256 bytes.
    let head = "é".repeat(128);
    assert_eq!(got["values"], json!(["short", head]));
    assert_eq!(got["cut"], json!([1]));
    assert_eq!(got["status"]["complete"], true);
}
