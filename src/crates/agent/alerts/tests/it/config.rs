// SPDX-License-Identifier: GPL-3.0-or-later
// From tests/health-engine/test_alert_rules_config.py of the branch at 5e09cda807, played against the crate.
//! What users do with the alerts in the dynamic configuration.

use crate::sim::{BEGIN, LOCAL, Sim, disk, usage};
use nd_alerts::{
    OtherAlerts,
    page::{Answer, Command, ROOT},
};
use serde_json::{Value, json};

const NEW: &str = r#"{"expr": "max(context_disk)", "warning": {"is": "above", "limit": 30}, "every": "10s", "unit": "%"}"#;

fn disk_id() -> String {
    format!("{ROOT}:disk_usage")
}

fn high(value: f64) -> [(&'static str, &'static str, f64); 1] {
    [(LOCAL, "disk.root", value)]
}

fn form(sim: &Sim) -> Value {
    let answer = sim.ask(Command::Get, &disk_id(), "", "");
    assert_eq!(answer.status, 200, "{}", answer.text);
    serde_json::from_str(&answer.text).unwrap()
}

fn limits(sim: &Sim) -> (f64, f64) {
    let form = form(sim);
    let limit = |level: &str| form[level]["limit"].as_f64().unwrap();
    (limit("warning"), limit("critical"))
}

fn update(sim: &Sim, payload: &Value) -> Answer {
    sim.ask(Command::Update, &disk_id(), "", &payload.to_string())
}

fn listed(sim: &Sim, id: &str) -> Option<(String, bool)> {
    let state = sim.state.borrow();
    state
        .page
        .get(id)
        .map(|(_, origin, is_on)| (origin.clone(), *is_on))
}

#[test]
fn the_page_has_a_rule_with_its_form_and_its_schema() {
    let sim = disk(&usage());
    assert_eq!(listed(&sim, &disk_id()), Some(("User".into(), true)));
    let schema = sim.ask(Command::Schema, &disk_id(), "", "");
    assert!(schema.status == 200 && schema.text.contains("a.yaml"));
    let new = sim.ask(Command::Schema, ROOT, "", "");
    assert!(new.text.contains("expr"), "{}", new.text);
    assert_eq!(
        sim.ask(Command::Get, &format!("{ROOT}:none"), "", "")
            .status,
        404
    );
    let form = form(&sim);
    assert_eq!(
        form["warning"],
        json!({"is": "above", "limit": 80, "clear": 70})
    );
}

#[test]
fn a_change_is_used_at_once_and_lasts() {
    let mut sim = disk(&usage());
    sim.run(30, &high(50.0));
    let change = json!({"warning": {"is": "above", "limit": 40, "clear": 30}});
    assert_eq!(update(&sim, &change).status, 200);
    sim.run(12, &high(50.0));
    assert_eq!(sim.to(), ["Warning"]);

    // a restart is no reason to tell it again; the dynamic configuration gives the change back
    let saved = change.to_string();
    sim.restart_with(false, &[(Command::Update, &disk_id(), "", &saved)]);
    sim.run(60, &high(50.0));
    assert_eq!(sim.to(), ["Warning"]);
    assert_eq!(limits(&sim), (40.0, 90.0));

    // back to the file
    assert_eq!(sim.ask(Command::Remove, &disk_id(), "", "").status, 200);
    sim.run(12, &high(50.0));
    assert_eq!(sim.to(), ["Warning", "Clear"]);
    assert_eq!(limits(&sim), (80.0, 90.0));
    assert_eq!(listed(&sim, &disk_id()), Some(("User".into(), true)));
}

#[test]
fn an_unchanged_form_changes_nothing() {
    let mut sim = disk(&usage());
    sim.run(1, &high(10.0));
    let form = form(&sim);
    let text = sim.ask(Command::ToFile, &disk_id(), "disk_usage", &form.to_string());
    assert!(text.text.contains("Nothing differs"), "{}", text.text);
    assert_eq!(update(&sim, &form).status, 200);
    sim.file("a.yaml", Some(&usage().replace("above: 90", "above: 85")));
    sim.load();
    sim.run(20, &high(87.0));
    assert_eq!(sim.to(), ["Critical"]);
    assert_eq!(limits(&sim), (80.0, 85.0));
}

#[test]
fn an_exception_for_some_labels() {
    let mut sim = Sim::new(&usage());
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    let values = [(LOCAL, "disk.root", 50.0), (LOCAL, "disk.data", 50.0)];
    sim.run(1, &values);
    let change = json!({"exceptions": [{"labels": {"mount_point": "/data"}, "warning": {"is": "above", "limit": 40, "clear": 30}}]});
    assert_eq!(update(&sim, &change).status, 200);
    sim.run(20, &values);
    assert_eq!(
        sim.changes(),
        [("disk.data".into(), "Clear".into(), "Warning".into())]
    );
}

#[test]
fn an_alert_that_is_added_on_the_page_runs_and_survives_a_restart() {
    let mut sim = disk(&usage());
    sim.run(1, &high(50.0));
    let name = "my alert: 50% \"full\"";
    let id = format!("{ROOT}:my%20alert%3A%2050%25%20%22full%22");
    let mut payload: Value = serde_json::from_str(NEW).unwrap();
    payload["name"] = name.into();
    let added = id.strip_prefix(ROOT).unwrap().trim_start_matches(':');
    let answer = sim.ask(Command::Add, ROOT, added, &payload.to_string());
    assert_eq!(answer.status, 200, "{}", answer.text);
    sim.run(20, &high(50.0));
    let log = sim.log();
    assert_eq!((log.len(), &*log[0].alert), (1, name));
    assert_eq!(listed(&sim, &id), Some(("Page".into(), true)));

    // the dynamic configuration stores it, and gives it back after a restart
    let payload = payload.to_string();
    sim.restart_with(false, &[(Command::Add, ROOT, added, &payload)]);
    sim.run(30, &high(50.0));
    assert_eq!(listed(&sim, &id), Some(("Page".into(), true)));
    assert_eq!(sim.to(), ["Warning"]);
}

#[test]
fn an_alert_that_is_switched_off() {
    let mut sim = disk(&usage());
    sim.run(20, &high(95.0));
    let answer = sim.ask(Command::Disable, &disk_id(), "", "");
    assert!((200..300).contains(&answer.status), "{}", answer.text);
    sim.run(20, &high(95.0));
    assert_eq!(sim.to(), ["Critical", "Clear"]);
    assert!(!listed(&sim, &disk_id()).unwrap().1);
    sim.ask(Command::Enable, &disk_id(), "", "");
    sim.run(20, &high(95.0));
    assert_eq!(sim.to(), ["Critical", "Clear", "Critical"]);
}

#[test]
fn a_wrong_change_is_refused_with_its_reason() {
    let mut sim = disk(&usage());
    sim.state.borrow_mut().taken.insert("old_usage".into());
    sim.run(1, &high(10.0));
    let update = |payload: &str| sim.ask(Command::Update, &disk_id(), "", payload);
    let add = |name: &str, payload: &str| sim.ask(Command::Add, ROOT, name, payload);
    let long = "n".repeat(300);
    let refused = [
        (update("{"), ""),
        (update(r#"{"for": "5 minutes"}"#), "for"),
        (update(r#"{"warning": {"is": "above"}}"#), "limit"),
        (
            update(r#"{"warnin": {"is": "above", "limit": 5}}"#),
            "warnin",
        ),
        (
            update(r#"{"warning": {"is": "above", "limit": 50, "clear": 60}}"#),
            "clear",
        ),
        (add("new", r#"{"expr": "max("}"#), "expr"),
        (
            add("new", r#"{"warning": {"is": "above", "limit": 5}}"#),
            "expr",
        ),
        (add("disk_usage", NEW), "cannot be changed here"),
        (add("old_usage", NEW), "old_usage"),
        (add("a%62", NEW), "write the name as ab"),
        (add(&long, NEW), "too long"),
        (sim.ask(Command::Restart, &disk_id(), "", ""), "do not have"),
        (
            sim.ask(Command::Get, "health:alert:prototype:x", "", ""),
            "not the id",
        ),
    ];
    for (answer, says) in refused {
        assert!(
            answer.status >= 400 && answer.text.contains(says),
            "{says}: {answer:?}"
        );
    }
    assert_eq!(limits(&sim), (80.0, 90.0));
}

#[test]
fn a_change_is_tried_before_it_is_made() {
    let mut sim = disk(&usage());
    for value in [50.0, 10.0, 50.0] {
        sim.run(300, &high(value));
    }
    let change = json!({"warning": {"is": "above", "limit": 40, "clear": 30}}).to_string();
    let told = sim.ask(Command::Test, &disk_id(), "", &change);
    assert!(
        told.status == 200 && told.text.contains("raised 2 times"),
        "{}",
        told.text
    );
    assert!(
        told.text.contains("Without it: never raised"),
        "{}",
        told.text
    );
    let new = sim.ask(Command::Test, ROOT, "new", NEW);
    assert!(
        new.text.contains("raised 2 times") && !new.text.contains("Without"),
        "{}",
        new.text
    );
    assert_eq!(
        sim.ask(Command::Test, &disk_id(), "", r#"{"for": "x"}"#)
            .status,
        400
    );
    assert_eq!(sim.to(), [""; 0]);
    assert_eq!(limits(&sim), (80.0, 90.0));
}

#[test]
fn a_daemon_that_ends_answers_and_decides_nothing_more() {
    let mut sim = disk(&usage());
    sim.run(15, &high(50.0));
    sim.alerts.stop();
    let answer = sim.ask(Command::Test, ROOT, "new", NEW);
    assert_eq!((answer.status, &*answer.text), (503, ""));
    sim.run(30, &high(95.0));
    assert_eq!(sim.to(), [""; 0]);
    sim.restart(true);
    sim.run(15, &high(95.0));
    assert_eq!(sim.to(), ["Critical"]);
    assert!(sim.state.borrow().now > BEGIN + 45);
}
