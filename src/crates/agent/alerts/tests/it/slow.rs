// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that take long run apart from the others.

use nd_alerts::{Endpoint, OtherAlerts};

use crate::sim::{LOCAL, Sim, WEB, usage};

#[test]
fn a_query_that_takes_long_runs_apart_from_the_others() {
    let mut sim = Sim::new(&usage());
    // every query takes too long
    sim.run_slow_apart();
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    let values = [(LOCAL, "disk.root", 95.0)];
    sim.run(10, &values);
    let error = |sim: &Sim| {
        let listing = sim.alerts.respond(Endpoint::Rules, None, "").1;
        listing.contains("runs apart from the others")
    };
    assert!(error(&sim));
    assert_eq!(sim.statuses(), [""; 0]);
    // the answer comes, and the next run of the rule uses it
    assert!(sim.alerts.answer_slow());
    sim.run(10, &values);
    assert!(!error(&sim));
    assert_eq!(sim.statuses(), ["CRITICAL"]);
    // what is well again is told too, by the answer after that
    let values = [(LOCAL, "disk.root", 10.0)];
    sim.run(5, &values);
    assert!(sim.alerts.answer_slow());
    sim.run(10, &values);
    assert_eq!(sim.statuses(), ["CRITICAL", "CLEAR"]);
    sim.alerts.stop();
    assert!(!sim.alerts.answer_slow());
}

#[test]
fn a_rule_that_runs_seldom_waits_for_a_query_that_takes_long() {
    let mut sim = Sim::new(&usage().replace("interval: 10s", "interval: 10m"));
    // every query takes too long
    sim.run_slow_apart();
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(601, &[(LOCAL, "disk.root", 95.0)]);
    // at its first run, without the other threads
    assert_eq!(sim.statuses(), ["CRITICAL"]);
}

/// A simulation in which every query takes too long, loaded, and run until its queries are apart.
fn all_slow(rules: &str) -> Sim {
    let mut sim = Sim::new(rules);
    sim.run_slow_apart();
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim
}

/// The fault: each run judged the last answer again, so one value that was too high for a moment satisfied `for`.
#[test]
fn an_answer_that_is_read_again_does_not_count_for_for() {
    let mut sim = all_slow(&usage().replace("        unit:", "        for: 60s\n        unit:"));
    sim.run(10, &[(LOCAL, "disk.root", 95.0)]);
    assert!(sim.alerts.answer_slow());
    // the threads are busy with other queries
    sim.run(90, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(sim.statuses(), [""; 0]);
    let listing = sim.alerts.respond(Endpoint::Rules, None, "").1;
    assert!(!listing.contains("new answer"), "{listing}");
}

#[test]
fn an_answer_raises_nothing_for_a_node_that_has_stopped_since() {
    let mut sim = Sim::new(&usage());
    sim.run_slow_apart();
    sim.add_node(WEB, "web");
    sim.chart(WEB, "disk.root", "/");
    sim.load();
    sim.run(10, &[(WEB, "disk.root", 95.0)]);
    assert!(sim.alerts.answer_slow());
    sim.state.borrow_mut().nodes[1].runs = false;
    sim.run(10, &[]);
    assert_eq!(sim.statuses(), [""; 0]);
}

#[test]
fn a_value_has_the_time_of_its_query() {
    let mut sim = all_slow(&usage());
    let values = [(LOCAL, "disk.root", 95.0)];
    sim.run(10, &values);
    let asked = sim.state.borrow().now;
    assert!(sim.alerts.answer_slow());
    sim.run(10, &values);
    let mut updated = Vec::new();
    let node = uuid::Uuid::parse_str(LOCAL).unwrap();
    OtherAlerts::alerts(&sim.alerts, node.as_bytes(), &mut |alert| {
        updated.push(alert.updated);
    });
    assert_eq!(updated, [asked]);
}

#[test]
fn answers_are_kept_when_the_files_are_loaded_again() {
    let mut sim = all_slow(&usage());
    let values = [(LOCAL, "disk.root", 95.0)];
    sim.run(10, &values);
    assert!(sim.alerts.answer_slow());
    sim.load();
    sim.run(10, &values);
    assert_eq!(sim.statuses(), ["CRITICAL"]);
}
