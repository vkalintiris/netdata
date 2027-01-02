// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of the API about alerts that are there.

use crate::tests::cloud::NODE;
use std::collections::HashSet;

use netdata_health_engine::{
    answers::{
        Form, Place,
        history::{Filter, Filters},
        list::{Question, Statuses},
    },
    engine::Status,
    pattern::Pattern,
};
use serde_json::json;
use uuid::Uuid;

use crate::{
    Counted, HistoryQuestion, Which,
    tests::daemon::{Daemon, RAISED, directory, members, written},
};

/// A daemon of which the one alert went from clear to raised.
fn raised() -> (tempfile::TempDir, Daemon) {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    daemon.run(5, 15);
    (directory, daemon)
}

#[test]
fn the_alarms_of_a_host_are_listed_and_counted() {
    let (_directory, daemon) = raised();
    let (health, local) = (&daemon.stage.health, &daemon.stage.local);

    let raised = written(|sink| health.alarms(local, false, false, sink));
    let alarm = &raised["alarms"]["test.one.high"];
    assert_eq!(
        (&alarm["status"], &alarm["value_string"]),
        (&json!("WARNING"), &json!("15%"))
    );
    let values = written(|sink| health.alarms(local, true, true, sink));
    assert_eq!(values["alarms"]["test.one.high"]["value"], json!(15));

    assert_eq!(health.count_alarms(local, Counted::Raised, b""), 1);
    assert_eq!(
        health.count_alarms(local, Counted::Raised, b"other.context"),
        0
    );
    assert_eq!(
        health.count_alarms(local, Counted::With(Status::Clear), b""),
        0
    );
}

#[test]
fn the_alarm_log_begins_after_the_entry_that_is_named() {
    let (_directory, daemon) = raised();
    let (health, local) = (&daemon.stage.health, &daemon.stage.local);

    let log = written(|sink| health.alarm_log(local, 0, b"", sink).unwrap());
    let statuses: Vec<_> = log
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["status"].clone())
        .collect();
    assert_eq!(statuses, ["WARNING", "CLEAR", "UNINITIALIZED"]);
    let last = log[0]["unique_id"].as_i64().unwrap();
    let log = written(|sink| health.alarm_log(local, last, b"", sink).unwrap());
    assert_eq!(log, json!([]));
    let log = written(|sink| health.alarm_log(local, 0, b"test.two", sink).unwrap());
    assert_eq!(log, json!([]));
}

#[test]
fn a_list_of_alerts_has_those_of_the_charts_that_are_added() {
    let (_directory, daemon) = raised();
    let (health, local) = (&daemon.stage.health, &daemon.stage.local);

    let all = || Pattern::new(b"*");
    let question = Question {
        names: all(),
        statuses: Statuses::default(),
        number: 0,
        form: Form::default(),
        has_names: true,
        has_alerts: true,
        has_values: true,
        has_lines: false,
        most: 0,
    };
    let mut list = health.list(question, [all(), all()]);
    assert!(list.begin_node(local, 0));
    assert!(list.add_chart(&daemon.chart));
    let found = members(|place, sink| list.write(place, sink));
    assert_eq!(
        found["alert_instances"].as_array().unwrap().len(),
        1,
        "{found}"
    );
}

#[test]
fn the_history_leads_to_the_alert_and_to_its_definition() {
    let (_directory, daemon) = raised();
    let (health, local) = (&daemon.stage.health, &daemon.stage.local);
    let all = || Pattern::new(b"*");

    let filter = |id| Filter {
        id,
        name: id,
        order: 0,
        pattern: b"",
    };
    let question = HistoryQuestion {
        which: Some(Which::Of {
            nodes: HashSet::from([*local.machine_guid.as_bytes()]),
            after: 0,
            before: health.clock(),
        }),
        contexts: [all(), all()],
        alerts: all(),
        filters: Filters {
            status: filter(b"f_status"),
            class: filter(b"f_class"),
            kind: filter(b"f_type"),
            component: filter(b"f_component"),
            recipient: filter(b"f_role"),
            node: filter(b"f_node"),
            alert: filter(b"f_alert"),
            chart: filter(b"f_instance"),
            context: filter(b"f_context"),
        },
        anchor: 0,
        cursor: None,
        most: 2,
        form: Form::default(),
    };
    let found = members(|place, sink| {
        assert!(health.history(question, || false, |_| None, place, sink));
    });
    let transitions = found["transitions"].as_array().unwrap();
    assert_eq!(transitions.len(), 1, "{found}");
    let of = |name: &str| transitions[0][name].as_str().unwrap().to_owned();
    let id = Uuid::parse_str(&of("transition_id")).unwrap();
    let alert = health.alert_of_transition(id.into_bytes()).unwrap();
    assert_eq!(&*alert.context, b"test.load");
    let hash = of("config_hash_id");
    let config = members(|place, sink| {
        assert!(health.alert_config(hash.as_bytes(), place, sink).unwrap());
    });
    assert!(config.to_string().contains("\"high\""), "{config}");
    let is_found = |id: &[u8]| {
        let mut sink = |_: &[u8]| {};
        let place = Place {
            depth: 1,
            has_members: false,
            has_lines: false,
        };
        health.alert_config(id, place, &mut sink).unwrap()
    };
    assert!(!is_found(NODE.to_string().as_bytes()));
    assert!(!is_found(b"nothing"));
}
