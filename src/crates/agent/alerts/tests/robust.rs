// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the crate does better than the branch: a disk that does not work, the start and the end of the daemon, many
//! alerts, and defects.

mod common;

use common::{BEGIN, BY_NODE, LOCAL, Sim, WEB, usage};
use nd_alerts::{Endpoint, OtherAlerts, page};
use nd_sqlite::rusqlite::Connection;
use std::{
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};

fn raised_disk(text: &str) -> Sim {
    let mut sim = Sim::new(text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    sim
}

fn other_program(sim: &Sim) -> Connection {
    Connection::open(sim.root.path().join("cache/alerts.db")).unwrap()
}

fn count(connection: &Connection, table: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM {table}");
    connection.query_row(&sql, [], |row| row.get(0)).unwrap()
}

fn statuses(sim: &Sim) -> Vec<String> {
    sim.messages()
        .iter()
        .map(|message| message["status"].clone())
        .collect()
}

#[test]
fn a_database_that_cannot_be_written_is_still_read() {
    let second = usage().replace("disk_usage", "second");
    let both = format!("{}{}", usage(), &second[second.find("  - name").unwrap()..]).replacen(
        "name: disks",
        "name: first",
        1,
    );
    let mut sim = Sim::new(&both);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim), ["CRITICAL", "CRITICAL"]);
    sim.alerts.stop();

    let other = other_program(&sim);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // one rule is gone meanwhile
    sim.file("a.yaml", Some(&usage()));
    sim.restart(true);
    sim.run(3, &[(LOCAL, "disk.root", 95.0)]);
    // nothing again, and the end of the rule that is gone
    assert_eq!(statuses(&sim), ["CRITICAL", "CRITICAL", "CLEAR"]);
    other.execute_batch("COMMIT").unwrap();

    sim.run(15, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(count(&other, "alert"), 1);
    sim.restart(false);
    sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim).len(), 3);
}

/// Nobody else can even read it.
fn lock_all(sim: &Sim) -> Connection {
    let other = other_program(sim);
    other
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT")
        .unwrap();
    other
}

#[test]
fn a_database_that_cannot_be_read_is_waited_for() {
    let mut sim = raised_disk(&usage());
    sim.alerts.stop();
    let other = lock_all(&sim);
    sim.restart(true);
    sim.run(3, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    drop(other);

    sim.run(15, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    sim.run(15, &[(LOCAL, "disk.root", 10.0)]);
    assert_eq!(statuses(&sim), ["CRITICAL", "CLEAR"]);
}

#[test]
fn a_database_that_stays_unreadable_keeps_what_it_has() {
    let mut sim = raised_disk(&usage());
    sim.alerts.stop();
    let other = lock_all(&sim);
    sim.restart(true);
    sim.run(2, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(sim.messages().len(), 1);
    // past the limit
    sim.state.borrow_mut().uptime += 60;
    sim.run(2, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim), ["CRITICAL", "CRITICAL"]);
    drop(other);

    sim.run(15, &[(LOCAL, "disk.root", 95.0)]);
    let other = other_program(&sim);
    assert_eq!(count(&other, "alert_unread"), 1);
    assert_eq!(count(&other, "mail_unread"), 1);
    assert_eq!(count(&other, "alert"), 1);
    // the history of both times is there
    assert_eq!(
        sim.log().iter().filter(|one| one.to == "Critical").count(),
        2
    );
}

/// How long the tick after the files are read takes with `alerts` new alerts, and one when all their series are silent.
fn ticks(alerts: usize) -> [Duration; 2] {
    let text = usage().replace("interval: 10s", "interval: 1s");
    let mut sim = Sim::new(&text);
    sim.many_charts(alerts, 85.0);
    let start = Instant::now();
    sim.load();
    let first = start.elapsed();
    assert_eq!(
        sim.log().iter().filter(|one| one.to == "Warning").count(),
        alerts
    );
    // long after the last sample, and long enough after the start of the node
    let mut state = sim.state.borrow_mut();
    state.now += 600;
    state.uptime += 600;
    drop(state);
    sim.run(1, &[]);
    let start = Instant::now();
    sim.run(1, &[]);
    [first, start.elapsed()]
}

#[test]
fn the_time_of_a_run_grows_with_the_alerts_not_with_their_square() {
    let (small, large) = (ticks(250), ticks(2000));
    for (what, (small, large)) in ["new alerts", "silent series"]
        .into_iter()
        .zip(small.into_iter().zip(large))
    {
        // 8 times as many: about 8 times as long, and 64 times when it grows with the square
        assert!(large < 24 * small, "{what}: {small:?} -> {large:?}");
    }
}

#[test]
fn no_rule_runs_before_the_dynamic_configuration_gave_back_its_rules() {
    let mut sim = Sim::new("groups: []");
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    let rule = r#"{"name": "full", "expr": "max by (netdata_host_id) (context_disk)", "warning": {"is": "above", "limit": 80}, "every": "10s"}"#;
    let answer = sim.ask(page::Command::Add, page::ROOT, "full", rule);
    assert!(answer.status < 300, "{answer:?}");
    sim.run(90, &[(LOCAL, "disk.root", 95.0)]);
    let before = statuses(&sim);
    assert_eq!(before, ["WARNING"]);

    sim.start_again(false);
    sim.run(90, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim), before);
    sim.give_back(&[(page::Command::Add, page::ROOT, "full", rule)]);
    sim.alerts.replay_ended();
    sim.run(90, &[(LOCAL, "disk.root", 95.0)]);
    assert_eq!(statuses(&sim), before);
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

#[test]
fn the_next_script_starts_when_one_ends() {
    let mut sim = Sim::new(&usage());
    sim.many_charts(40, 95.0);
    sim.load();
    assert_eq!(sim.messages().len(), 8);
    // the clock does not move
    for _ in 0..10 {
        sim.alerts.send_more();
    }
    assert_eq!(sim.messages().len(), 40);
}

#[test]
fn the_thread_of_the_rules_starts_them_between_its_runs() {
    let mut sim = Sim::new(&usage());
    sim.many_charts(40, 95.0);
    sim.alerts.load();
    sim.alerts.replay_ended();
    let stopper = sim.alerts.stopper();
    sim.state.borrow_mut().stop_at_scripts = Some((40, stopper.clone()));
    // without this the test would never end when it fails
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        stopper.interrupt();
    });
    let start = Instant::now();
    sim.alerts.run();
    assert_eq!(sim.messages().len(), 40);
    assert!(start.elapsed() < Duration::from_secs(10));
    drop(watchdog);
}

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
    assert_eq!(statuses(&sim), ["WARNING"]);
    // the data of /data stops, and the question what became of its chart panics
    sim.state.borrow_mut().panic_at_chart = Some("disk.data".into());
    sim.run(60, &[(LOCAL, "disk.root", 85.0)]);
    assert_eq!(statuses(&sim), ["WARNING", "WARNING"]);
    let (_, rules) = sim.alerts.respond(Endpoint::Rules, None, "");
    assert!(rules.contains("a defect stopped this rule"), "{rules}");

    sim.state.borrow_mut().panic_at_chart = None;
    sim.load();
    sim.run(5, &[(LOCAL, "disk.root", 85.0)]);
    let (_, rules) = sim.alerts.respond(Endpoint::Rules, None, "");
    assert!(!rules.contains("a defect"), "{rules}");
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
    assert_eq!(statuses(&sim), [""; 0]);
    // a daemon that ends before the rules are back has nothing to store
    sim.start_again(false);
    sim.start_again(false);
    sim.give_back(&replayed(&rule));
    sim.alerts.replay_ended();
    sim.run(400, &full);
    assert_eq!(statuses(&sim), ["WARNING"]);

    let log = sim.log();
    sim.restart_with(false, &replayed(&rule));
    sim.run(60, &full);
    assert_eq!(sim.log().len(), log.len(), "{:?}", sim.changes());
    assert_eq!(statuses(&sim), ["WARNING"]);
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
    assert_eq!(statuses(&sim), [""; 0]);
    sim.run(600, &full);
    assert_eq!(statuses(&sim), ["WARNING"]);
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

#[test]
fn a_query_that_takes_long_runs_apart_from_the_others() {
    let mut sim = Sim::new(&usage());
    // every query takes too long
    let alerts = std::mem::replace(&mut sim.alerts, Sim::new("groups: []").alerts);
    sim.alerts = alerts.run_slow_apart(Duration::ZERO);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    let values = [(LOCAL, "disk.root", 95.0)];
    sim.run(10, &values);
    let error = |sim: &Sim| {
        let listing = sim.alerts.respond(Endpoint::Rules, None, "").1;
        listing.contains("runs apart from the others")
    };
    assert!(error(&sim));
    assert_eq!(statuses(&sim), [""; 0]);
    // the answer comes, and the next run of the rule uses it
    assert!(sim.alerts.answer_slow());
    sim.run(10, &values);
    assert!(!error(&sim));
    assert_eq!(statuses(&sim), ["CRITICAL"]);
    // what is well again is told too, by the answer after that
    let values = [(LOCAL, "disk.root", 10.0)];
    sim.run(5, &values);
    assert!(sim.alerts.answer_slow());
    sim.run(10, &values);
    assert_eq!(statuses(&sim), ["CRITICAL", "CLEAR"]);
    sim.alerts.stop();
    assert!(!sim.alerts.answer_slow());
}

#[test]
fn a_rule_that_runs_seldom_waits_for_a_query_that_takes_long() {
    let mut sim = Sim::new(&usage().replace("interval: 10s", "interval: 10m"));
    // every query takes too long
    let alerts = std::mem::replace(&mut sim.alerts, Sim::new("groups: []").alerts);
    sim.alerts = alerts.run_slow_apart(Duration::ZERO);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim.run(601, &[(LOCAL, "disk.root", 95.0)]);
    // at its first run, without the other threads
    assert_eq!(statuses(&sim), ["CRITICAL"]);
}

/// A simulation in which every query takes too long, loaded, and run until its queries are apart.
fn all_slow(rules: &str) -> Sim {
    let mut sim = Sim::new(rules);
    let alerts = std::mem::replace(&mut sim.alerts, Sim::new("groups: []").alerts);
    sim.alerts = alerts.run_slow_apart(Duration::ZERO);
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
    assert_eq!(statuses(&sim), [""; 0]);
    let listing = sim.alerts.respond(Endpoint::Rules, None, "").1;
    assert!(!listing.contains("new answer"), "{listing}");
}

#[test]
fn an_answer_raises_nothing_for_a_node_that_has_stopped_since() {
    let mut sim = Sim::new(&usage());
    let alerts = std::mem::replace(&mut sim.alerts, Sim::new("groups: []").alerts);
    sim.alerts = alerts.run_slow_apart(Duration::ZERO);
    sim.add_node(WEB, "web");
    sim.chart(WEB, "disk.root", "/");
    sim.load();
    sim.run(10, &[(WEB, "disk.root", 95.0)]);
    assert!(sim.alerts.answer_slow());
    sim.state.borrow_mut().nodes[1].runs = false;
    sim.run(10, &[]);
    assert_eq!(statuses(&sim), [""; 0]);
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
    assert_eq!(statuses(&sim), ["CRITICAL"]);
}
