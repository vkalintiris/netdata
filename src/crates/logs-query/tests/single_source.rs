// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests over a log that applies filters itself, describes its source, and remembers values.

use logs_query::{
    ALL_SOURCES, ColumnStyle, Control, Field, FieldId, FieldRole, Filter, LogSource, LogsFunction,
    Presentation, ReadWindow, Rows, Source, SourceOption, SourceSelection, run,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const START: u64 = 1_700_000_000_000_000;
const PARTS: usize = 1000;

#[derive(Default)]
struct Log {
    /// The levels of the rows, which are a second apart, newest first.
    levels: Vec<&'static str>,
    filters: RefCell<Vec<Filter>>,
    known: RefCell<BTreeSet<Vec<u8>>>,
}

impl LogSource for Log {
    type Handle = ();

    fn fields(&self) -> &[Field] {
        &[Field {
            name: "Level",
            role: FieldRole::Column,
        }]
    }

    fn sources(&self) -> Vec<Source> {
        vec![Source {
            name: "The log".to_string(),
            groups: ALL_SOURCES,
            ..Source::default()
        }]
    }

    fn source_options(&self) -> Option<Vec<SourceOption>> {
        Some(vec![SourceOption {
            id: "all",
            name: "The log",
            info: "All there is.",
            pill: "native",
            default_selected: true,
        }])
    }

    fn is_selected(&self, source: &Source, selection: &SourceSelection) -> bool {
        selection.includes(source.groups, ["hidden"])
    }

    fn progress_parts(&self) -> usize {
        PARTS
    }

    fn found_values(&self, field: &str, values: &[&[u8]]) {
        assert_eq!(field, "Level");
        let values = values.iter().map(|value| value.to_vec());
        self.known.borrow_mut().extend(values);
    }

    fn known_values(&self, _field: &str) -> Vec<Vec<u8>> {
        self.known.borrow().iter().cloned().collect()
    }

    fn read(
        &self,
        _source: &Source,
        _window: &ReadWindow,
        rows: &mut Rows<'_, '_, ()>,
    ) -> Result<(), String> {
        let filters = rows.filters().to_vec();
        for (index, level) in self.levels.iter().enumerate() {
            let level = level.as_bytes();
            let passes = |filter: &Filter| filter.values.iter().any(|value| value == level);
            if filters.iter().all(passes) {
                let time = START - index as u64 * 1_000_000;
                if rows.add(time, &[(FieldId(0), level)], || ()).is_break() {
                    break;
                }
            }
        }
        rows.set_progress(700);
        rows.set_progress(300);
        std::thread::sleep(Duration::from_millis(260));
        let _ = rows.check();
        *self.filters.borrow_mut() = filters;
        Ok(())
    }
}

struct Plain;

impl Presentation for Plain {
    fn column(&self, _field: &str) -> ColumnStyle {
        ColumnStyle::default()
    }
}

fn ask_and_follow(log: &Log, mut request: Value) -> (Value, Vec<(usize, usize)>) {
    let function = LogsFunction {
        help: "A test.".to_string(),
        source_selector_name: "Sources".to_string(),
        source_selector_help: "Select".to_string(),
        source_noun: ("source", "sources"),
        source_groups: &[("all", ALL_SOURCES)],
        default_facets: vec!["Level".to_string()],
        default_columns: vec!["Level".to_string()],
        default_histogram: Some("Level".to_string()),
        has_slice: true,
        filter_value: |_, value| value.as_bytes().to_vec(),
        check_field: |_| Ok(()),
        unreadable: "Unreadable.",
    };
    request["after"] = json!(START / 1_000_000 - 100);
    request["before"] = json!(START / 1_000_000 + 100);
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut progress = Vec::new();
    let answer = run(
        &function,
        &Plain,
        log,
        &request,
        &mut Control::new(&|| deadline, &|| false, &mut |done, all| {
            progress.push((done, all));
        }),
    );
    (serde_json::to_value(answer).unwrap(), progress)
}

fn ask(log: &Log, request: Value) -> Value {
    ask_and_follow(log, request).0
}

fn log() -> Log {
    Log {
        levels: vec!["Error", "Info", "Error", "Debug"],
        ..Log::default()
    }
}

fn levels(answer: &Value) -> Vec<(&str, u64)> {
    let options = answer["facets"][0]["options"].as_array().unwrap();
    let option = |one: &'_ Value| one["count"].as_u64().unwrap();
    options
        .iter()
        .map(|one| (one["id"].as_str().unwrap(), option(one)))
        .collect()
}

#[test]
fn a_log_gets_the_filters_only_of_a_slice() {
    let log = log();
    let selections = json!({"Level": ["Error"]});
    let sliced = ask(&log, json!({"selections": selections}));
    assert_eq!(*log.filters.borrow(), [Filter::new("Level", ["Error"])]);
    assert_eq!(sliced["items"]["evaluated"], 2);
    assert_eq!(levels(&sliced), [("Error", 2)]);

    let whole = ask(&log, json!({"selections": selections, "slice": false}));
    assert!(log.filters.borrow().is_empty());
    assert_eq!(whole["items"]["evaluated"], 4);
    assert_eq!(whole["items"]["matched"], sliced["items"]["matched"]);
    assert_eq!(levels(&whole), [("Debug", 1), ("Error", 2), ("Info", 1)]);
}

#[test]
fn values_of_earlier_queries_are_listed_without_rows() {
    let log = log();
    ask(&log, json!({}));
    let filtered = ask(&log, json!({"selections": {"Level": ["Error"]}}));
    assert_eq!(levels(&filtered), [("Debug", 0), ("Error", 2), ("Info", 0)]);

    // a value that only a request has is not remembered
    ask(&log, json!({"selections": {"Level": ["Nonsense"]}}));
    assert!(!log.known.borrow().contains(b"Nonsense".as_slice()));
    // a query for data only has no facets
    let log = self::log();
    ask(&log, json!({"data_only": true}));
    assert!(log.known.borrow().is_empty());
}

#[test]
fn a_log_says_how_its_source_looks_and_which_names_select_it() {
    let log = log();
    let info = ask(&log, json!({"info": true}));
    assert_eq!(
        info["required_params"][0]["options"],
        json!([{"id": "all", "name": "The log", "info": "All there is.", "pill": "native",
            "default_selected": true}])
    );
    for (name, rows) in [("all", 4), ("hidden", 4), ("The log", 0)] {
        let answer = ask(&log, json!({"selections": {"__logs_sources": [name]}}));
        assert_eq!(answer["status"], 200);
        assert_eq!(answer["items"]["matched"], rows, "{name}");
    }
}

#[test]
fn progress_has_the_parts_of_a_source_and_never_goes_back() {
    let (_, progress) = ask_and_follow(&log(), json!({}));
    assert_eq!(progress, [(0, PARTS), (700, PARTS)]);
}
