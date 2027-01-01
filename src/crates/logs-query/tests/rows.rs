// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests over a log in memory that is read row by row.

use logs_query::{
    ALL_SOURCES, Answer, ColumnStyle, Control, Direction, Field, FieldId, FieldRole, Fields,
    LogSource, LogsFunction, MAX_PAGE_ROWS, OptionOrder, Presentation, ReadWindow, Rows, Source,
    SourceFacts, run,
};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const START: u64 = 1_700_000_000_000_000;
const SECOND: u64 = 1_000_000;

const FIELDS: &[Field] = &[
    Field {
        name: "Level",
        role: FieldRole::Column,
    },
    Field {
        name: "Provider",
        role: FieldRole::Column,
    },
    Field {
        name: "Message",
        role: FieldRole::LateColumn,
    },
    Field {
        name: "Text",
        role: FieldRole::SearchOnly,
    },
];

struct Row {
    time: u64,
    level: &'static str,
    provider: String,
    text: String,
}

fn row(seconds: u64, level: &'static str, provider: &str, text: &str) -> Row {
    Row {
        time: START + seconds * SECOND,
        level,
        provider: provider.to_string(),
        text: text.to_string(),
    }
}

#[derive(Default)]
struct Log {
    /// The rows of each source, oldest first.
    sources: Vec<(&'static str, Vec<Row>)>,
    broken: Vec<&'static str>,
    rows_read: Cell<usize>,
}

impl LogSource for Log {
    type Handle = String;

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn sources(&self) -> Vec<Source> {
        self.sources
            .iter()
            .map(|(name, rows)| Source {
                name: name.to_string(),
                collections: vec!["All-Of-Test".to_string()],
                groups: if *name == "System" { 2 } else { 4 },
                facts: SourceFacts {
                    size: 1024,
                    entries: rows.len() as u64,
                    first_usec: rows.first().map(|row| row.time),
                    last_usec: rows.last().map(|row| row.time),
                },
                default_selected: *name == "System",
                disorder_usec: 0,
            })
            .collect()
    }

    fn read(
        &self,
        source: &Source,
        window: &ReadWindow,
        out: &mut Rows<'_, '_, String>,
    ) -> Result<(), String> {
        if self.broken.iter().any(|name| *name == source.name) {
            return Err("access denied".to_string());
        }
        let (_, rows) = self
            .sources
            .iter()
            .find(|(name, _)| *name == source.name)
            .unwrap();
        let mut rows: Vec<&Row> = rows
            .iter()
            .filter(|row| (window.after_usec..=window.before_usec).contains(&row.time))
            .collect();
        if window.direction == Direction::Backward {
            rows.reverse();
        }
        for row in rows {
            self.rows_read.set(self.rows_read.get() + 1);
            let mut values = vec![(FieldId(1), row.provider.as_bytes())];
            if !row.level.is_empty() {
                values.push((FieldId(0), row.level.as_bytes()));
            }
            if window.has_search {
                values.push((FieldId(3), row.text.as_bytes()));
            }
            if out.add(row.time, &values, || row.text.clone()).is_break() {
                break;
            }
        }
        Ok(())
    }

    fn complete(&self, text: String, fields: &mut Fields) {
        fields.insert("Message".to_string(), vec![text.into_bytes()]);
    }
}

struct Plain;

impl Presentation for Plain {
    fn column(&self, field: &str) -> ColumnStyle {
        ColumnStyle {
            visible: field == "Message",
            is_facet: field != "Message",
            ..ColumnStyle::default()
        }
    }

    fn option_order(&self, _field: &str) -> OptionOrder {
        OptionOrder::Count
    }

    fn lists_unset(&self) -> bool {
        true
    }
}

fn function() -> LogsFunction {
    LogsFunction {
        help: "Events of a test.".to_string(),
        source_selector_name: "Channels".to_string(),
        source_selector_help: "Select the channels".to_string(),
        source_noun: ("channel", "channels"),
        source_groups: &[("All", ALL_SOURCES), ("All-Admin", 2)],
        default_facets: vec!["Level".to_string(), "Provider".to_string()],
        default_columns: vec!["Message".to_string(), "Level".to_string()],
        default_histogram: Some("Level".to_string()),
        has_slice: false,
        filter_value: |_, value| value.as_bytes().to_vec(),
        check_field: |_| Ok(()),
        unreadable: "Failed to open the channels.",
    }
}

fn answer_with(log: &Log, request: Value, deadline: Instant, is_cancelled: bool) -> Answer {
    run(
        &function(),
        &Plain,
        log,
        &request,
        &mut Control::new(&|| deadline, &|| is_cancelled, &mut |_, _| {}),
    )
}

fn ask(log: &Log, mut request: Value) -> Value {
    if request.get("after").is_none() {
        request["after"] = json!(START / SECOND - 10);
        request["before"] = json!(START / SECOND + 10_000);
    }
    let deadline = Instant::now() + Duration::from_secs(600);
    serde_json::to_value(answer_with(log, request, deadline, false)).unwrap()
}

fn column(answer: &Value, name: &str) -> Vec<Value> {
    let index = answer["columns"][name]["index"].as_u64().unwrap() as usize;
    let rows = answer["data"].as_array().unwrap();
    rows.iter().map(|row| row[index].clone()).collect()
}

fn options(answer: &Value, field: &str) -> Vec<(String, u64)> {
    let facets = answer["facets"].as_array().unwrap();
    let facet = facets.iter().find(|facet| facet["id"] == field).unwrap();
    let options = facet["options"].as_array().unwrap();
    options
        .iter()
        .map(|option| {
            let id = option["id"].as_str().unwrap().to_string();
            (id, option["count"].as_u64().unwrap())
        })
        .collect()
}

fn counts(expected: &[(&str, u64)]) -> Vec<(String, u64)> {
    expected
        .iter()
        .map(|(value, count)| (value.to_string(), *count))
        .collect()
}

fn small_log() -> Log {
    Log {
        sources: vec![
            (
                "System",
                vec![
                    row(1, "Error", "disk", "the disk is full"),
                    row(2, "Information", "disk", "the disk is fine"),
                    row(4, "", "net", "no level"),
                ],
            ),
            (
                "Application",
                vec![
                    row(3, "Error", "app", "crash"),
                    row(5, "Information", "app", "start"),
                ],
            ),
        ],
        ..Log::default()
    }
}

#[test]
fn an_answer_has_the_rows_of_all_sources_and_their_counts() {
    let answer = ask(&small_log(), json!({}));
    assert_eq!(answer["status"], 200);
    assert_eq!(answer["partial"], false);
    assert_eq!(
        column(&answer, "Message"),
        [
            "start",
            "no level",
            "crash",
            "the disk is fine",
            "the disk is full"
        ]
    );
    assert_eq!(column(&answer, "Level")[1], Value::Null);
    assert!(answer["columns"].get("Text").is_none());
    assert_eq!(
        options(&answer, "Level"),
        counts(&[("Error", 2), ("Information", 2), ("-", 1)])
    );
    assert_eq!(answer["items"]["matched"], 5);
    assert_eq!(answer["last_modified"], START + 5 * SECOND);
    let chart = &answer["histogram"]["chart"]["view"]["dimensions"];
    assert_eq!(chart["ids"], json!(["-", "Error", "Information"]));
}

#[test]
fn the_facet_of_a_filter_counts_what_other_choices_would_give() {
    let answer = ask(&small_log(), json!({"selections": {"Level": ["Error"]}}));
    assert_eq!(column(&answer, "Message"), ["crash", "the disk is full"]);
    assert_eq!(
        options(&answer, "Level"),
        counts(&[("Error", 2), ("Information", 2), ("-", 1)])
    );
    assert_eq!(
        options(&answer, "Provider"),
        counts(&[("app", 1), ("disk", 1), ("net", 0)])
    );
    let answer = ask(
        &small_log(),
        json!({"selections": {"Level": ["Error"], "Provider": ["app", "gone"]}}),
    );
    assert_eq!(column(&answer, "Message"), ["crash"]);
    assert_eq!(
        options(&answer, "Provider"),
        counts(&[("app", 1), ("disk", 1), ("gone", 0), ("net", 0)])
    );
}

#[test]
fn rows_without_a_field_can_be_selected() {
    let answer = ask(&small_log(), json!({"selections": {"Level": ["-"]}}));
    assert_eq!(column(&answer, "Message"), ["no level"]);
    let answer = ask(&small_log(), json!({"selections": {"Level": []}}));
    assert_eq!(answer["items"]["matched"], 5);
}

#[test]
fn a_filter_on_a_field_that_does_not_exist_finds_nothing() {
    let answer = ask(&small_log(), json!({"selections": {"Nothing": ["x"]}}));
    assert_eq!(answer["items"]["matched"], 0);
    assert_eq!(options(&answer, "Nothing"), counts(&[("-", 5), ("x", 0)]));
}

#[test]
fn a_search_also_reads_what_is_not_shown() {
    let found = |query: &str| column(&ask(&small_log(), json!({"query": query})), "Message");
    assert_eq!(found("DISK"), ["the disk is fine", "the disk is full"]);
    assert_eq!(found("!*full|disk"), ["the disk is fine"]);
    assert_eq!(found("!disk"), ["start", "no level", "crash"]);
    assert_eq!(found("app"), ["start", "crash"]);
}

#[test]
fn sources_are_selected_by_group_name_or_collection() {
    let found = |source: &str| {
        let answer = ask(
            &small_log(),
            json!({"selections": {"__logs_sources": [source]}}),
        );
        column(&answer, "Message").len()
    };
    assert_eq!(found("All"), 5);
    assert_eq!(found("All-Admin"), 3);
    assert_eq!(found("Application"), 2);
    assert_eq!(found("App*"), 2);
    assert_eq!(found("All-Of-Test"), 5);
}

#[test]
fn info_lists_parameters_and_sources() {
    let answer = ask(&small_log(), json!({"info": true}));
    assert_eq!(answer["v"], 3);
    let params = answer["accepted_params"].as_array().unwrap();
    assert!(params.contains(&json!("tail")) && !params.contains(&json!("slice")));
    let sources = answer["required_params"][0]["options"].as_array().unwrap();
    let ids: Vec<&Value> = sources.iter().map(|source| &source["id"]).collect();
    assert_eq!(
        ids,
        ["All", "All-Admin", "All-Of-Test", "Application", "System"]
    );
    let selected: Vec<&Value> = sources.iter().map(|s| &s["default_selected"]).collect();
    assert_eq!(selected, [false, false, false, false, true]);
}

/// Many rows that share their times, in two sources.
fn log_of_repeated_times() -> Log {
    let rows = |source: &str, step: u64| {
        (0..60)
            .map(|index| {
                let text = format!("{source}{index}");
                row(index / step, "Error", "p", &text)
            })
            .collect()
    };
    Log {
        sources: vec![("System", rows("s", 7)), ("Application", rows("a", 5))],
        ..Log::default()
    }
}

#[test]
fn pages_have_every_row_once() {
    let log = log_of_repeated_times();
    for direction in ["backward", "forward"] {
        for data_only in [false, true] {
            let mut request = json!({"direction": direction, "last": 5, "data_only": data_only});
            let mut seen = Vec::new();
            for _ in 0..200 {
                let answer = ask(&log, request.clone());
                let times = column(&answer, "timestamp");
                let next = match direction {
                    "backward" => times.last(),
                    _ => times.first(),
                };
                let Some(next) = next else { break };
                request["anchor"] = next.clone();
                seen.extend(column(&answer, "Message"));
            }
            assert_eq!(seen.len(), 120, "{direction} {data_only}");
            let names: BTreeSet<String> = seen.iter().map(Value::to_string).collect();
            assert_eq!(names.len(), 120, "{direction} {data_only}");
        }
    }
}

#[test]
fn a_tail_request_gets_what_is_new() {
    let log = small_log();
    let since = START + 3 * SECOND;
    let mut request = json!({
        "data_only": true, "tail": true, "delta": true,
        "if_modified_since": since, "anchor": since,
    });
    let answer = ask(&log, request.clone());
    assert_eq!(column(&answer, "Message"), ["start", "no level"]);
    assert_eq!(answer["items_delta"]["matched"], 2);
    assert_eq!(answer["last_modified"], START + 5 * SECOND);

    request["selections"] = json!({"Level": ["Critical"]});
    assert_eq!(ask(&log, request.clone())["status"], 304);
    request["if_modified_since"] = json!(START + 5 * SECOND);
    let answer = ask(&log, request);
    assert_eq!(
        answer["errorMessage"],
        "No new data since the previous call."
    );
}

/// With a filter, the newest row of a live view can be in the middle of many with one timestamp.
#[test]
fn a_live_view_gets_no_row_twice() {
    let levels = ["Error", "Error", "Information", "Information"];
    let burst = levels.map(|level| row(3, level, "app", level)).into();
    let mut log = Log {
        sources: vec![("System", burst)],
        ..Log::default()
    };
    let errors = json!({"selections": {"Level": ["Error"]}});
    let first = ask(&log, errors.clone());
    assert_eq!(first["data"].as_array().unwrap().len(), 2);

    let mut request = errors;
    request["data_only"] = json!(true);
    request["tail"] = json!(true);
    request["if_modified_since"] = json!(START);
    request["anchor"] = first["data"][0][0].clone();
    assert_eq!(ask(&log, request.clone())["status"], 304);
    log.sources[0].1.push(row(4, "Error", "app", "new"));
    assert_eq!(column(&ask(&log, request), "Message"), ["new"]);
}

/// The values of the histogram of an answer, and the events of each in all its slots.
fn histogram(answer: &Value, name: &str) -> Vec<(String, u64)> {
    let chart = &answer[name]["chart"];
    let ids = chart["view"]["dimensions"]["ids"].as_array().unwrap();
    let slots = chart["result"]["data"].as_array().unwrap();
    ids.iter()
        .enumerate()
        .map(|(index, id)| {
            let total = slots
                .iter()
                .map(|slot| slot[index + 1][0].as_u64().unwrap_or(0))
                .sum();
            (id.as_str().unwrap().to_string(), total)
        })
        .collect()
}

#[test]
fn the_histogram_has_the_matching_rows_of_all_sources() {
    let answer = ask(&small_log(), json!({}));
    assert_eq!(
        histogram(&answer, "histogram"),
        counts(&[("-", 1), ("Error", 2), ("Information", 2)])
    );
    let answer = ask(
        &small_log(),
        json!({"selections": {"Provider": ["app", "net"]}}),
    );
    // A value that the filter leaves out is listed, without events.
    assert_eq!(
        histogram(&answer, "histogram"),
        counts(&[("-", 1), ("Error", 1), ("Information", 1)])
    );
}

#[test]
fn an_anchor_splits_the_rows_into_pages_both_ways() {
    let log = small_log();
    let page = |direction: &str, anchor: u64| {
        let answer = ask(
            &log,
            json!({"direction": direction, "anchor": START + anchor * SECOND, "last": 2}),
        );
        let items = &answer["items"];
        // The counters of the facets are of the window, not of the page.
        assert_eq!(options(&answer, "Provider").len(), 3);
        (
            column(&answer, "Message"),
            items["before"].as_u64().unwrap(),
            items["after"].as_u64().unwrap(),
        )
    };
    let older = page("backward", 3);
    assert_eq!(older.0, ["the disk is fine", "the disk is full"]);
    assert_eq!((older.1, older.2), (3, 0));
    // Newest first in the answer, whatever the direction.
    let newer = page("forward", 2);
    assert_eq!(newer.0, ["no level", "crash"]);
    assert_eq!((newer.1, newer.2), (1, 2));
    // An anchor outside the window is not one.
    let outside = ask(
        &log,
        json!({"direction": "forward", "anchor": 5, "last": 2}),
    );
    assert_eq!(column(&outside, "Message"), ["start", "no level"]);
    assert_eq!(outside["_request"]["direction"], "backward");
}

#[test]
fn a_tail_request_without_delta_has_only_the_new_rows() {
    let since = START + 3 * SECOND;
    let answer = ask(
        &small_log(),
        json!({"data_only": true, "tail": true, "if_modified_since": since, "anchor": since}),
    );
    assert_eq!(column(&answer, "Message"), ["start", "no level"]);
    for name in [
        "facets",
        "facets_delta",
        "histogram_delta",
        "items_delta",
        "message",
    ] {
        assert!(answer.get(name).is_none(), "{name}");
    }
}

#[test]
fn a_delta_counts_only_what_is_new() {
    let since = START + 3 * SECOND;
    let answer = ask(
        &small_log(),
        json!({"data_only": true, "tail": true, "delta": true,
            "if_modified_since": since, "anchor": since}),
    );
    assert_eq!(
        histogram(&answer, "histogram_delta"),
        counts(&[("-", 1), ("Information", 1)])
    );
    assert_eq!(answer["facets_delta"].as_array().unwrap().len(), 2);
}

#[test]
fn a_full_query_is_not_modified_without_news_or_useful_rows() {
    let log = small_log();
    let ask_since = |seconds: u64, level: &str| {
        ask(
            &log,
            json!({"if_modified_since": START + seconds * SECOND,
                "selections": {"Level": [level]}}),
        )
    };
    assert_eq!(ask_since(5, "Error")["status"], 304);
    assert_eq!(ask_since(4, "Error")["status"], 200);
    assert_eq!(
        ask_since(4, "Critical")["errorMessage"],
        "No additional useful data since the previous call."
    );
}

#[test]
fn an_empty_window_has_the_table_without_rows() {
    let later = START / SECOND + 100_000;
    let answer = ask(&small_log(), json!({"after": later, "before": later + 60}));
    assert_eq!(answer["status"], 200);
    assert_eq!(answer["partial"], false);
    assert_eq!(answer["data"], json!([]));
    assert_eq!(answer["items"]["matched"], 0);
    assert!(options(&answer, "Level").is_empty());
    assert!(histogram(&answer, "histogram").is_empty());
    assert!(answer["columns"].get("Provider").is_some());
}

#[test]
fn a_field_that_no_row_has_is_a_facet_of_unset_rows() {
    let log = Log {
        sources: vec![("System", vec![row(1, "", "p", "a"), row(2, "", "p", "b")])],
        ..Log::default()
    };
    let answer = ask(&log, json!({}));
    assert_eq!(options(&answer, "Level"), counts(&[("-", 2)]));
    assert_eq!(histogram(&answer, "histogram"), counts(&[("-", 2)]));
    assert_eq!(column(&answer, "Level"), [Value::Null, Value::Null]);
}

#[test]
fn columns_are_in_their_order_and_say_what_they_are() {
    let answer = ask(&small_log(), json!({}));
    let columns = answer["columns"].as_object().unwrap();
    let mut names: Vec<&String> = columns.keys().collect();
    names.sort_by_key(|name| columns[*name]["index"].as_u64());
    assert_eq!(
        names,
        ["timestamp", "rowOptions", "Message", "Level", "Provider"]
    );
    assert_eq!(answer["columns"]["timestamp"]["unique_key"], true);
    assert_eq!(answer["columns"]["Message"]["visible"], true);
    assert_eq!(answer["columns"]["Message"]["filter"], "none");
    assert_eq!(answer["columns"]["Level"]["filter"], "facet");
}

#[test]
fn a_query_that_runs_out_of_time_or_is_cancelled_while_it_reads() {
    let rows = (0..1000).map(|index| row(index, "Error", "p", "x"));
    let log = Log {
        sources: vec![("System", rows.collect())],
        ..Log::default()
    };
    let request = json!({"after": START / SECOND, "before": START / SECOND + 2000});
    // The deadline passes, and the user leaves, only after the source was started.
    let checks = Cell::new(0);
    let past = Instant::now();
    let later = past + Duration::from_secs(600);
    let deadline = || {
        checks.set(checks.get() + 1);
        if checks.get() > 2 { past } else { later }
    };
    let mut progress = |_, _| {};
    let mut control = Control::new(&deadline, &|| false, &mut progress);
    let answer = run(&function(), &Plain, &log, &request, &mut control);
    let answer = serde_json::to_value(answer).unwrap();
    assert_eq!(answer["status"], 200);
    assert_eq!(answer["partial"], true);
    let matched = answer["items"]["matched"].as_u64().unwrap();
    assert!((1..1000).contains(&matched), "{matched}");

    let checks = Cell::new(0);
    let is_cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() > 1
    };
    let deadline = || later;
    let mut control = Control::new(&deadline, &is_cancelled, &mut progress);
    assert_eq!(
        run(&function(), &Plain, &log, &request, &mut control).status(),
        499
    );
}

#[test]
fn a_huge_request_has_limits() {
    let rows = (0..MAX_PAGE_ROWS as u64 + 5).map(|index| row(index, "Error", "p", "x"));
    let log = Log {
        sources: vec![("System", rows.collect())],
        ..Log::default()
    };
    let answer = ask(
        &log,
        json!({"last": u64::MAX, "after": START / SECOND, "before": START / SECOND + 20_000}),
    );
    assert_eq!(answer["items"]["returned"], MAX_PAGE_ROWS);
    assert_eq!(answer["items"]["max_to_return"], MAX_PAGE_ROWS);

    let refused = |request: Value| assert_eq!(ask(&log, request)["status"], 400);
    let many: Vec<String> = (0..10_001).map(|index| index.to_string()).collect();
    refused(json!({"facets": many[..201]}));
    refused(json!({"selections": {"Level": many}}));
    refused(json!({"selections": {"__logs_sources": many}}));
    refused(json!({"query": "x|".repeat(1025)}));
}

#[test]
fn a_page_ends_the_query_when_a_filter_matches_no_more() {
    let level = |index| {
        if index >= 4990 {
            "Error"
        } else {
            "Information"
        }
    };
    let rows = (0..5000).map(|index| row(index, level(index), "p", "x"));
    let log = Log {
        sources: vec![("System", rows.collect())],
        ..Log::default()
    };
    let answer = ask(
        &log,
        json!({"data_only": true, "last": 5, "selections": {"Level": ["Error"]}}),
    );
    assert_eq!(column(&answer, "Message").len(), 5);
    assert!(log.rows_read.get() <= 128, "{}", log.rows_read.get());
}

#[test]
fn a_page_of_data_does_not_read_the_whole_log() {
    let rows = (0..5000).map(|index| row(index, "Error", "p", "x"));
    let log = Log {
        sources: vec![
            ("System", rows.collect()),
            ("Old", vec![row(0, "Error", "p", "old")]),
        ],
        ..Log::default()
    };
    let answer = ask(&log, json!({"data_only": true, "last": 10}));
    assert_eq!(column(&answer, "Message").len(), 10);
    assert!(log.rows_read.get() <= 256, "{}", log.rows_read.get());
}

#[test]
fn too_many_values_are_counted_together_and_the_answer_says_so() {
    let rows = (0..6000).map(|index| row(index, "Error", &format!("p{index}"), "x"));
    let log = Log {
        sources: vec![("System", rows.collect())],
        ..Log::default()
    };
    let answer = ask(&log, json!({"histogram": "Provider"}));
    assert_eq!(answer["items"]["matched"], 6000);
    assert_eq!(options(&answer, "Provider").len(), 5000);
    assert_eq!(answer["message"]["status"], "notice");
    let description = answer["message"]["description"].as_str().unwrap();
    assert!(
        description.contains("Provider (1000 events)"),
        "{description}"
    );
    let chart = &answer["histogram"]["chart"]["view"]["dimensions"];
    let ids = chart["ids"].as_array().unwrap();
    let other = ids.iter().position(|id| id == "[other]").unwrap();
    let points = answer["histogram"]["chart"]["result"]["data"]
        .as_array()
        .unwrap();
    let total: u64 = points
        .iter()
        .map(|slot| slot[other + 1][0].as_u64().unwrap())
        .sum();
    assert_eq!(total, 1000);
    // The rows with these values are found all the same.
    let answer = ask(&log, json!({"selections": {"Provider": ["p3"]}}));
    assert_eq!(answer["items"]["matched"], 1);
}

#[test]
fn unreadable_sources_make_the_answer_partial_and_fail_it_when_none_is_left() {
    let mut log = small_log();
    log.broken = vec!["System"];
    let answer = ask(&log, json!({}));
    assert_eq!(answer["partial"], true);
    assert_eq!(answer["message"]["status"], "warning");
    assert_eq!(
        answer["_stats"]["source_errors"],
        json!(["System: access denied"])
    );
    assert_eq!(column(&answer, "Message"), ["start", "crash"]);
    log.broken.push("Application");
    let answer = ask(&log, json!({}));
    assert_eq!(answer["status"], 500);
    assert_eq!(answer["errorMessage"], "Failed to open the channels.");
}

#[test]
fn a_query_ends_when_its_time_is_up_or_nobody_waits() {
    let log = small_log();
    let request = json!({"after": START / SECOND, "before": START / SECOND + 100});
    let answer = answer_with(&log, request.clone(), Instant::now(), false);
    let answer = serde_json::to_value(answer).unwrap();
    assert_eq!(answer["partial"], true);
    assert_eq!(answer["message"]["status"], "warning");
    let deadline = Instant::now() + Duration::from_secs(600);
    assert_eq!(answer_with(&log, request, deadline, true).status(), 499);
    assert_eq!(ask(&log, json!({"last": "x"}))["status"], 400);
}
