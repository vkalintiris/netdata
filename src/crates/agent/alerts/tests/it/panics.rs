// SPDX-License-Identifier: GPL-3.0-or-later
//! A defect that stops one rule.

use nd_alerts::Endpoint;

use crate::sim::{BY_NODE, LOCAL, Sim};

#[test]
fn a_rule_that_panics_costs_only_itself() {
    let text = format!(
        r#"
groups:
  - name: g
    interval: 1s
    rules:
      - alert: broken
        expr: max by ({BY_NODE}, mount_point) (context_disk{{mount_point="/data"}})
        warning: {{above: 80}}
      - alert: working
        expr: max by ({BY_NODE}, mount_point) (context_disk{{mount_point="/"}})
        warning: {{above: 80}}
"#
    );
    let mut sim = Sim::new(&text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    sim.run(5, &[(LOCAL, "disk.root", 10.0), (LOCAL, "disk.data", 85.0)]);
    assert_eq!(sim.statuses(), ["WARNING"]);
    // the data of /data stops, and the question what became of its chart panics
    sim.state.borrow_mut().panic_at_chart = Some("disk.data".into());
    sim.run(60, &[(LOCAL, "disk.root", 85.0)]);
    assert_eq!(sim.statuses(), ["WARNING", "WARNING"]);
    let (_, rules) = sim.alerts.respond(Endpoint::Rules, None, "");
    assert!(rules.contains("a defect stopped this rule"), "{rules}");

    sim.state.borrow_mut().panic_at_chart = None;
    sim.load();
    sim.run(5, &[(LOCAL, "disk.root", 85.0)]);
    let (_, rules) = sim.alerts.respond(Endpoint::Rules, None, "");
    assert!(!rules.contains("a defect"), "{rules}");
}

/// Two alerts of which one panics when the series of `/data` is asked for.
fn a_broken_rule() -> (Sim, impl Fn(&Sim) -> bool) {
    let text = format!(
        r#"
groups:
  - name: g
    interval: 1s
    rules:
      - alert: broken
        expr: max by ({BY_NODE}, mount_point) (context_disk{{mount_point="/data"}})
        warning: {{above: 80}}
      - alert: working
        expr: max by ({BY_NODE}, mount_point) (context_disk{{mount_point="/"}})
        warning: {{above: 80}}
"#
    );
    let mut sim = Sim::new(&text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.chart(LOCAL, "disk.data", "/data");
    sim.load();
    sim.run(5, &[(LOCAL, "disk.root", 10.0), (LOCAL, "disk.data", 85.0)]);
    sim.state.borrow_mut().panic_at_chart = Some("disk.data".into());
    let is_stopped = |sim: &Sim| {
        let (_, rules) = sim.alerts.respond(Endpoint::Rules, None, "");
        rules.contains("a defect stopped this rule")
    };
    (sim, is_stopped)
}

#[test]
fn a_rule_that_panicked_is_tried_again() {
    let (mut sim, is_stopped) = a_broken_rule();
    let root = [(LOCAL, "disk.root", 85.0)];
    // the first panic, then one more at the first try, a minute later
    let first = (1..200).find(|_| {
        sim.run(1, &root);
        is_stopped(&sim)
    });
    assert!(first.is_some());
    sim.run(65, &root);
    assert!(is_stopped(&sim));
    sim.state.borrow_mut().panic_at_chart = None;
    // the next try is five minutes after the second panic
    sim.run(200, &root);
    assert!(is_stopped(&sim));
    sim.run(200, &root);
    assert!(!is_stopped(&sim));
}

#[test]
fn a_rule_that_panics_each_time_stays_stopped() {
    let (mut sim, is_stopped) = a_broken_rule();
    let root = [(LOCAL, "disk.root", 85.0)];
    // after 1, 5 and 25 minutes
    sim.run(40 * 60, &root);
    sim.state.borrow_mut().panic_at_chart = None;
    sim.run(3 * 3600, &root);
    assert!(is_stopped(&sim));
    sim.load();
    sim.run(5, &root);
    assert!(!is_stopped(&sim));
}
