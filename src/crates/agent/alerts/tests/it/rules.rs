// SPDX-License-Identifier: GPL-3.0-or-later
// From tests/health-engine/test_alert_rules.py of the branch at 5e09cda807, played against the crate.
//! Which data the rules see, which chart and node an alert has, files, restarts, and what a message says.

use crate::sim::{BEGIN, BY_NODE, LOCAL, Sim, WEB, usage};
use nd_alerts::OtherAlerts;
use std::fs;

fn step(chart: &str, from: &str, to: &str) -> (String, String, String) {
    (chart.into(), from.into(), to.into())
}

fn disk(text: &str) -> Sim {
    let mut sim = Sim::new(text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim
}

const BECAUSE_GONE: &str = "The alert ended, because what it watched is gone. ";

#[test]
fn levels_and_the_chart_of_an_alert() {
    let mut sim = Sim::new(&usage());
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    assert_eq!(sim.load(), [""; 0]);
    for data in [85.0, 95.0, 60.0] {
        sim.run(
            60,
            &[(LOCAL, "disk.root", 10.0), (LOCAL, "disk.data", data)],
        );
    }
    assert_eq!(
        sim.changes(),
        [
            step("disk.data", "Clear", "Warning"),
            step("disk.data", "Warning", "Critical"),
            step("disk.data", "Critical", "Clear"),
        ]
    );
    let log = sim.log();
    assert_eq!(log[1].summary, "Disk /data is 95% full");
    assert_eq!(log[1].value, Some(95.0));
    assert_eq!(log[1].at - log[0].at, 60);
}

#[test]
fn each_node_has_its_own_alerts() {
    let mut sim = Sim::new(&usage());
    sim.add_node(WEB, "web");
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(WEB, "disk.root", "/");
    sim.load();
    sim.run(60, &[(LOCAL, "disk.root", 85.0), (WEB, "disk.root", 95.0)]);
    let mut found: Vec<_> = sim
        .log()
        .into_iter()
        .map(|one| (one.node[0], one.to))
        .collect();
    found.sort();
    assert_eq!(found, [(0x11, "Warning".into()), (0x22, "Critical".into())]);
}

#[test]
fn an_alert_over_all_nodes() {
    let text = "groups: [{name: all, interval: 10s, rules: [{alert: all_disks, expr: sum(context_disk), warning: {above: 100}}]}]";
    let mut sim = Sim::new(text);
    sim.add_node(WEB, "web");
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(WEB, "disk.root", "/");
    sim.load();
    sim.run(60, &[(LOCAL, "disk.root", 45.0), (WEB, "disk.root", 65.0)]);
    assert_eq!(sim.changes(), [step("nodes", "Clear", "Warning")]);
}

fn two_disks() -> Sim {
    let mut sim = Sim::new(&usage());
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    sim.run(
        600,
        &[(LOCAL, "disk.root", 10.0), (LOCAL, "disk.data", 95.0)],
    );
    sim
}

#[test]
fn silent_data_keeps_the_level() {
    let mut sim = two_disks();
    sim.run(1200, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(sim.to(), ["Critical"]);
}

#[test]
fn a_removed_chart_ends_its_alert() {
    let mut sim = two_disks();
    sim.obsolete(LOCAL, "disk.data");
    sim.run(280, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(sim.to(), ["Critical"]);
    sim.run(50, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(sim.changes()[1], step("disk.data", "Critical", "Clear"));
    assert_eq!(sim.messages()[1]["info"], BECAUSE_GONE);
}

#[test]
fn a_name_that_health_d_has() {
    let mut sim = Sim::new(&usage());
    sim.chart(LOCAL, "disk.root", "/");
    sim.state.borrow_mut().taken.insert("disk_usage".into());
    let problems = sim.load();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("health.d has an alert with this name"),
        "{problems:?}"
    );
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.to(), [""; 0]);
    sim.state.borrow_mut().taken.clear();
    sim.run(20, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.to(), ["Critical"]);
}

#[test]
fn files_that_change() {
    let text = usage();
    let mut sim = disk(&text);
    let high = [(LOCAL, "disk.root", 85.0)];
    sim.run(60, &high);
    sim.file("a.yaml", Some("groups: ["));
    let problems = sim.load();
    assert!(problems[0].contains("a.yaml:2:"), "{problems:?}");
    assert!(problems[1].contains("still in use"), "{problems:?}");
    sim.run(60, &high);
    for changed in [
        &text.replace("above: 80, clear: 70", "above: 88"),
        "groups: []",
        &text,
    ] {
        sim.file("a.yaml", Some(changed));
        sim.load();
        sim.run(60, &high);
    }
    assert_eq!(sim.to(), ["Warning", "Clear", "Warning"]);
    assert_eq!(
        sim.messages()[1]["info"],
        "The alert ended, because its rule was changed. "
    );
}

#[test]
fn the_first_file_with_rules() {
    let mut sim = disk("groups: []");
    let high = [(LOCAL, "disk.root", 95.0)];
    sim.run(15, &high);
    assert!(!sim.root.path().join("cache/alerts.db").exists());
    sim.file("a.yaml", Some(&usage()));
    sim.load();
    sim.run(12, &high);
    assert_eq!(sim.to(), ["Critical"]);
}

#[test]
fn sleep_holds_back_what_is_pending() {
    let held = usage().replace("        unit:", "        for: 5m\n        unit:");
    let high = [(LOCAL, "disk.root", 95.0)];
    let mut sim = Sim::new(&held);
    sim.pause = 60;
    sim.chart(LOCAL, "disk.root", "/");
    sim.restart(true);
    sim.run(120, &high);
    sim.suspend(7200);
    sim.run(350, &high);
    assert_eq!(sim.to(), [""; 0]);
    sim.run(60, &high);
    assert_eq!(sim.to(), ["Critical"]);
}

#[test]
fn the_time_with_all_alerts_off_does_not_count() {
    let held = usage().replace("        unit:", "        for: 5m\n        unit:");
    let mut sim = disk(&held);
    let high = [(LOCAL, "disk.root", 95.0)];
    sim.run(120, &high);
    sim.state.borrow_mut().all_disabled = true;
    sim.run(600, &high);
    sim.state.borrow_mut().all_disabled = false;
    sim.run(280, &high);
    assert_eq!(sim.to(), [""; 0]);
    sim.run(50, &high);
    assert_eq!(sim.to(), ["Critical"]);
}

#[test]
fn a_node_whose_past_is_not_read_yet() {
    let mut sim = Sim::new(&usage());
    sim.add_node(WEB, "web");
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(WEB, "disk.root", "/");
    sim.load();
    let high = [(LOCAL, "disk.root", 95.0), (WEB, "disk.root", 95.0)];
    sim.state.borrow_mut().nodes[1].runs = false;
    sim.run(60, &high);
    sim.state.borrow_mut().nodes[1].runs = true;
    sim.run(20, &high);
    let at: Vec<_> = sim
        .log()
        .iter()
        .map(|one| (one.node[0], one.at / 10 * 10))
        .collect();
    assert_eq!(at, [(0x11, 10), (0x22, 70)]);
}

#[test]
fn a_node_whose_alerts_are_off_has_none() {
    let mut sim = Sim::new(&usage());
    sim.add_node(WEB, "web");
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(WEB, "disk.root", "/");
    sim.state.borrow_mut().nodes[1].has_health = false;
    sim.state.borrow_mut().nodes[1].runs = false;
    sim.load();
    sim.run(100, &[(LOCAL, "disk.root", 95.0), (WEB, "disk.root", 95.0)]);
    assert_eq!(sim.log().len(), 1);
    assert_eq!(sim.log()[0].node[0], 0x11);
}

#[test]
fn a_query_that_fails() {
    let text = "groups: [{name: g, interval: 10s, rules: [{alert: twice, expr: context_disk * on () context_disk, warning: {above: 1}}]}]";
    let mut sim = Sim::new(text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    sim.run(100, &[(LOCAL, "disk.root", 5.0), (LOCAL, "disk.data", 5.0)]);
    let figures = sim.alerts.figures();
    assert!(figures.failed_queries > 0, "{figures:?}");
    assert_eq!(figures.transitions, 0);
}

const ORDINARY: &str = "groups: [{name: g, interval: 10s, rules: [{alert: ordinary, expr: 'context_disk > 50'}, {alert: gone, expr: 'absent(context_disk)'}]}]";

#[test]
fn a_new_name_of_a_group_or_file_keeps_the_alert() {
    let renamed = [
        ("a.yaml", ORDINARY.replace("name: g", "name: h")),
        ("b.yaml", ORDINARY.to_owned()),
    ];
    for (file, text) in renamed {
        let mut sim = Sim::new(ORDINARY);
        sim.chart(LOCAL, "disk.root", "/");
        // until the data is there, `gone` must not raise
        sim.pause = 10;
        sim.restart(true);
        sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
        if file != "a.yaml" {
            sim.file("a.yaml", None);
        }
        sim.file(file, Some(&text));
        sim.load();
        sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
        sim.run(60, &[(LOCAL, "disk.root", 10.0)]);
        let messages = sim.messages();
        let told: Vec<_> = messages
            .iter()
            .map(|m| (&*m["name"], &*m["status"]))
            .collect();
        assert_eq!(
            told,
            [("ordinary", "WARNING"), ("ordinary", "CLEAR")],
            "{file}"
        );
        assert_eq!(messages[0]["alarm_id"], messages[1]["alarm_id"]);
    }
}

#[test]
fn a_restart_changes_nothing() {
    for is_crash in [false, true] {
        let mut sim = disk(&usage());
        sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
        let number = sim.messages()[0]["alarm_id"].clone();
        sim.restart(is_crash);
        sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
        assert_eq!(sim.to(), ["Critical"], "crash: {is_crash}");
        sim.restart(is_crash);
        sim.run(60, &[(LOCAL, "disk.root", 10.0)]);
        let messages = sim.messages();
        assert_eq!(messages.len(), 2, "crash: {is_crash}: {messages:?}");
        assert_eq!(messages[1]["alarm_id"], number);
        assert_eq!(messages[1]["old_status"], "CRITICAL");
        assert_eq!(sim.to(), ["Critical", "Clear"]);
    }
}

#[test]
fn a_rule_that_was_removed_stays_away() {
    let mut sim = disk(&usage());
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    sim.alerts.stop();
    sim.file("a.yaml", None);
    sim.restart(true);
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.to(), ["Critical", "Clear"]);
    sim.restart(false);
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.to(), ["Critical", "Clear"]);
}

#[test]
fn a_damaged_database_is_set_aside() {
    let mut sim = Sim::new(&usage());
    let path = sim.root.path().join("cache/alerts.db");
    fs::write(&path, b"junk".repeat(5000)).unwrap();
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert!(sim.root.path().join("cache/alerts.db.bad").exists());
    assert_eq!(sim.to(), ["Critical"]);
}

#[test]
fn no_rules_no_database() {
    let mut sim = disk("groups: []");
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    sim.alerts.stop();
    assert!(!sim.root.path().join("cache/alerts.db").exists());
}

#[test]
fn what_a_message_says() {
    let text = format!(
        r#"
groups:
- name: disks
  interval: 10s
  rules:
  - alert: disk_usage
    expr: max by ({BY_NODE}, mount_point) (context_disk)
    warning: {{above: 80, clear: 70}}
    critical: {{above: 95}}
    unit: "%"
    notify: ops
    labels: {{class: Utilization, component: Disk, type: System}}
    annotations: {{summary: "Disk {{{{ $labels.mount_point }}}} is {{{{ $value }}}}% full", description: "it's $5 `now`"}}
  - {{alert: whole, expr: sum(context_disk), warning: {{above: 150}}}}
"#
    );
    let mut sim = Sim::new(&text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    for (root, data) in [(85.0, 90.0), (97.0, 10.0), (10.0, 10.0)] {
        sim.run(
            30,
            &[(LOCAL, "disk.root", root), (LOCAL, "disk.data", data)],
        );
    }
    let told = sim.messages();
    let mut short: Vec<_> = told
        .iter()
        .map(|m| {
            let keys = ["when", "name", "chart", "old_status", "status", "roles"];
            keys.map(|key| &*m[key]).join(" ")
        })
        .collect();
    short.sort();
    assert_eq!(
        short,
        [
            "1700000010 disk_usage disk.data CLEAR WARNING ops",
            "1700000010 disk_usage disk.root CLEAR WARNING ops",
            "1700000010 whole context.disk CLEAR WARNING root",
            "1700000040 disk_usage disk.data WARNING CLEAR ops",
            "1700000040 disk_usage disk.root WARNING CRITICAL ops",
            "1700000040 whole context.disk WARNING CLEAR root",
            "1700000070 disk_usage disk.root CRITICAL CLEAR ops",
        ]
    );
    let root: Vec<_> = told.iter().filter(|m| m["chart"] == "disk.root").collect();
    let number: u32 = root[0]["alarm_id"].parse().unwrap();
    assert!((1 << 31..3 << 30).contains(&number));
    let of = |key: &str| root.iter().map(|m| m[key].as_str()).collect::<Vec<_>>();
    assert_eq!(of("event_id"), ["1", "2", "3"]);
    assert_eq!(of("duration"), ["0", "30", "30"]);
    assert_eq!(of("raised_for"), ["0", "30", "60"]);
    let last = told.last().unwrap();
    assert_eq!(
        ["value", "old_value", "value_string", "old_value_string"].map(|key| &*last[key]),
        ["10", "97", "10%", "97%"]
    );
    assert_eq!(
        (
            &*root[0]["old_value"],
            &*root[0]["warnings"],
            &*root[0]["criticals"]
        ),
        ("nan", "2", "0")
    );
    assert_eq!(
        root[0]["other_warnings"],
        "disk_usage=1700000010,whole=1700000010"
    );
    assert_eq!(
        ["class", "component", "type", "context"].map(|key| &*last[key]),
        ["Utilization", "Disk", "System", "context.disk"]
    );
    assert_eq!(last["summary"], "Disk / is 10% full");
    assert_eq!(last["info"], "it's _5 'now'");
    let source = &last["src"];
    assert!(source.starts_with("line=6,file=") && source.ends_with("/alerts.d/a.yaml"));
    assert!(
        last["edit"].contains("/edit-config alerts.d/a.yaml=6="),
        "{}",
        last["edit"]
    );
    assert!(
        last["labels"].contains("mount_point = /"),
        "{}",
        last["labels"]
    );
}

#[test]
fn all_who_were_told_hear_of_the_end() {
    let mut sim = disk(&usage());
    sim.run(30, &[(LOCAL, "disk.root", 85.0)]);
    sim.file(
        "a.yaml",
        Some(&usage().replace("        notify: sysadmin\n", "")),
    );
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    sim.run(30, &[(LOCAL, "disk.root", 10.0)]);
    let roles: Vec<_> = sim.messages().iter().map(|m| m["roles"].clone()).collect();
    assert_eq!(roles, ["sysadmin", "root", "sysadmin root"]);
}

#[test]
fn missing_data_that_raises_says_so() {
    let text = usage()
        .replace(
            "        unit:",
            "        no_data: {critical: 2m}\n        unit:",
        )
        .replace("above: 90", "above: 99");
    let mut sim = Sim::new(&text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    sim.run(
        60,
        &[(LOCAL, "disk.root", 10.0), (LOCAL, "disk.data", 95.0)],
    );
    sim.run(400, &[(LOCAL, "disk.root", 10.0)]);
    let told: Vec<_> = sim
        .messages()
        .iter()
        .map(|m| ["old_status", "status", "value", "value_string"].map(|key| m[key].clone()))
        .collect();
    assert_eq!(
        told,
        [
            ["CLEAR", "WARNING", "95", "95%"],
            ["WARNING", "CRITICAL", "nan", "no data"],
        ]
    );
}

#[test]
fn silences() {
    let mut sim = disk(&usage());
    sim.state.borrow_mut().silenced.insert("disk_usage".into());
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    assert!(sim.messages().is_empty());
    sim.state.borrow_mut().silenced.clear();
    sim.run(5, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    // nobody hears of what came and went while it was silent
    sim.run(60, &[(LOCAL, "disk.root", 10.0)]);
    sim.state.borrow_mut().silenced.insert("disk_usage".into());
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    sim.run(60, &[(LOCAL, "disk.root", 10.0)]);
    sim.state.borrow_mut().silenced.clear();
    sim.run(30, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(sim.messages().len(), 2);
    assert_eq!(sim.to(), ["Critical", "Clear", "Critical", "Clear"]);
}

#[test]
fn a_script_that_fails_is_in_the_figures() {
    let mut sim = disk(&usage());
    sim.state.borrow_mut().exit_code = 3;
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    let figures = sim.alerts.figures();
    assert_eq!(
        (figures.messages, figures.failed_messages),
        (1, 1),
        "{figures:?}"
    );
    assert_eq!(
        (figures.rules, figures.critical, figures.transitions),
        (1, 1, 1)
    );
    assert_eq!(sim.state.borrow().now, BEGIN + 30);
}

#[test]
fn a_stopped_series_is_answered_for_a_while() {
    let text =
        "groups: [{name: g, interval: 1s, rules: [{alert: Full, expr: 'context_disk > 80'}]}]";
    let mut sim = Sim::new(text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(60, &[(LOCAL, "disk.root", 95.0)]);
    sim.run(60, &[]);
    let log = sim.log();
    let end = log.iter().find(|one| one.to == "Clear").unwrap();
    // 30 s and two intervals after the last sample, at BEGIN + 60
    assert!((91..=94).contains(&end.at), "{} {BEGIN}", end.at);
}
