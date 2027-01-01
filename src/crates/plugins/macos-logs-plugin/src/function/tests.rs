// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls over a log in memory.

use std::{
    cell::Cell,
    collections::BTreeSet,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};

use serde_json::json;

use super::*;
use crate::{
    fake::{FakeLog, FakeRecord, SECOND, START, entry},
    log_store::{Entry, Kind},
};

/// A time long after all entries: the window of a request is in the past.
const LATER: u64 = START + 1_000_000 * SECOND;

fn ask_at(logs: &MacosLogs<FakeLog>, now_usec: u64, request: &Value) -> Value {
    let deadline = Instant::now() + Duration::from_secs(600);
    let at_deadline = || deadline;
    let mut ignore = |_, _| {};
    let mut control = Control::new(&at_deadline, &|| false, &mut ignore);
    serde_json::to_value(logs.query(request, now_usec, &mut control)).unwrap()
}

fn ask(logs: &MacosLogs<FakeLog>, request: Value) -> Value {
    ask_at(logs, LATER, &within(request, 0, 100))
}

/// The request with a window in seconds after [`START`].
fn within(mut request: Value, after: u64, before: u64) -> Value {
    request["after"] = (START / SECOND + after).into();
    request["before"] = (START / SECOND + before).into();
    request
}

/// The values of a column, in the order of the rows.
fn shown(answer: &Value, column: &str) -> Vec<String> {
    let index = answer["columns"][column]["index"].as_u64().unwrap() as usize;
    let rows = answer["data"].as_array().unwrap();
    let text = |row: &Value| match &row[index] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    rows.iter().map(text).collect()
}

fn options(answer: &Value, field: &str) -> Vec<(String, u64)> {
    let facets = answer["facets"].as_array().unwrap();
    let facet = facets.iter().find(|one| one["id"] == field).unwrap();
    let option = |one: &Value| {
        let count = one["count"].as_u64().unwrap();
        (one["id"].as_str().unwrap().to_owned(), count)
    };
    let options = facet["options"].as_array().unwrap();
    options.iter().map(option).collect()
}

fn looked_at(logs: &MacosLogs<FakeLog>) -> usize {
    logs.store.seen.looked_at.swap(0, Relaxed)
}

fn with(record: FakeRecord, change: impl FnOnce(&mut Entry)) -> FakeRecord {
    let mut record = record;
    change(&mut record.entry);
    record
}

/// One entry of each kind, a second apart.
fn small() -> MacosLogs<FakeLog> {
    MacosLogs::new(FakeLog::new([
        entry(1000),
        with(entry(2000), |one| {
            one.process = "launchd".into();
            one.level = 3;
        }),
        with(entry(3000), |one| one.kind = Kind::Activity),
        with(entry(4000), |one| {
            one.kind = Kind::Signpost;
            one.signpost_name = "load".into();
            one.signpost_type = 3;
        }),
        with(entry(5000), |one| one.kind = Kind::Boundary),
    ]))
}

/// So many entries of `app`, and one of `rare` at the start.
fn long(entries: u64, milliseconds_apart: u64) -> MacosLogs<FakeLog> {
    let rare = with(entry(0), |one| one.process = "rare".into());
    let others = (1..entries).map(|index| entry(index * milliseconds_apart));
    MacosLogs::new(FakeLog::new(std::iter::once(rare).chain(others)))
}

#[test]
fn a_row_has_the_values_of_its_entry() {
    let logs = small();
    let answer = ask(&logs, json!({"last": 4}));
    assert_eq!(answer["status"], 200);
    assert_eq!(answer["partial"], false);
    assert_eq!(
        shown(&answer, "MESSAGE"),
        [
            "message 5000",
            "message 4000",
            "message 3000",
            "message 2000"
        ]
    );
    assert_eq!(
        shown(&answer, "ENTRY_TYPE"),
        ["Boundary", "Signpost", "Activity", "Log"]
    );
    assert_eq!(
        shown(&answer, "LEVEL"),
        ["Undefined", "Undefined", "Undefined", "Notice"]
    );
    assert_eq!(shown(&answer, "PID"), ["null", "42", "42", "42"]);
    assert_eq!(answer["data"][3][1]["severity"], "notice");
    assert_eq!(answer["items"]["matched"], 5);
    assert_eq!(answer["versions"]["sources"], 1);
    assert_eq!(answer["last_modified"], START + 5 * SECOND);
    // only the rows of the page cost a text
    assert_eq!(logs.store.seen.texts_made.load(Relaxed), 4);
}

#[test]
fn columns_and_filters_are_those_that_users_know() {
    let answer = ask(&small(), json!({}));
    let columns = answer["columns"].as_object().unwrap();
    let names: Vec<&String> = columns.keys().collect();
    let expected = "timestamp rowOptions MESSAGE LEVEL PROCESS PID SENDER SUBSYSTEM CATEGORY ENTRY_TYPE STORE_CATEGORY \
                    THREAD_ID ACTIVITY_ID PARENT_ACTIVITY_ID FORMAT_STRING COMPONENT_COUNT SIGNPOST_ID SIGNPOST_NAME \
                    SIGNPOST_TYPE";
    assert_eq!(names, expected.split_whitespace().collect::<Vec<_>>());
    let visible = columns.iter().filter(|(_, one)| one["visible"] == true);
    let visible: Vec<&String> = visible.map(|(name, _)| name).collect();
    assert_eq!(
        visible,
        [
            "timestamp",
            "MESSAGE",
            "LEVEL",
            "PROCESS",
            "SENDER",
            "SUBSYSTEM",
            "CATEGORY"
        ]
    );
    assert_eq!(columns["PID"]["filter"], "none");
    assert_eq!(answer["facets"].as_array().unwrap().len(), FACETS.len());
    assert_eq!(
        options(&answer, "PROCESS"),
        [("app", 3), ("launchd", 1)].map(|(name, count)| (name.to_owned(), count))
    );
    // without `slice`: by the number of rows, and with the rows that have no value
    let answer = ask(&small(), json!({"slice": false}));
    assert_eq!(
        options(&answer, "PROCESS"),
        [("app", 3), ("-", 1), ("launchd", 1)].map(|(name, count)| (name.to_owned(), count))
    );
    assert_eq!(answer["histogram"]["id"], "LEVEL");
}

#[test]
fn the_source_is_shown_and_selected_as_users_know_it() {
    let logs = small();
    let info = ask(&logs, json!({"info": true}));
    let param = &info["required_params"][0];
    assert_eq!(param["name"], "macOS Log Sources");
    assert_eq!(
        param["options"],
        json!([{
            "id": "all",
            "name": "macOS unified log",
            "info": "Native macOS unified log store queried through Apple's OSLog framework.",
            "pill": "native",
            "default_selected": true,
        }])
    );
    let params = info["accepted_params"].as_array().unwrap();
    assert!(params.contains(&json!("slice")));
    for (source, rows) in [
        ("all", 5),
        ("ALL", 5),
        ("System", 5),
        ("macos-unified-log", 5),
        ("macos*", 5),
        ("other", 0),
    ] {
        let request = json!({"selections": {"__logs_sources": [source]}});
        let answer = ask(&logs, request);
        assert_eq!(answer["status"], 200);
        assert_eq!(answer["data"].as_array().unwrap().len(), rows, "{source}");
    }
}

#[test]
fn a_search_looks_at_all_fields() {
    let logs = small();
    for (query, found) in [
        ("MESSAGE 2000", vec!["message 2000"]),
        ("LAUNCH*", vec!["message 2000"]),
        ("message %d|!42", vec![]),
        ("signpost", vec!["message 4000"]),
        ("!libapp", vec!["message 5000"]),
        ("nowhere", vec![]),
    ] {
        let answer = ask(&logs, json!({ "query": query }));
        assert_eq!(shown(&answer, "MESSAGE"), found, "{query}");
    }
}

/// What an answer says about the entries, without what it says about the query. Rows of the same microsecond are shown one
/// apart, which depends on the rows that the store left out: so their times are not compared.
fn essence(answer: &Value) -> Value {
    json!([
        shown(answer, "MESSAGE"),
        shown(answer, "LEVEL"),
        answer["items"]["matched"],
        answer["histogram"]["chart"]["result"],
        answer["partial"]
    ])
}

#[test]
fn all_ways_to_read_find_the_same_rows() {
    // two bursts of a tenth of a second, each with more than a step may hold
    let times = (0..80_000).map(|index| 2_000 + index / 400 + index / 40_000 * 5_000);
    let records = times.enumerate().map(|(index, time)| {
        with(entry(time), |one| {
            one.message = format!("number {index}");
            one.level = (index % 5) as isize + 1;
        })
    });
    let logs = MacosLogs::new(FakeLog::new(records));
    for direction in ["backward", "forward"] {
        for selections in [json!({}), json!({"LEVEL": ["Error", "Fault"]})] {
            let request = json!({"direction": direction, "selections": selections, "last": 50});
            let request = within(request, 1, 15);
            let past = ask_at(&logs, LATER, &request);
            let now = ask_at(&logs, START + 15 * SECOND, &request);
            assert_eq!(essence(&past), essence(&now));
            let mut whole = request.clone();
            whole["slice"] = false.into();
            assert_eq!(essence(&past), essence(&ask_at(&logs, LATER, &whole)));
            logs.store.refuses_conditions.store(true, Relaxed);
            assert_eq!(essence(&past), essence(&ask_at(&logs, LATER, &request)));
            logs.store.refuses_conditions.store(false, Relaxed);
            assert!(past["items"]["matched"].as_u64().unwrap() > 10_000);
        }
    }
}

#[test]
fn a_window_of_the_past_costs_only_its_own_entries() {
    let logs = long(100_000, 10);
    for direction in ["backward", "forward"] {
        let request = within(json!({ "direction": direction }), 100, 109);
        let answer = ask_at(&logs, LATER, &request);
        assert_eq!(answer["items"]["matched"], 1000, "{direction}");
        let cost = looked_at(&logs);
        assert!(cost < 1100, "{direction} {cost}");
    }
    assert_eq!(logs.store.seen.backward_reads.load(Relaxed), 0);

    // the newest entries are read backward, without steps
    let request = within(json!({}), 991, 1000);
    let answer = ask_at(&logs, START + 1000 * SECOND, &request);
    assert_eq!(answer["items"]["matched"], 900);
    assert_eq!(logs.store.seen.backward_reads.load(Relaxed), 1);
}

#[test]
fn a_filter_without_a_match_ends_with_the_window() {
    let logs = long(100_000, 10);
    for now in [LATER, START + 109 * SECOND] {
        for direction in ["backward", "forward"] {
            for process in ["nobody", "rare"] {
                let request = json!({"direction": direction, "selections": {"PROCESS": [process]}});
                let answer = ask_at(&logs, now, &within(request, 100, 109));
                assert_eq!(answer["items"]["matched"], 0);
                let cost = looked_at(&logs);
                assert!(cost < 1100, "{direction} {process} {cost}");
            }
        }
    }
}

#[test]
fn a_filter_lists_the_values_of_earlier_calls() {
    let logs = small();
    ask(&logs, json!({}));
    let request = json!({"selections": {"PROCESS": ["launchd"]}});
    let counts = |answer: &Value| options(answer, "PROCESS");
    let listed = [("launchd".to_owned(), 1), ("app".to_owned(), 0)];
    let mut found = counts(&ask(&logs, request.clone()));
    found.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    assert_eq!(found, listed);
    assert_eq!(counts(&ask(&small(), request)), listed[..1]);
}

#[test]
fn pages_have_every_row_once() {
    // ten entries share each time
    let records = (0..3000_u64).map(|index| {
        with(entry(index / 10 * 7), |one| {
            one.message = format!("number {index}");
        })
    });
    let logs = MacosLogs::new(FakeLog::new(records));
    for direction in ["backward", "forward"] {
        let mut request = json!({"direction": direction, "last": 300, "data_only": true});
        let mut seen = Vec::new();
        for _ in 0..30 {
            let answer = ask(&logs, request.clone());
            let times = shown(&answer, "timestamp");
            let next = match direction {
                "backward" => times.last(),
                _ => times.first(),
            };
            let Some(next) = next else { break };
            request["anchor"] = next.parse::<u64>().unwrap().into();
            seen.extend(shown(&answer, "MESSAGE"));
        }
        assert_eq!(seen.len(), 3000, "{direction}");
        assert_eq!(seen.iter().collect::<BTreeSet<_>>().len(), 3000);
    }
}

#[test]
fn a_page_of_data_reads_little_of_the_window() {
    let logs = long(100_000, 10);
    for now in [LATER, START + 1000 * SECOND] {
        let request = within(json!({"data_only": true, "last": 20}), 0, 1000);
        let answer = ask_at(&logs, now, &request);
        assert_eq!(shown(&answer, "MESSAGE").len(), 20);
        let cost = looked_at(&logs);
        assert!(cost < 1000, "{cost}");
    }
}

#[test]
fn live_tail_gets_what_is_new() {
    let logs = small();
    let now = START + 6 * SECOND;
    let first = ask_at(&logs, now, &within(json!({}), 0, 6));
    let seen = first["last_modified"].as_u64().unwrap();
    let tail = json!({"data_only": true, "tail": true, "delta": true, "anchor": seen, "if_modified_since": seen});
    let ask_tail = || ask_at(&logs, now + SECOND, &within(tail.clone(), 0, 7));
    assert_eq!(ask_tail()["status"], 304);
    logs.store.add([entry(5500), entry(6000)]);
    let news = ask_tail();
    assert_eq!(shown(&news, "MESSAGE"), ["message 6000", "message 5500"]);
    assert_eq!(news["items_delta"]["matched"], 2);
}

/// Asks with a deadline that passes, or a user who leaves, after so many looks. Returns the looks that were needed.
fn ask_until(
    logs: &MacosLogs<FakeLog>,
    request: &Value,
    looks: usize,
    is_left: bool,
) -> (Answer, usize) {
    let seen = Cell::new(0);
    let past = Instant::now();
    let later = past + Duration::from_secs(600);
    let is_over = || {
        seen.set(seen.get() + 1);
        seen.get() > looks
    };
    let deadline = || if !is_left && is_over() { past } else { later };
    let is_cancelled = || is_left && is_over();
    let mut ignore = |_, _| {};
    let mut control = Control::new(&deadline, &is_cancelled, &mut ignore);
    let answer = logs.query(request, LATER, &mut control);
    (answer, seen.get())
}

#[test]
fn a_query_ends_soon_when_its_time_is_over_or_nobody_waits() {
    let logs = long(100_000, 1);
    for selections in [
        json!({}),
        json!({"PROCESS": ["app"]}),
        json!({"CATEGORY": ["-"]}),
    ] {
        for direction in ["backward", "forward"] {
            let request = json!({"direction": direction, "selections": selections});
            let request = within(request, 0, 100);
            // while it skips, holds or shows entries
            for looks in [1, 5, 40, 200] {
                let (answer, _) = ask_until(&logs, &request, looks, true);
                assert_eq!(answer.status(), 499);
                assert!(looked_at(&logs) <= (looks + 1) * 64);

                let (answer, needed) = ask_until(&logs, &request, looks, false);
                let answer = serde_json::to_value(answer).unwrap();
                assert_eq!(answer["partial"], true);
                assert_eq!(answer["message"]["status"], "warning");
                assert_eq!(needed, looks + 1);
                assert!(looked_at(&logs) <= (looks + 1) * 64);
            }
        }
    }
}

#[test]
fn an_answer_whose_time_ran_out_has_the_newest_rows() {
    let logs = long(100_000, 1);
    let request = within(json!({"last": 2}), 0, 99);
    let (answer, _) = ask_until(&logs, &request, 300, false);
    let answer = serde_json::to_value(answer).unwrap();
    assert_eq!(answer["partial"], true);
    assert_eq!(
        shown(&answer, "MESSAGE"),
        ["message 99999", "message 99998"]
    );
}

#[test]
fn progress_grows_to_the_end() {
    let logs = long(100_000, 1);
    let deadline = Instant::now() + Duration::from_secs(600);
    let at_deadline = || deadline;
    let mut all_progress = Vec::new();
    let mut on_progress = |done, all| all_progress.push((done, all));
    let mut control = Control::new(&at_deadline, &|| false, &mut on_progress);
    logs.query(&within(json!({}), 0, 99), LATER, &mut control);
    assert_eq!(all_progress[0], (0, 10_000));
    assert!(all_progress.is_sorted());
}

#[test]
fn a_store_that_fails_is_an_error_or_a_partial_answer() {
    let logs = small();
    logs.store.breaks_after.store(3, Relaxed);
    let answer = ask_at(&logs, START + 6 * SECOND, &within(json!({}), 0, 6));
    assert_eq!(answer["partial"], true);
    assert_eq!(answer["data"].as_array().unwrap().len(), 3);

    logs.store.cannot_open.store(true, Relaxed);
    let answer = ask(&logs, json!({}));
    assert_eq!(answer["status"], 500);
    assert_eq!(
        answer["errorMessage"],
        "failed to open macOS unified log store"
    );
}

#[test]
fn words_ask_as_json_does() {
    let logs = small();
    let deadline = Instant::now() + Duration::from_secs(600);
    let at_deadline = || deadline;
    let answer = |words: &[&str], payload: Option<&[u8]>| {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let mut ignore = |_, _| {};
        let mut control = Control::new(&at_deadline, &|| false, &mut ignore);
        logs.answer(&words, payload, &mut control)
    };
    let window = [
        format!("after:{}", START / SECOND),
        format!("before:{}", START / SECOND + 100),
    ];
    let found = answer(&[&window[0], &window[1], "PROCESS:launchd"], None);
    let body: Value = serde_json::from_slice(&found.body).unwrap();
    assert_eq!(shown(&body, "MESSAGE"), ["message 2000"]);

    let help = answer(&["help"], None);
    assert!(help.is_text);
    assert!(String::from_utf8(help.body).unwrap().contains("slice:true"));
    assert_eq!(answer(&[], Some(b"{")).status, 400);
}
