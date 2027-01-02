// SPDX-License-Identifier: GPL-3.0-or-later
//! What the end and the start of the daemon keep.

use nd_alerts::OtherAlerts;
use std::sync::atomic::Ordering::Relaxed;

use nd_alerts::page;

use crate::sim::{LOCAL, Sim, usage};

#[test]
fn no_rule_runs_before_the_dynamic_configuration_gave_back_its_rules() {
    let mut sim = Sim::new("groups: []");
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    let rule = r#"{"name": "full", "expr": "max by (netdata_host_id) (context_disk)", "warning": {"is": "above", "limit": 80}, "every": "10s"}"#;
    let answer = sim.ask(page::Command::Add, page::ROOT, "full", rule);
    assert!(answer.status < 300, "{answer:?}");
    sim.run(90, &[(LOCAL, "disk.root", 95.0)]);
    let before = sim.statuses();
    assert_eq!(before, ["WARNING"]);

    sim.start_again(false);
    sim.run(90, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.statuses(), before);
    sim.give_back(&[(page::Command::Add, page::ROOT, "full", rule)]);
    sim.alerts.replay_ended();
    sim.run(90, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.statuses(), before);
}

#[test]
fn a_daemon_that_ends_during_a_run_keeps_the_scripts_that_ended() {
    let mut sim = Sim::new(&usage());
    sim.chart(LOCAL, "disk.root", "/");
    sim.state.borrow().are_scripts_held.store(true, Relaxed);
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    sim.state.borrow_mut().stop_in_run = Some(sim.alerts.stopper());
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert!(sim.state.borrow().stop_in_run.is_none());
    sim.restart(false);
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
}

const FULL: &str = r#"{"name": "full", "expr": "max by (netdata_host_id) (context_disk)", "warning": {"is": "above", "limit": 80}, "every": "10s", "for": "FOR"}"#;

/// A daemon without rules in files, and one rule of the dashboard that has to be so for `hold`.
fn with_a_rule_of_the_dashboard(hold: &str) -> (Sim, String) {
    let mut sim = Sim::new("groups: []");
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    let rule = FULL.replace("FOR", hold);
    let answer = sim.ask(page::Command::Add, page::ROOT, "full", &rule);
    assert!(answer.status < 300, "{answer:?}");
    (sim, rule)
}

fn replayed(rule: &str) -> [(page::Command, &str, &str, &str); 1] {
    [(page::Command::Add, page::ROOT, "full", rule)]
}

#[test]
fn a_rule_of_the_dashboard_keeps_its_state_over_a_restart() {
    let (mut sim, rule) = with_a_rule_of_the_dashboard("15m");
    let full = [(LOCAL, "disk.root", 95.0)];
    sim.run(800, &full);
    assert_eq!(sim.statuses(), [""; 0]);
    // a daemon that ends before the rules are back has nothing to store
    sim.start_again(false);
    sim.start_again(false);
    sim.give_back(&replayed(&rule));
    sim.alerts.replay_ended();
    sim.run(400, &full);
    assert_eq!(sim.statuses(), ["WARNING"]);

    let log = sim.log();
    sim.restart_with(false, &replayed(&rule));
    sim.run(60, &full);
    assert_eq!(sim.log().len(), log.len(), "{:?}", sim.changes());
    assert_eq!(sim.statuses(), ["WARNING"]);
}

#[test]
fn a_rule_of_the_dashboard_is_told_of_the_time_off() {
    let (mut sim, rule) = with_a_rule_of_the_dashboard("10m");
    let full = [(LOCAL, "disk.root", 95.0)];
    sim.run(300, &full);
    sim.alerts.stop();
    {
        let mut state = sim.state.borrow_mut();
        state.now += 2 * 3600;
        state.uptime += 2 * 3600;
    }
    sim.pause = 60;
    sim.restart_with(true, &replayed(&rule));
    // without the note of the time off it would have been so for hours, and be raised now
    sim.run(120, &full);
    assert_eq!(sim.statuses(), [""; 0]);
    sim.run(600, &full);
    assert_eq!(sim.statuses(), ["WARNING"]);
}

#[test]
fn what_arrived_is_not_sent_again_after_a_crash() {
    let mut sim = Sim::new(&usage());
    sim.many_charts(200, 95.0);
    sim.load();
    // more at once while many wait
    assert_eq!(sim.messages().len(), 32);
    for _ in 0..50 {
        sim.alerts.send_more();
    }
    assert_eq!(sim.messages().len(), 200);
    sim.restart(true);
    sim.run(30, &[]);
    assert_eq!(sim.messages().len(), 200);
}
