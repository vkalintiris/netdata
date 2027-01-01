// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls over an event log in memory.

use std::sync::atomic::Ordering::Relaxed;

use serde_json::json;

use super::*;
use crate::{
    event_log::Event,
    fake::{FakeLog, SECOND, START, SYSTEM, event},
};

const AFTER: u64 = START / SECOND - 100;
const BEFORE: u64 = START / SECOND + 1000;

fn ask(function: &WindowsEvents<FakeLog>, request: Value) -> Value {
    let payload = request.to_string();
    let answer = function.answer(&Call::of(NAME, &[], Some(payload.as_bytes())));
    let body: Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(body["status"], answer.status);
    body
}

/// The request with a window that has all events.
fn all(mut request: Value) -> Value {
    request["after"] = AFTER.into();
    request["before"] = BEFORE.into();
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

fn two_channels() -> FakeLog {
    let error = Event {
        level: 2,
        task: 1,
        user: SYSTEM.into(),
        ..event(3)
    };
    FakeLog::new(&[
        ("System", vec![event(1), error]),
        ("Netdata/Daemon", vec![event(2), event(4)]),
    ])
}

#[test]
fn rows_of_all_channels_come_by_time_with_names_and_messages() {
    let function = WindowsEvents::new(two_channels());
    let answer = ask(&function, all(json!({"last": 3})));
    assert_eq!(answer["partial"], false);
    assert_eq!(
        shown(&answer, "Channel"),
        ["Netdata/Daemon", "System", "Netdata/Daemon"]
    );
    assert_eq!(
        shown(&answer, "Level"),
        ["Information", "Error", "Information"]
    );
    assert_eq!(shown(&answer, "Task"), ["None", "Logon", "None"]);
    assert_eq!(shown(&answer, "UserAccount"), ["null", "SYSTEM", "null"]);
    assert_eq!(
        shown(&answer, "Message")[1],
        "Test says \"2\"\n\nRelated event data:\n  <Data>value2</Data>"
    );
    assert!(shown(&answer, "XML")[1].starts_with("<Event>"));
    let row = &answer["data"][1];
    assert_eq!(row[1]["severity"], "critical");
    assert_eq!(answer["items"]["matched"], 4);
    // only the rows of the page cost a text
    assert_eq!(function.event_log.texts_made.load(Relaxed), 3);
}

#[test]
fn columns_and_filters_are_those_that_users_know() {
    let function = WindowsEvents::new(two_channels());
    let answer = ask(&function, all(json!({})));
    let columns: Vec<_> = answer["columns"].as_object().unwrap().keys().collect();
    assert_eq!(
        columns,
        [
            "timestamp",
            "rowOptions",
            "Computer",
            "Channel",
            "Provider",
            "UserAccount",
            "UserDomain",
            "UserSID",
            "EventID",
            "EventsAPI",
            "Level",
            "LevelID",
            "ProcessID",
            "ThreadID",
            "Task",
            "TaskID",
            "Opcode",
            "OpcodeID",
            "Keywords",
            "KeywordsID",
            "Message",
            "XML",
            "ProviderGUID",
            "ActivityID",
            "RelatedActivityID",
            "Qualifiers",
            "EventRecordID",
            "Version"
        ]
    );
    let facets = answer["facets"].as_array().unwrap();
    assert_eq!(facets.len(), FACETS.len());
    let level = facets.iter().find(|one| one["id"] == "Level").unwrap();
    assert_eq!(level["options"][0]["id"], "Information");
    assert_eq!(level["options"][0]["count"], 3);
    assert_eq!(answer["histogram"]["id"], "Level");
    assert_eq!(
        answer["columns"]["XML"]["value_options"]["transform"],
        "xml"
    );
}

#[test]
fn a_filter_and_a_search_select_rows() {
    let function = WindowsEvents::new(two_channels());
    let filtered = ask(&function, all(json!({"selections": {"Level": ["Error"]}})));
    assert_eq!(shown(&filtered, "EventRecordID"), ["2"]);

    for (query, records) in [
        ("SAYS \"1", vec!["1", "1"]),
        ("value2", vec!["2", "2"]),
        ("system", vec!["2", "1"]),
        ("!system", vec!["2", "1"]),
        ("nowhere", vec![]),
    ] {
        let found = ask(&function, all(json!({ "query": query })));
        assert_eq!(shown(&found, "EventRecordID"), records, "{query}");
    }
}

#[test]
fn channels_are_selected_by_name_and_group() {
    let function = WindowsEvents::new(two_channels());
    for (source, rows) in [
        ("System", 2),
        ("All", 4),
        ("All-Forwarded", 0),
        ("All-Operational", 4),
    ] {
        let request = json!({"selections": {"__logs_sources": [source]}});
        let answer = ask(&function, all(request));
        assert_eq!(answer["data"].as_array().unwrap().len(), rows, "{source}");
    }
    let info = ask(&function, json!({"info": true}));
    let param = &info["required_params"][0];
    assert_eq!(param["name"], "Event Channels");
    let options = param["options"].as_array().unwrap();
    let ids: Vec<_> = options
        .iter()
        .map(|one| one["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "All",
            "All-Operational",
            "All-Windows",
            "All-Enabled",
            "All-In-Overwrite-Mode",
            "Netdata/Daemon",
            "System"
        ]
    );
    let text = options[0]["info"].as_str().unwrap();
    assert!(text.starts_with("2 channels, total size 136"), "{text}");
    assert!(
        text.ends_with("having 4 entries, last entry at 2023-11-14T22:13:24Z"),
        "{text}"
    );
}

#[test]
fn live_tail_finds_events_that_came_after_the_channels_were_listed() {
    let function = WindowsEvents::new(two_channels());
    let first = ask(&function, all(json!({})));
    let seen = first["last_modified"].as_u64().unwrap();
    let tail = json!({"data_only": true, "tail": true, "anchor": seen, "if_modified_since": seen, "direction": "forward"});
    assert_eq!(ask(&function, all(tail.clone()))["status"], 304);

    function.event_log.add("System", event(5));
    let news = ask(&function, all(tail));
    assert_eq!(shown(&news, "EventRecordID"), ["3"]);
    assert_eq!(news["last_modified"], START + 5 * SECOND);
}

#[test]
fn only_a_channel_in_order_is_left_at_the_end_of_the_window() {
    for (channel, given) in [("System", 1 + 1 + 10), ("ForwardedEvents", 101)] {
        let old = Event {
            time_usec: START - 10_000 * SECOND,
            ..event(0)
        };
        let mut events = vec![old; 100];
        events.push(event(500));
        let function = WindowsEvents::new(FakeLog::new(&[(channel, events)]));
        ask(&function, json!({"info": true}));
        let before = function.event_log.given.load(Relaxed);
        let answer = ask(&function, all(json!({})));
        assert_eq!(shown(&answer, "EventRecordID"), ["101"]);
        let log = &function.event_log;
        assert_eq!(log.given.load(Relaxed) - before, given, "{channel}");
    }
}

#[test]
fn a_clock_that_was_set_back_hides_nothing() {
    let mut events: Vec<Event> = (0..50).map(|second| event(28_000 + second)).collect();
    events.extend((0..50).map(event));
    let function = WindowsEvents::new(FakeLog::new(&[("System", events)]));
    for direction in ["forward", "backward"] {
        let answer = ask(&function, all(json!({ "direction": direction })));
        assert_eq!(answer["items"]["matched"], 50, "{direction}");
    }
}

#[test]
fn a_channel_that_breaks_leaves_a_partial_answer() {
    let log = two_channels();
    // it looks at the first event for the start of the window, and then reads it
    log.breaks_after.lock().unwrap().insert("System".into(), 2);
    let function = WindowsEvents::new(log);
    let answer = ask(&function, all(json!({})));
    assert_eq!(answer["partial"], true);
    assert_eq!(answer["message"]["status"], "warning");
    assert_eq!(answer["data"].as_array().unwrap().len(), 3);
}

#[test]
fn an_event_of_a_program_that_is_gone_keeps_its_data() {
    let log = two_channels();
    log.not_installed.lock().unwrap().push("Test".into());
    let function = WindowsEvents::new(log);
    let answer = ask(&function, all(json!({"last": 2, "query": "value2"})));
    assert_eq!(
        shown(&answer, "Message")[1],
        "Event 7 of Test.\n\nRelated event data:\n  <Data>value2</Data>"
    );
}

#[test]
fn words_ask_as_json_does() {
    let function = WindowsEvents::new(two_channels());
    let words = [
        format!("after:{AFTER}"),
        format!("before:{BEFORE}"),
        "Level:Error".into(),
    ];
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let answer = function.answer(&Call::of(NAME, &words, None));
    let body: Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(shown(&body, "EventRecordID"), ["2"]);

    let help = function.answer(&Call::of(NAME, &["help"], None));
    assert_eq!(help.format, "text/plain");
    assert!(!String::from_utf8(help.body).unwrap().contains("slice"));
    assert_eq!(
        function.answer(&Call::of(NAME, &[], Some(b"{"))).status,
        400
    );
}
