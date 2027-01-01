// SPDX-License-Identifier: GPL-3.0-or-later
//! What the scenarios of [`player`](crate::player) do not reach.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use nd_model::{Chart, Host, HostFlags};
use nd_sqlite::Database;
use netdata_health_engine::answers::history::{Filter, Filters, Transition};
use netdata_health_engine::answers::list::{Alert, Question, Statuses};
use netdata_health_engine::answers::{Form, Place, Sink, definition};
use netdata_health_engine::cloud::Request as Asked;
use netdata_health_engine::engine::Status;
use netdata_health_engine::pattern::Pattern;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::busy::Db;
use crate::log::MOST_REFUSED;
use crate::messages::{MOST_AT_ONCE as AT_ONCE, for_critical};
use crate::page::{self, Command, Item, ROOT, Request, id_of};
use crate::player::{Setup, Stage, TestClock};
use crate::sql::{each, number};
use crate::{
    Child, Cloud, Counted, Delivery, Health, HistoryQuestion, OtherAlerts, Page, Rounds, STOPPED,
    Sums, ToCloud, Which,
};
use nd_base::lock;

/// The queue of the messages.
mod queue;

const RAISED: &str = "template: high\non: test.load\nclass: Errors\nto: sysadmin\nevery: 1s\ncalc: $value\n\
    units: %\nwarn: $this > 10\ncrit: $this > 20\ninfo: it is high\n";

const NODE: Uuid = Uuid::from_u128(0x11);
const CLAIM: Uuid = Uuid::from_u128(0x22);

/// A daemon with one chart, whose rounds are played.
struct Daemon {
    stage: Stage,
    rounds: Rounds,
    chart: Arc<Chart>,
}

fn directory(rules: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("health.d")).unwrap();
    std::fs::write(directory.path().join("health.d/a.conf"), rules).unwrap();
    let settings = "[health]\nrun at least every = 1s\nnotification execution timeout = 30s\n";
    std::fs::write(directory.path().join("netdata.conf"), settings).unwrap();
    directory
}

fn chart(id: &str) -> Value {
    json!({"id": id, "context": "test.load", "dims": [{"id": "value"}]})
}

impl Daemon {
    fn new(setup: Setup<'_>) -> Self {
        let stage = Stage::new(setup);
        let chart = stage.chart(&stage.local, &chart("test.one"));
        Self {
            stage,
            rounds: Rounds::default(),
            chart,
        }
    }

    fn of(directory: &Path) -> Self {
        Self::new(Setup::new(directory))
    }

    /// Each second the chart gets this value.
    fn run(&mut self, seconds: u32, value: i64) {
        for _ in 0..seconds {
            self.stage.clock.pass(1);
            self.stage.collect(&self.chart, &[("value", value)]);
            self.round();
        }
    }

    fn round(&mut self) {
        let health = &self.stage.health;
        if health.is_next_due(&self.rounds) {
            health.round(&mut self.rounds);
        }
        health.idle();
        health.tell_cloud();
    }

    fn status(&self) -> Option<Status> {
        let alerts = self.stage.health.alerts_of_chart(&self.chart);
        alerts.first().map(|alert| alert.status)
    }

    /// The new and the old status of each message since the last call.
    fn told(&self) -> Vec<(String, String)> {
        self.stage.health.finish_messages();
        let lines = self.stage.scripts.take();
        let of = |line: Vec<String>| (line[9].clone(), line[10].clone());
        lines.into_iter().map(of).collect()
    }

    fn count(&self, sql: &str) -> i64 {
        let conn = self.stage.database.lock().unwrap();
        number(Db::patient(&conn), sql, &[])
            .unwrap()
            .unwrap_or_default()
    }
}

fn written(write: impl for<'a> FnOnce(&'a mut Sink<'a>)) -> Value {
    let mut text = Vec::new();
    let mut sink = |piece: &[u8]| text.extend_from_slice(piece);
    write(&mut sink);
    serde_json::from_slice(&text).unwrap()
}

/// Members for an object that is written by somebody else.
fn members(write: impl for<'a> FnOnce(Place, &'a mut Sink<'a>)) -> Value {
    let mut text = b"{".to_vec();
    let mut sink = |piece: &[u8]| text.extend_from_slice(piece);
    let place = Place {
        depth: 1,
        has_members: false,
        has_lines: false,
    };
    write(place, &mut sink);
    text.push(b'}');
    serde_json::from_slice(&text).unwrap()
}

/// As the dynamic configuration does it: it keeps who was switched off, and tells the jobs of a template.
#[derive(Default)]
struct Pages {
    health: OnceLock<Weak<Health>>,
    disabled: Mutex<HashSet<String>>,
    listed: Mutex<HashSet<String>>,
}

impl Page for Pages {
    fn list(&self, item: &Item<'_>) {
        lock(&self.listed).insert(item.id.into());
    }
    fn unlist(&self, id: &str) {
        lock(&self.listed).remove(id);
    }
    fn show(&self, _: &str, _: bool) {}
    fn is_user_disabled(&self, id: &str) -> bool {
        let disabled = lock(&self.disabled);
        disabled.contains(id) || disabled.contains(ROOT)
    }
    fn can_store(&self, id: &str) -> bool {
        id.len() < 200
    }
}

impl Pages {
    fn ask(&self, command: Command, name: &str, payload: &str) -> u16 {
        let health = self.health.get().and_then(Weak::upgrade).unwrap();
        let is_of_root = command == Command::Add || name.is_empty();
        let id = if is_of_root {
            ROOT.into()
        } else {
            id_of(name.as_bytes())
        };
        match command {
            Command::Enable => {
                lock(&self.disabled).remove(&id);
            }
            Command::Disable => {
                lock(&self.disabled).insert(id.clone());
            }
            _ => {}
        }
        let ask = |id: &str| {
            let request = Request {
                command,
                id,
                added: if is_of_root { name.as_bytes() } else { b"" },
                payload: payload.as_bytes(),
                is_saved: false,
            };
            health.configure(&request).status
        };
        if !name.is_empty() {
            return ask(&id);
        }
        let jobs: Vec<_> = lock(&self.listed).iter().cloned().collect();
        for job in jobs.iter().filter(|job| **job != ROOT) {
            if !lock(&self.disabled).contains(job) {
                ask(job);
            }
        }
        page::OK
    }
}

fn payload(is_on: bool) -> String {
    json!({"format_version": 1, "rules": [{"enabled": is_on, "type": "template", "config": {
        "match": {"on": "test.load", "host_labels": "*", "instance_labels": "*"},
        "value": {"update_every": 1, "calculation": "1", "database_lookup": {"after": 0, "before": 0,
            "time_group": "average", "time_group_condition": "equal", "time_group_value": 0, "dims_group": "sum",
            "data_source": "samples", "options": [], "dimensions": "*"}}}}]})
    .to_string()
}

fn with_page(directory: &Path) -> (Daemon, Arc<Pages>) {
    let pages = Arc::new(Pages::default());
    let daemon = Daemon::new(Setup {
        page: pages.clone(),
        ..Setup::new(directory)
    });
    let health = Arc::downgrade(&daemon.stage.health);
    assert!(pages.health.set(health).is_ok());
    (daemon, pages)
}

#[test]
fn an_edit_does_not_switch_on_what_the_user_switched_off() {
    use Command::{Add, Disable, Enable, Remove, Update};
    let directory = directory("");
    let (mut daemon, pages) = with_page(directory.path());
    let (on, off) = (payload(true), payload(false));
    let is_on = |daemon: &mut Daemon| {
        daemon.run(1, 1);
        daemon.status().is_some()
    };
    // the command, the place or the alert, the rules, the answer and whether the alert is there then
    let steps = [
        (Add, "a", &*on, page::ACCEPTED, true),
        (Update, "a", &*off, page::ACCEPTED_BUT_OFF, false),
        (Update, "a", &*on, page::ACCEPTED, true),
        (Disable, "a", "", page::OK, false),
        (Update, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Update, "a", &*off, page::ACCEPTED_BUT_OFF, false),
        (Update, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Enable, "a", "", page::ACCEPTED, true),
        (Disable, "", "", page::OK, false),
        (Update, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Enable, "", "", page::OK, true),
        (Remove, "a", "", page::OK, false),
        (Disable, "", "", page::OK, false),
        (Add, "a", &*on, page::ACCEPTED_BUT_OFF, false),
        (Enable, "", "", page::OK, true),
    ];
    for (step, (command, name, rules, status, expected)) in steps.into_iter().enumerate() {
        assert_eq!(pages.ask(command, name, rules), status, "step {step}");
        assert_eq!(is_on(&mut daemon), expected, "step {step}");
    }
}

#[test]
fn the_page_refuses_what_it_cannot_do() {
    use Command::{Add, Get, Remove, Restart, Schema, ToFile, Update};
    let directory = directory(RAISED);
    let (_daemon, pages) = with_page(directory.path());
    let rules = payload(true);
    let long = "a".repeat(300);
    for (command, name, rules, status) in [
        (Get, "high", "", page::OK),
        (Get, "other", "", page::UNKNOWN),
        (Schema, "high", "", page::NOT_IMPLEMENTED),
        (Restart, "high", "", page::REFUSED),
        (Update, "high", "{", page::REFUSED),
        (Update, "high", "", page::REFUSED),
        (Add, &long, &rules, page::REFUSED),
        (ToFile, "high", &rules, page::OK),
        (Remove, "high", "", page::OK),
        (Get, "high", "", page::UNKNOWN),
    ] {
        assert_eq!(
            pages.ask(command, name, rules),
            status,
            "{command:?} {name}"
        );
    }
}

#[test]
fn people_are_told_once_and_once_more_after_a_restart() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    assert_eq!(daemon.status(), Some(Status::Clear));
    assert_eq!(daemon.told(), []);
    daemon.run(5, 15);
    let warned = ("WARNING".to_owned(), "CLEAR".to_owned());
    assert_eq!(daemon.told(), std::slice::from_ref(&warned));
    let (clock, database) = (daemon.stage.clock.clone(), daemon.stage.database.clone());
    drop(daemon);
    clock.pass(3);
    let again = || Setup {
        clock: clock.clone(),
        database: database.clone(),
        ..Setup::new(directory.path())
    };
    let mut daemon = Daemon::new(again());
    daemon.run(5, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    // As in the reference, whose scenario `restart` has it too: the log is loaded with a removal of each alert, which has the
    // flags of the entry before it, and so passes for the last message.
    let warned = ("WARNING".to_owned(), "UNINITIALIZED".to_owned());
    assert_eq!(daemon.told(), [warned]);
    daemon.stage.health.reload();
    daemon.run(5, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.told(), []);
    daemon.run(5, 1);
    assert_eq!(daemon.told().len(), 1);
    // no number is used twice
    let twice = "SELECT COUNT(*) FROM (SELECT 1 FROM health_log_detail GROUP BY alarm_id, alarm_event_id HAVING COUNT(*) > 1)";
    assert_eq!(daemon.count(twice), 0);
}

/// How often alerts were made and removed.
fn made(daemon: &Daemon) -> (i64, i64) {
    let count = |status| {
        daemon.count(&format!(
            "SELECT count(*) FROM health_log_detail WHERE new_status = {status}"
        ))
    };
    (count(0), count(-2))
}

#[test]
fn only_a_label_that_a_rule_asks_for_makes_alerts_anew() {
    let directory = directory(&format!("{RAISED}host labels: room=a* b\n"));
    let mut daemon = Daemon::of(directory.path());
    let label = |daemon: &Daemon, name: &str, value: &str| {
        let changed = daemon.stage.local.change_labels(|labels| {
            labels.set(name, value, nd_model::LabelSource::AUTO);
        });
        assert!(changed);
    };
    // before the first round, as at a start
    daemon.chart.change_labels(|labels| {
        labels.set("place", "x", nd_model::LabelSource::AUTO);
    });
    assert!(
        daemon
            .chart
            .flags()
            .contains(nd_model::ChartFlags::PENDING_LABEL_RECHECK)
    );
    label(&daemon, "room", "a1");
    label(&daemon, "_is_parent", "false");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (1, 0));

    label(&daemon, "_is_parent", "true");
    label(&daemon, "_streams_to", "");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (1, 0));

    label(&daemon, "room", "b");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (2, 1));

    label(&daemon, "room", "c");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (2, 2));
    assert!(daemon.status().is_none());

    label(&daemon, "room", "a2");
    daemon.run(5, 1);
    assert_eq!(made(&daemon), (3, 2));
}

#[test]
fn a_new_rule_with_the_same_name_goes_on_with_its_numbers() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    for warning in 10..20 {
        daemon.run(3, 15);
        let rules = RAISED.replace("> 10", &format!("> {warning}"));
        std::fs::write(directory.path().join("health.d/a.conf"), rules).unwrap();
        daemon.stage.health.reload();
    }
    daemon.run(3, 15);
    assert_eq!(
        daemon.count("SELECT COUNT(DISTINCT alarm_id) FROM health_log"),
        1
    );
    let twice = "SELECT COUNT(*) FROM (SELECT 1 FROM health_log_detail GROUP BY alarm_event_id HAVING COUNT(*) > 1)";
    assert_eq!(daemon.count(twice), 0);
}

fn refuse(database: &Database, is_refused: bool) {
    let conn = database.lock().unwrap();
    let sql = format!("PRAGMA query_only = {}", i32::from(is_refused));
    conn.execute_batch(&sql).unwrap();
}

#[test]
fn what_the_database_refuses_is_saved_later() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    refuse(&daemon.stage.database, true);
    daemon.run(5, 1);
    daemon.run(5, 15);
    // people do not wait for the disk
    assert_eq!(daemon.told().len(), 1);
    assert_eq!(daemon.count("SELECT COUNT(*) FROM health_log_detail"), 0);
    refuse(&daemon.stage.database, false);
    daemon.run(2, 15);
    assert_eq!(daemon.count("SELECT COUNT(*) FROM health_log_detail"), 3);
    // definitions are not tried each second
    daemon.run(60, 15);
    assert_eq!(daemon.count("SELECT COUNT(*) FROM alert_hash"), 1);
    // the entry of the message knows that it was sent
    assert_eq!(
        daemon.count("SELECT COUNT(*) FROM health_log_detail WHERE exec_run_timestamp <> 0"),
        1
    );
}

#[test]
fn a_database_that_refuses_for_long_does_not_take_all_memory() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    refuse(&daemon.stage.database, true);
    for _ in 0..MOST_REFUSED / 2 + 10 {
        daemon.run(1, 1);
        daemon.run(1, 15);
    }
    refuse(&daemon.stage.database, false);
    daemon.run(2, 15);
    let saved = daemon.count("SELECT COUNT(*) FROM health_log_detail");
    assert!((1..=MOST_REFUSED as i64 + 2).contains(&saved), "{saved}");
}

#[test]
fn silencers_are_kept_in_their_file() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.stage.health.manage(b"cmd=SILENCE&alarm=hi*");
    daemon.run(3, 1);
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.told(), []);

    let mut daemon = Daemon::of(directory.path());
    let health = daemon.stage.health.clone();
    assert!(health.is_silenced(b"unittest", b"high", b"a.b", b"c"));
    assert!(!health.is_silenced(b"unittest", b"low", b"a.b", b"c"));
    health.manage(b"cmd=RESET");
    health.manage(b"cmd=DISABLE ALL");
    assert!(health.are_all_disabled());
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Uninitialized));
    health.manage(b"cmd=RESET");
    daemon.run(3, 15);
    assert_eq!(daemon.told().len(), 1);
}

#[cfg(unix)] // a pipe of Unix
#[test]
fn a_pipe_in_place_of_a_file_does_not_block() {
    let directory = directory(RAISED);
    let settings = Daemon::of(directory.path()).stage.health.settings().clone();
    let silencers = netdata_health_engine::files::as_path(&settings.silencers_file);
    for pipe in [&*silencers, &directory.path().join("health.d/b.conf")] {
        std::fs::create_dir_all(pipe.parent().unwrap()).unwrap();
        let made = std::process::Command::new("mkfifo").arg(pipe).status();
        assert!(made.unwrap().success());
    }
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.told().len(), 1);
}

/// Charts that get values of their own each second.
impl Daemon {
    fn charts(&self, count: usize) -> Vec<Arc<Chart>> {
        let of = |number| chart(&format!("test.chart{number}"));
        let make = |number| self.stage.chart(&self.stage.local, &of(number));
        (0..count).map(make).collect()
    }

    fn run_charts(&mut self, seconds: u32, charts: &[Arc<Chart>], value: i64) {
        for _ in 0..seconds {
            self.stage.clock.pass(1);
            for chart in charts {
                self.stage.collect(chart, &[("value", value)]);
            }
            self.round();
        }
    }

    /// The chart, the new and the old status of each script that was started since the last call.
    fn started(&self) -> Vec<[String; 3]> {
        let lines = self.stage.scripts.take().into_iter();
        let of = |line: Vec<String>| [8, 9, 10].map(|at: usize| line[at].clone());
        lines.map(of).collect()
    }

    /// The daemon ends, as after a signal or as after `kill -9`, and another one starts three seconds later.
    fn restart(self, directory: &Path, is_killed: bool) -> Self {
        if !is_killed {
            self.stage.health.stop();
            self.stage.health.run();
        }
        let (clock, database) = (self.stage.clock.clone(), self.stage.database.clone());
        drop(self);
        clock.pass(3);
        Self::new(Setup {
            clock,
            database,
            ..Setup::new(directory)
        })
    }
}

const FOR_CRITICAL: usize = for_critical(AT_ONCE);

fn hang(daemon: &Daemon, hangs: bool) {
    daemon.stage.scripts.hangs.store(hangs, Ordering::Relaxed);
}

#[test]
fn a_critical_message_does_not_wait_for_others_that_hang() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(AT_ONCE);
    let (first, second) = charts.split_at(AT_ONCE - FOR_CRITICAL + 10);
    hang(&daemon, true);
    daemon.run_charts(3, &charts, 1);
    daemon.run_charts(1, first, 15);
    // the last places are not for warnings
    assert_eq!(daemon.started().len(), AT_ONCE - FOR_CRITICAL);
    daemon.run_charts(1, second, 25);
    let started = daemon.started();
    assert_eq!(started.len(), second.len());
    assert!(started.iter().all(|[_, status, _]| status == "CRITICAL"));
    // the time limit of the scripts is 30 seconds
    daemon.run(30, 1);
    assert_eq!(daemon.started().len(), 10);
    daemon.run(35, 1);
    let stopped = format!("SELECT COUNT(*) FROM health_log_detail WHERE exec_code = {STOPPED}");
    assert_eq!(daemon.count(&stopped), charts.len() as i64);
}

#[test]
fn messages_are_sent_by_urgency_and_those_of_an_alert_in_their_order() {
    let rules = RAISED.replace("to: ", "repeat: warning 5s\nto: ");
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(AT_ONCE - FOR_CRITICAL + 4);
    daemon.run_charts(3, &charts, 1);
    let (full, few) = charts.split_at(AT_ONCE - FOR_CRITICAL);
    // people know that these are raised
    daemon.run_charts(1, &few[..2], 15);
    assert_eq!(daemon.started().len(), 2);
    daemon.round();
    hang(&daemon, true);
    daemon.run_charts(1, full, 15);
    assert_eq!(daemon.started().len(), full.len());
    // all places but those for critical ones are taken: a repetition, a clear, a warning, and one that gets critical
    daemon.run_charts(7, &few[..1], 15);
    daemon.run_charts(1, &few[1..2], 1);
    daemon.run_charts(1, &few[2..], 15);
    assert_eq!(daemon.started(), [] as [[String; 3]; 0]);
    daemon.run_charts(1, &few[3..], 25);
    // it goes before the others, but not before its own warning
    let of = |chart: &Arc<Chart>, new: &str, old: &str| {
        [chart.id.to_string(), new.to_owned(), old.to_owned()]
    };
    assert_eq!(daemon.started(), [of(&few[3], "WARNING", "CLEAR")]);
    hang(&daemon, false);
    daemon.run(35, 1);
    let started = daemon.started();
    let place = |wanted: &[String; 3]| started.iter().position(|one| one == wanted);
    // behind its own warning, which was the last one to start
    assert!(place(&of(&few[3], "CRITICAL", "WARNING")).is_some());
    let places = [
        of(&few[2], "WARNING", "CLEAR"),
        of(&few[1], "CLEAR", "WARNING"),
        of(&few[0], "WARNING", "CLEAR"),
    ]
    .map(|wanted| place(&wanted).unwrap_or_else(|| panic!("{wanted:?} is not in {started:?}")));
    assert!(places.is_sorted(), "{places:?}");
}

#[test]
fn a_newer_message_replaces_a_repetition_that_waits() {
    let rules = RAISED.replace("to: ", "repeat: warning 5s\nto: ");
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(AT_ONCE - FOR_CRITICAL + 1);
    daemon.run_charts(3, &charts, 1);
    let (full, one) = charts.split_at(AT_ONCE - FOR_CRITICAL);
    daemon.run_charts(2, one, 15);
    hang(&daemon, true);
    daemon.run_charts(1, full, 15);
    daemon.started();
    daemon.run_charts(8, one, 15);
    daemon.run_charts(1, one, 1);
    hang(&daemon, false);
    daemon.run_charts(35, one, 1);
    let started = daemon.started();
    let of_one: Vec<_> = started
        .iter()
        .filter(|line| *line[0] == *one[0].id)
        .collect();
    assert_eq!(of_one.len(), 1, "{of_one:?}");
    assert_eq!(of_one[0][1], "CLEAR");
}

/// The status when the scripts start to hang, and then: what is told after a restart.
#[test]
fn what_was_not_told_is_told_after_a_restart() {
    let told = |status: &str| Some(status.to_owned());
    for is_killed in [false, true] {
        for (values, now, expected) in [
            // the scripts work for the first value; the second message waits behind one that hangs
            // nobody knows whether the CLEAR arrived
            ([15, 1, 1], 1, told("CLEAR")),
            ([15, 1, 1], 15, told("WARNING")),
            ([15, 25, 1], 1, told("CLEAR")),
            // the script of the critical one had started
            ([15, 25, 1], 25, None),
            ([1, 15, 25], 25, told("CRITICAL")),
            ([1, 15, 25], 1, told("CLEAR")),
            ([1, 1, 1], 1, None),
            ([1, 1, 1], 15, told("WARNING")),
            // over while the daemon was away
            ([15, 15, 15], 1, told("CLEAR")),
            // decision 18
            ([15, 15, 15], 15, told("WARNING")),
        ] {
            let directory = directory(RAISED);
            let mut daemon = Daemon::of(directory.path());
            daemon.run(3, 1);
            daemon.run(2, values[0]);
            daemon.told();
            hang(&daemon, true);
            daemon.run(2, values[1]);
            daemon.run(2, values[2]);
            let mut daemon = daemon.restart(directory.path(), is_killed);
            daemon.run(4, now);
            let statuses: Vec<_> = daemon
                .told()
                .into_iter()
                .map(|(status, _)| status)
                .collect();
            let expected: Vec<_> = expected.into_iter().collect();
            assert_eq!(
                statuses, expected,
                "{values:?}, then {now}, killed: {is_killed}"
            );
            // once
            let mut daemon = daemon.restart(directory.path(), is_killed);
            daemon.run(4, 1);
            let again = usize::from(now > 10);
            assert_eq!(daemon.told().len(), again, "{values:?}, then {now}, again");
        }
    }
}

#[test]
fn a_resolved_alert_is_told_once_whatever_starts_after_it() {
    for repeat in ["", "repeat: warning 60s\n"] {
        let directory = directory(&RAISED.replace("to: ", &format!("{repeat}to: ")));
        let mut daemon = Daemon::of(directory.path());
        daemon.run(3, 1);
        daemon.run(3, 15);
        daemon.run(3, 1);
        assert_eq!(daemon.told().len(), 2);
        for _ in 0..3 {
            daemon = daemon.restart(directory.path(), false);
            daemon.run(5, 1);
            assert_eq!(daemon.status(), Some(Status::Clear));
            assert_eq!(daemon.told(), []);
            daemon.stage.health.reload();
            daemon.run(5, 1);
            assert_eq!(daemon.told(), []);
        }
    }
}

#[test]
fn many_messages_wait_at_the_end_and_are_told_after_the_start() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let places = AT_ONCE - FOR_CRITICAL;
    let charts = daemon.charts(places + 136);
    daemon.run_charts(3, &charts, 1);
    hang(&daemon, true);
    daemon.run_charts(2, &charts, 15);
    assert_eq!(daemon.started().len(), places);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3 AND flags & 4";
    assert_eq!(daemon.count(sent), places as i64);
    let mut daemon = daemon.restart(directory.path(), false);
    let charts = daemon.charts(places + 136);
    daemon.run_charts(4, &charts, 1);
    // of the raised ones only these were told, so only they are over
    let started = daemon.started();
    assert_eq!(started.len(), places);
    assert!(started.iter().all(|[_, status, _]| status == "CLEAR"));
}

#[test]
fn a_script_that_does_not_start_is_tried_again() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let fails = |daemon: &Daemon, fails| daemon.stage.scripts.fails.store(fails, Ordering::Relaxed);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE flags & 4";
    daemon.run(3, 1);
    fails(&daemon, true);
    daemon.run(5, 15);
    assert_eq!(daemon.count(sent), 0);
    fails(&daemon, false);
    daemon.run(3, 15);
    assert_eq!(daemon.told().len(), 1);
    assert_eq!(daemon.count(sent), 1);
    // but not for ever
    fails(&daemon, true);
    daemon.run(70, 1);
    fails(&daemon, false);
    daemon.run(3, 1);
    assert_eq!(daemon.told(), []);
    assert_eq!(daemon.count(sent), 1);
}

/// It may have sent the message before it failed.
#[test]
fn a_script_that_has_failed_is_not_started_again() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 1);
    daemon.stage.scripts.code.store(1, Ordering::Relaxed);
    daemon.run(20, 15);
    assert_eq!(daemon.told().len(), 1);
    let failed = "SELECT COUNT(*) FROM health_log_detail WHERE exec_code = 1";
    assert_eq!(daemon.count(failed), 1);
    let mut daemon = daemon.restart(directory.path(), true);
    daemon.run(5, 1);
    // people may have been told
    assert_eq!(daemon.told().len(), 1);
}

/// The database does not say whether people were told that the alert was raised.
#[test]
fn a_clear_waits_until_the_database_can_be_read() {
    let gone = |daemon: &Daemon, is_gone: bool| {
        let (from, to) = if is_gone { ("", "_x") } else { ("_x", "") };
        let sql = format!("ALTER TABLE health_log_detail{from} RENAME TO health_log_detail{to}");
        daemon
            .stage
            .database
            .lock()
            .unwrap()
            .execute_batch(&sql)
            .unwrap();
    };
    for (before, after, expected) in [
        (15, 1, &["CLEAR"][..]),
        // nobody was told of anything
        (1, 1, &[]),
        // raised again: the CLEAR is not needed any more
        (15, 15, &["WARNING"]),
    ] {
        let directory = directory(RAISED);
        let mut daemon = Daemon::of(directory.path());
        daemon.run(3, 1);
        daemon.run(3, before);
        daemon.told();
        let mut daemon = daemon.restart(directory.path(), false);
        // the log is loaded
        daemon.round();
        gone(&daemon, true);
        daemon.run(3, 1);
        assert_eq!(daemon.started(), [] as [[String; 3]; 0]);
        daemon.run(3, after);
        gone(&daemon, false);
        daemon.run(5, after);
        let statuses: Vec<_> = daemon
            .told()
            .into_iter()
            .map(|(status, _)| status)
            .collect();
        assert_eq!(statuses, expected, "{before}, then {after}");
    }
}

#[test]
fn others_write_while_a_log_is_read() {
    let directory = directory(RAISED);
    let database = crate::player::database(nd_sqlite::Location::Directory(directory.path().into()));
    let mut daemon = Daemon::new(Setup {
        database: database.clone(),
        ..Setup::new(directory.path())
    });
    daemon.run(3, 1);
    let clock = daemon.stage.clock.clone();
    drop(daemon);
    let mut daemon = Daemon::new(Setup {
        clock,
        database: database.clone(),
        ..Setup::new(directory.path())
    });
    let is_free = Arc::new(Mutex::new(None));
    let answer = is_free.clone();
    let look = move |_: &Health| {
        let (tell, told) = std::sync::mpsc::channel();
        let database = database.clone();
        std::thread::spawn(move || tell.send(database.lock().is_ok()));
        let is_free = told.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
        *lock(&answer) = Some(is_free);
    };
    assert!(
        daemon
            .stage
            .health
            .probe
            .loading
            .set(Box::new(look))
            .is_ok()
    );
    daemon.run(1, 1);
    assert_eq!(*lock(&is_free), Some(true));
}

#[cfg(unix)] // a shell and signals of Unix; `tests/windows.rs` has the scripts of Windows
#[test]
fn processes_end_with_a_code() {
    use crate::{Processes, Scripts};

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let log = Arc::new(nd_process::TracingLog::new(|_| {}));
    let _inside = runtime.enter();
    let spawner = nd_process::Spawner::new(log, nd_process::StderrLimits::default()).unwrap();
    let environment = vec![("NETDATA_TEST".into(), "7".into())];
    let processes = Processes::new(spawner, runtime.handle().clone(), environment);
    for (line, code) in [
        ("exit 3", 3),
        ("exit $NETDATA_TEST", 7),
        ("kill -TERM $$", 0),
        ("kill -PIPE $$", 0),
        ("kill -KILL $$", -1),
        // what stays in the background is not waited for
        ("sleep 5 & exit 0", 0),
    ] {
        let mut script = processes.start(line.as_bytes()).unwrap();
        let result = (0..400).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            script.result()
        });
        assert_eq!(result, Some(code), "{line}");
    }
}

/// Counts messages, and takes them unless told otherwise.
#[derive(Default)]
struct Server {
    refuses: AtomicBool,
    is_away: AtomicBool,
    got: Mutex<Vec<String>>,
}

impl Cloud for Server {
    fn is_online(&self) -> bool {
        !self.is_away.load(Ordering::Relaxed)
    }
    fn claim_id(&self) -> Option<Uuid> {
        Some(CLAIM)
    }
    fn knows(&self, host: &Host) -> bool {
        host.node_id.load().is_some()
    }
    fn send(&self, message: ToCloud<'_>) -> Delivery {
        if self.refuses.load(Ordering::Relaxed) || !self.is_online() {
            return Delivery::Refused;
        }
        lock(&self.got).push(match message {
            ToCloud::Log(entry) => format!("event {}", entry.status),
            ToCloud::Snapshot(all) => format!("snapshot of {}", all.alarms.len()),
            ToCloud::Definition(of) => format!("definition {}", of.config.is_some()),
        });
        Delivery::Taken
    }
    fn tell_state(&self, _: &Arc<Host>, _: Duration) {}
}

#[test]
fn cloud_gets_events_snapshots_and_definitions() {
    let directory = directory(RAISED);
    let server = Arc::new(Server::default());
    let got = || std::mem::take(&mut *lock(&server.got));
    let mut daemon = Daemon::new(Setup {
        cloud: server.clone(),
        ..Setup::new(directory.path())
    });
    let health = daemon.stage.health.clone();
    daemon.stage.local.node_id.store(Some(Arc::new(NODE)));
    let stream = |version| {
        health.ask(Asked::Stream {
            node: NODE.to_string(),
            version,
        })
    };

    // nothing before Cloud asks
    daemon.run(5, 15);
    assert_eq!(got(), [] as [String; 0]);
    stream(12345);
    daemon.run(3, 15);
    assert_eq!(got(), ["snapshot of 1"]);
    let state = health.cloud_state(&daemon.stage.local);
    assert!(state.is_streaming && state.version != 0);

    // the sums are the same: nothing to send
    stream(state.version);
    daemon.run(3, 15);
    assert_eq!(got(), [] as [String; 0]);

    let warning = netdata_health_engine::cloud::Status::Warning as i32;
    let clear = netdata_health_engine::cloud::Status::Clear as i32;
    // an alert that is well again can be raised a moment later: Cloud hears of it after 10 seconds
    daemon.run(5, 1);
    assert_eq!(got(), [] as [String; 0]);
    daemon.run(10, 1);
    assert_eq!(got(), [format!("event {clear}")]);

    // it is not taken: it comes again
    server.refuses.store(true, Ordering::Relaxed);
    daemon.run(5, 15);
    server.refuses.store(false, Ordering::Relaxed);
    daemon.run(2, 15);
    assert_eq!(got(), [format!("event {warning}")]);

    // without a connection the alerts go on; the comparison after it finds what is missing
    server.is_away.store(true, Ordering::Relaxed);
    daemon.run(5, 1);
    server.is_away.store(false, Ordering::Relaxed);
    let before = health.cloud_state(&daemon.stage.local).version;
    health.ask(Asked::Check {
        node: NODE.to_string(),
        claim: CLAIM.to_string(),
        version: before + 1,
    });
    daemon.run(4, 1);
    let after = got();
    assert!(after.contains(&"snapshot of 1".to_owned()), "{after:?}");

    let hash = {
        let conn = daemon.stage.database.lock().unwrap();
        let mut hash = None;
        each(
            Db::patient(&conn),
            "SELECT hash_id FROM alert_hash",
            &[],
            |row| hash = row.id(0),
        )
        .unwrap();
        Uuid::from_bytes(hash.unwrap()).to_string()
    };
    health.ask(Asked::Definition { hash });
    assert_eq!(got(), ["definition true"]);
    assert!(!health.take(b"SomethingElse", b""));
}

#[test]
fn a_child_waits_comes_and_goes() {
    let directory = directory(RAISED);
    let daemon = Daemon::of(directory.path());
    let (stage, health) = (&daemon.stage, &daemon.stage.health);
    let guid = "11111111-0000-4000-8000-000000000000";
    let spec = crate::player::host_spec(guid, "child", 3600);
    let child = stage.hosts.define_host(&spec, health.clock()).unwrap();
    child.attach(health.clock()).unwrap();
    let mut rounds = Rounds::default();
    let mut run = |seconds| {
        for _ in 0..seconds {
            stage.clock.pass(1);
            for chart in child.charts() {
                stage.collect(&chart, &[("value", 15)]);
            }
            health.round(&mut rounds);
        }
    };
    let chart = stage.chart(&child, &chart("test.child"));
    assert!(!health.is_host_on(&child));
    run(5);
    assert!(health.alerts_of_chart(&chart).is_empty());

    let on = Child {
        is_on: true,
        delay: 10,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    assert!(health.is_host_on(&child));
    assert!(health.postponed_until(&child) > health.clock());
    run(5);
    assert!(health.counts_of_host(&child).of_health_d.warning == 0);
    run(10);
    assert_eq!(health.alerts_of_chart(&chart)[0].status, Status::Warning);

    health.child_disconnected(&child, true);
    assert!(health.alerts_of_chart(&chart).is_empty());
    let before = health.rounds_since_seen(&child);
    run(3);
    assert_eq!(health.rounds_since_seen(&child), before + 3);
    assert!(health.alerts_of_chart(&chart).is_empty());
    // the log knows that it ended
    let removed = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    assert_eq!(daemon.count(removed), 1);
}

/// One raised alert, and what was asked of it.
#[derive(Default)]
struct Others {
    pauses: std::sync::atomic::AtomicU32,
}

impl OtherAlerts for Others {
    fn transitions(&self, _: &Which, _: &dyn Fn() -> bool, _: &mut dyn FnMut(Transition<'_>)) {}
    fn definition(&self, _: [u8; 16]) -> Option<definition::Definition> {
        None
    }
    fn alerts(&self, _: &[u8; 16], _: &mut dyn FnMut(&Alert<'_>)) {}
    fn sums(&self, _: &[u8; 16]) -> Sums {
        Sums {
            critical: 1,
            ..Sums::default()
        }
    }
    fn pause(&self) {
        self.pauses.fetch_add(1, Ordering::Relaxed);
    }
    fn stop(&self) {}
}

#[test]
fn the_other_alerts_count_and_pause_after_a_sleep() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let others = Arc::new(Others::default());
    daemon.stage.health.set_others(others.clone());
    daemon.run(5, 15);
    let counts = daemon.stage.health.counts_of_host(&daemon.stage.local);
    assert_eq!(
        (counts.of_health_d.warning, counts.of_alerts_d.critical),
        (1, 1)
    );
    // the time of day goes on, the other clock does not
    daemon
        .stage
        .clock
        .realtime
        .fetch_add(3_600_000_000, Ordering::Relaxed);
    daemon.run(2, 15);
    assert_eq!(others.pauses.load(Ordering::Relaxed), 1);
}

#[test]
fn answers() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    daemon.run(5, 15);
    let (health, local) = (daemon.stage.health.clone(), daemon.stage.local.clone());

    let raised = written(|sink| health.alarms(&local, false, false, sink));
    let alarm = &raised["alarms"]["test.one.high"];
    assert_eq!(
        (&alarm["status"], &alarm["value_string"]),
        (&json!("WARNING"), &json!("15%"))
    );
    let values = written(|sink| health.alarms(&local, true, true, sink));
    assert_eq!(values["alarms"]["test.one.high"]["value"], json!(15));

    assert_eq!(health.count_alarms(&local, Counted::Raised, b""), 1);
    assert_eq!(
        health.count_alarms(&local, Counted::Raised, b"other.context"),
        0
    );
    assert_eq!(
        health.count_alarms(&local, Counted::With(Status::Clear), b""),
        0
    );

    let log = written(|sink| health.alarm_log(&local, 0, b"", sink).unwrap());
    let statuses: Vec<_> = log
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["status"].clone())
        .collect();
    assert_eq!(statuses, ["WARNING", "CLEAR", "UNINITIALIZED"]);
    let last = log[0]["unique_id"].as_i64().unwrap();
    let log = written(|sink| health.alarm_log(&local, last, b"", sink).unwrap());
    assert_eq!(log, json!([]));
    let log = written(|sink| health.alarm_log(&local, 0, b"test.two", sink).unwrap());
    assert_eq!(log, json!([]));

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
    assert!(list.begin_node(&local, 0));
    assert!(list.add_chart(&daemon.chart));
    let found = members(|place, sink| list.write(place, sink));
    assert_eq!(
        found["alert_instances"].as_array().unwrap().len(),
        1,
        "{found}"
    );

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

/// A laptop that was closed must not raise alerts on the gap before new samples are there.
#[test]
fn alerts_wait_after_the_computer_has_slept() {
    let directory = directory(RAISED);
    let conf = directory.path().join("netdata.conf");
    let settings = std::fs::read_to_string(&conf).unwrap();
    let option = "postpone alarms during hibernation for = 20s\n";
    std::fs::write(conf, settings + option).unwrap();
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    // the time of day goes on, the other clock does not
    let clock = daemon.stage.clock.clone();
    clock.realtime.fetch_add(3_600_000_000, Ordering::Relaxed);
    daemon.run(15, 15);
    assert_eq!(daemon.status(), Some(Status::Clear));
    daemon.run(10, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
}

#[test]
fn old_entries_are_deleted() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    daemon.run(5, 15);
    daemon.run(5, 1);
    let count = "SELECT COUNT(*) FROM health_log_detail";
    assert_eq!(daemon.count(count), 4);
    daemon.stage.health.clean_logs();
    assert_eq!(daemon.count(count), 4);
    daemon.stage.clock.pass(10 * 86_400);
    daemon.stage.health.clean_logs();
    // the last one of an alert that is still there stays
    assert_eq!(daemon.count(count), 1);
}

/// Charts come, change and go in other threads while the alerts are evaluated, read, and made anew.
#[test]
fn others_work_at_the_same_time() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let stage = &daemon.stage;
    let health = &stage.health;
    let has_ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..3)
            .map(|worker| {
                scope.spawn(move || {
                    for turn in 0..200 {
                        let id = format!("test.w{worker}x{}", turn % 3);
                        let chart = stage.chart(&stage.local, &chart(&id));
                        stage.clock.pass(1);
                        // another thread moves the clock as well
                        stage.collect(&chart, &[("value", 15)]);
                        if turn % 2 == 0 {
                            chart.set_obsolete(health.clock());
                            chart.remove();
                        }
                    }
                })
            })
            .collect();
        let (is_over, health) = (&has_ended, health);
        scope.spawn(move || {
            while !is_over.load(Ordering::Relaxed) {
                let _ = written(|sink| health.alarms(&stage.local, true, false, sink));
            }
        });
        scope.spawn(move || {
            while !is_over.load(Ordering::Relaxed) {
                health.reload();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let mut rounds = Rounds::default();
        while workers.iter().any(|worker| !worker.is_finished()) {
            health.round(&mut rounds);
            health.idle();
        }
        has_ended.store(true, Ordering::Relaxed);
    });
    // what is left has one alert each, and nothing else has one
    daemon.run(3, 15);
    let charts = daemon.stage.local.charts();
    for chart in &charts {
        assert_eq!(
            daemon.stage.health.alerts_of_chart(chart).len(),
            1,
            "{}",
            chart.id
        );
    }
    let all = daemon.stage.health.alerts_of_host(&daemon.stage.local);
    assert_eq!(all.len(), charts.len());
}

/// A daemon of which the hosts are archived a second after they went away.
fn short_lived(directory: &Path) -> Daemon {
    let mut daemon = Daemon::new(Setup {
        cleanup_hosts_after: 1,
        ..Setup::new(directory)
    });
    daemon.run(3, 15);
    daemon
}

impl Daemon {
    fn run_host(&mut self, host: &Arc<Host>, seconds: u32) {
        for _ in 0..seconds {
            self.stage.clock.pass(1);
            for chart in host.charts() {
                self.stage.collect(&chart, &[("value", 15)]);
            }
            self.round();
        }
    }

    fn raised(&self, host: &Host) -> u32 {
        self.stage.health.counts_of_host(host).of_health_d.warning
    }

    fn archive(&self, host: &Host) {
        self.stage.clock.pass(10);
        for _ in 0..3 {
            self.stage.hosts.clean_up(self.stage.health.clock());
        }
        assert!(host.flags().contains(HostFlags::ARCHIVED));
        assert!(host.charts().is_empty());
    }
}

const CHILD: &str = "11111111-0000-4000-8000-000000000000";

#[test]
fn a_host_that_is_back_from_the_archive_has_alerts_again() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    for turn in 0..3 {
        let child = daemon
            .stage
            .hosts
            .define_host(&spec, health.clock())
            .unwrap();
        let connection = child.attach(health.clock()).unwrap();
        health.child_connected(&child, &on);
        daemon.stage.chart(&child, &chart("test.child"));
        daemon.run_host(&child, 4);
        assert_eq!(daemon.raised(&child), 1, "turn {turn}");
        assert_eq!(health.alerts_of_host(&child).len(), 1);

        health.child_disconnected(&child, true);
        assert!(child.detach(connection, health.clock()));
        let host = Arc::clone(&child);
        drop(child);
        daemon.archive(&host);
        assert!(health.alerts_of_host(&host).is_empty());
        // told late: the host stays closed
        health.host_changed(&host);
        assert!(!health.of_host(&host).is_open());
    }
}

#[test]
fn a_change_that_is_told_after_the_removal_opens_nothing() {
    let directory = directory(RAISED);
    let daemon = short_lived(directory.path());
    let (stage, health) = (&daemon.stage, &daemon.stage.health);
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let child = Arc::clone(&stage.hosts.define_host(&spec, health.clock()).unwrap());
    assert!(health.of_host(&child).is_open());
    stage.hosts.remove_host(&child).unwrap();
    assert!(child.flags().contains(HostFlags::REMOVED));
    health.host_changed(&child);
    assert!(!health.of_host(&child).is_open());
}

#[test]
fn a_child_that_becomes_a_virtual_node_has_alerts() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let child = daemon
        .stage
        .hosts
        .define_host(&spec, health.clock())
        .unwrap();
    // nothing of it changes, so nobody is told
    child.claim_virtual(health.clock()).unwrap();
    daemon.stage.chart(&child, &chart("test.child"));
    daemon.run_host(&child, 4);
    assert_eq!(daemon.raised(&child), 1);
}

/// The chart gets a gap then, and its next samples are after the last ones.
#[test]
fn the_clock_steps_back() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 15);
    assert_eq!(daemon.told().len(), 1);
    daemon
        .stage
        .clock
        .realtime
        .fetch_sub(30_000_000, Ordering::Relaxed);
    daemon.run(20, 1);
    // nothing new was stored: the alert stays as it was
    assert_eq!(daemon.status(), Some(Status::Warning));
    daemon.run(20, 1);
    assert_eq!(daemon.status(), Some(Status::Clear));
    assert_eq!(daemon.told().len(), 1);
}

/// The samples of ten seconds ago are not looked at again.
#[test]
fn a_lookup_waits_until_the_clock_is_there_again() {
    let directory = directory(
        "template: high\non: test.load\nlookup: average -3s of value\nevery: 1s\nwarn: $this > 10\n",
    );
    let mut daemon = Daemon::of(directory.path());
    daemon.run(10, 1);
    daemon.run(6, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    let clock = daemon.stage.clock.clone();
    clock.realtime.fetch_sub(12_000_000, Ordering::Relaxed);
    let events = daemon.count("SELECT COUNT(*) FROM health_log_detail");
    daemon.run(20, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(
        daemon.count("SELECT COUNT(*) FROM health_log_detail"),
        events
    );
}

#[test]
fn messages_have_the_time_of_day() {
    let time = crate::clock::EngineTime::default();
    let list = |time| crate::messages::in_time_of_day(b"one=1000,two=2000", time).into_owned();
    assert_eq!(list(&time), b"one=1000,two=2000");
    time.follow(-30, 3000);
    assert_eq!(list(&time), b"one=970,two=1970");
    time.follow(20, 3020);
    assert_eq!(list(&time), b"one=990,two=1990");
    time.follow(60, 3080);
    assert_eq!(list(&time), b"one=1000,two=2000");
    // the clock was wrong for a while after 3040: what was before has its time again
    time.follow(-50, 3040);
    assert_eq!((time.ahead(), time.time_of_day(3041)), (50, 2991));
    assert_eq!(list(&time), b"one=1000,two=2000");
    assert_eq!(crate::messages::in_time_of_day(b"", &time), &b""[..]);
}

/// The clock of this computer was an hour ahead, and that of the child is right.
#[test]
fn alerts_of_a_child_go_on_when_the_clock_is_set_back() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let clock = daemon.stage.clock.clone();
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let child = daemon
        .stage
        .hosts
        .define_host(&spec, health.clock())
        .unwrap();
    child.attach(health.clock()).unwrap();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    let chart = daemon.stage.chart(&child, &chart("test.child"));
    let ahead = std::cell::Cell::new(3600);
    let mut run = |seconds: u32, value: i64| {
        for _ in 0..seconds {
            clock.pass(1);
            daemon
                .stage
                .collect_at(&chart, health.clock() - ahead.get(), &[("value", value)]);
            daemon.round();
        }
    };
    run(5, 15);
    let status = || health.alerts_of_chart(&chart)[0].status;
    assert_eq!(status(), Status::Warning);
    health.child_connected(&child, &Child { delay: 20, ..on });
    clock.realtime.fetch_sub(3_600_000_000, Ordering::Relaxed);
    ahead.set(0);
    run(15, 1);
    assert_eq!(status(), Status::Warning);
    // the delay is not an hour longer, and the alert is not off for an hour
    run(10, 1);
    assert_eq!(status(), Status::Clear);
    // what people see has the time of day
    let shown = written(|sink| health.alarms(&child, true, false, sink));
    let alert = shown["alarms"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let after = |name: &str| alert[name].as_i64().unwrap() - health.clock();
    assert!((-10..=0).contains(&after("last_status_change")), "{shown}");
    assert!((-10..=0).contains(&after("last_updated")), "{shown}");
    assert!((0..=10).contains(&after("next_update")), "{shown}");
    // somebody sets it ahead again
    clock.realtime.fetch_add(3_600_000_000, Ordering::Relaxed);
    ahead.set(3600);
    run(80, 15);
    assert_eq!(status(), Status::Warning);
    // The clock has made no events: raised, clear, raised. This computer has an alert as well, which is raised all the time.
    let conn = daemon.stage.database.lock().unwrap();
    let count = |sql: &str| {
        number(Db::patient(&conn), sql, &[])
            .unwrap()
            .unwrap_or_default()
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2"),
        0
    );
    let changes = |status: Status| {
        count(&format!(
            "SELECT COUNT(*) FROM health_log_detail WHERE new_status = {}",
            status as i32
        ))
    };
    assert_eq!([Status::Warning, Status::Clear].map(changes), [3, 1]);
}

fn resident_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    line.and_then(|line| line.split_whitespace().next()?.parse().ok())
        .unwrap_or_default()
}

/// Each method and each option, over samples that a daemon in C collected as well.
#[test]
fn lookups_have_the_values_of_c() {
    let recorded: Value = serde_json::from_str(include_str!("testdata/lookups.json")).unwrap();
    let list = |of: &Value, key: &str| of[key].as_array().unwrap().clone();
    let lookups = list(&recorded, "lookups");
    let rules: String = lookups
        .iter()
        .enumerate()
        .map(|(number, of)| {
            let text = |key: &str| of[key].as_str().unwrap();
            let (on, lookup) = (text("on"), text("lookup"));
            format!(
                "template: look{number}\non: {on}\nlookup: {lookup}\nevery: 1s\nwarn: $this > 0\n\n"
            )
        })
        .collect();
    let directory = directory(&rules);
    let clock = TestClock::at(0);
    let start = recorded["start_us"].as_u64().unwrap();
    let set = |second: u64, offset: i64| {
        let passed = (second * 1_000_000).saturating_add_signed(offset);
        clock.set(start + passed, 86_400_000_000 + passed);
    };
    set(0, 0);
    let stage = Stage::new(Setup {
        clock: clock.clone(),
        ..Setup::new(directory.path())
    });
    let mut charts: Vec<_> = list(&recorded, "charts")
        .iter()
        .map(|of| {
            let samples = list(of, "samples").into_iter().peekable();
            (stage.chart(&stage.local, of), samples)
        })
        .collect();
    let mut collect = |until: u64| {
        for (chart, samples) in &mut charts {
            let second = |sample: &Value| sample[0].as_u64().unwrap();
            while let Some(sample) = samples.next_if(|sample| second(sample) <= until) {
                set(second(&sample), 0);
                let dimensions = chart.dimensions();
                let ids = dimensions.iter().map(|dimension| &*dimension.id);
                let values: Vec<_> = ids
                    .zip(&sample.as_array().unwrap()[1..])
                    .filter_map(|(id, value)| Some((id, value.as_i64()?)))
                    .collect();
                let at = start + second(&sample) * 1_000_000;
                stage.collect_at_us(chart, at, &values);
            }
        }
    };
    let (mut rounds, mut compared) = (Rounds::default(), 0);
    for (place, round) in list(&recorded, "rounds").iter().enumerate() {
        let (second, is_after) = (round[0].as_u64().unwrap(), round[1].as_bool().unwrap());
        collect(second - u64::from(!is_after));
        set(second, if is_after { 1000 } else { -1000 });
        stage.health.round(&mut rounds);
        let values: HashMap<String, f64> = stage
            .local
            .charts()
            .iter()
            .flat_map(|chart| stage.health.alerts_of_chart(chart))
            .map(|alert| (alert.name, alert.value))
            .collect();
        for (number, of) in lookups.iter().enumerate() {
            let expected = &of["values"][place];
            if expected == "none" {
                continue;
            }
            let expected = expected.as_f64().unwrap_or(f64::NAN);
            let value = values[&format!("look{number}")];
            // The samples were some microseconds apart from their seconds, which a rate shows.
            let error = if of["on"] == "t.rates" { 1e-2 } else { 1e-9 };
            let is_near = (value - expected).abs() <= error * expected.abs();
            assert!(
                is_near || value.is_nan() && expected.is_nan(),
                "{of} at {second}: {value} instead of {expected}"
            );
            compared += 1;
        }
    }
    assert!(compared > 2000, "{compared}");
}

/// The host has alerts from before, but nobody has told of the retention of its log since the start.
#[test]
fn old_entries_of_a_child_that_is_away_are_deleted() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 1);
    daemon.run(5, 15);
    daemon.run(5, 1);
    let away = Uuid::from_u128(77);
    let guid = away.to_string();
    let spec = crate::player::host_spec(&guid, "child", 60);
    let stage = &daemon.stage;
    stage
        .hosts
        .define_host(&spec, stage.health.clock())
        .unwrap();
    let id = away.into_bytes();
    crate::sql::run(
        Db::patient(&stage.database.lock().unwrap()),
        "UPDATE health_log SET host_id = @host_id",
        &[crate::sql::Value::Id(&id)],
    )
    .unwrap();
    let count = "SELECT COUNT(*) FROM health_log_detail";
    stage.health.clean_logs();
    assert_eq!(daemon.count(count), 4);
    daemon.stage.clock.pass(10 * 86_400);
    daemon.stage.health.clean_logs();
    assert_eq!(daemon.count(count), 1);
}

/// `health log retention` of `stream.conf`: the daemon itself keeps its log for five days.
#[test]
fn the_log_of_a_child_has_its_own_retention() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 1);
    daemon.run(3, 15);
    daemon.run(3, 1);
    let health = daemon.stage.health.clone();
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let child = daemon
        .stage
        .hosts
        .define_host(&spec, health.clock())
        .unwrap();
    child.attach(health.clock()).unwrap();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    let chart = daemon.stage.chart(&child, &chart("test.child"));
    for value in [15, 1] {
        for _ in 0..3 {
            daemon.stage.clock.pass(1);
            daemon.stage.collect(&chart, &[("value", value)]);
            daemon.round();
        }
    }
    let of = |daemon: &Daemon, host: &Uuid| {
        let conn = daemon.stage.database.lock().unwrap();
        let sql = "SELECT COUNT(*) FROM health_log_detail d, health_log l \
                   WHERE d.health_log_id = l.health_log_id AND l.host_id = @host_id";
        let id = host.as_bytes();
        number(Db::patient(&conn), sql, &[crate::sql::Value::Id(id)])
            .unwrap()
            .unwrap_or_default()
    };
    let own = daemon.stage.local.machine_guid;
    let theirs = Uuid::parse_str(CHILD).unwrap();
    let before = (of(&daemon, &own), of(&daemon, &theirs));
    // more than the retention of the child, less than that of the daemon
    daemon.stage.clock.pass(2 * 86_400);
    health.clean_logs();
    assert_eq!(of(&daemon, &own), before.0);
    assert!(of(&daemon, &theirs) < before.1, "{before:?}");
}

#[test]
fn numbers_of_a_damaged_log_do_no_harm() {
    let columns = [
        "unique_id",
        "alarm_event_id",
        "updates_id",
        "when_key",
        "duration",
        "non_clear_duration",
        "delay_up_to_timestamp",
        "delay",
        "exec_run_timestamp",
        "last_repeat",
        "global_id",
    ];
    let numbers = [
        "9223372036854775807",
        "-9223372036854775808",
        "9223372036854775806",
        "4294967295",
        "4294967294",
        "4294967293",
        "4294967290",
        "1e308",
        "-1",
    ];
    for number in numbers {
        for column in columns.iter().copied().chain(["all"]) {
            let directory = directory(RAISED);
            let mut daemon = Daemon::of(directory.path());
            daemon.run(5, 1);
            daemon.run(5, 15);
            let columns = if column == "all" {
                &columns[..]
            } else {
                &[column]
            };
            for column in columns {
                let sql = format!("UPDATE OR REPLACE health_log_detail SET {column} = {number}");
                crate::sql::run(
                    Db::patient(&daemon.stage.database.lock().unwrap()),
                    &sql,
                    &[],
                )
                .unwrap();
            }
            for value in [15, 1] {
                daemon = daemon.restart(directory.path(), false);
                daemon.run(5, value);
                daemon.run(5, 15);
                daemon.run(5, 1);
                let status = daemon.stage.health.alerts_of_host(&daemon.stage.local);
                assert_eq!(status.len(), 1, "{column} = {number}");
                daemon.stage.health.clean_logs();
            }
        }
    }
}

/// Prints how long a round takes with 1,000 hosts of 100 alerts each. Half of them have a lookup.
#[test]
#[ignore = "a measurement: it takes long, and more than 1 GiB"]
fn a_round_over_many_hosts() {
    let hosts_wanted =
        std::env::var("NETDATA_TEST_HOSTS").map_or(1000, |count| count.parse().unwrap());
    const CHARTS: usize = 10;
    let rules: String = (0..10)
        .map(|rule| {
            let value = if rule % 2 == 0 { "calc: $value" } else { "lookup: average -10s of value" };
            format!("template: rule{rule}\non: test.load\nevery: 10s\n{value}\nwarn: $this > 1{rule}\n\n")
        })
        .collect();
    let directory = directory(&rules);
    let stage = Stage::new(Setup {
        history: 60,
        ..Setup::new(directory.path())
    });
    let health = &stage.health;
    let empty = resident_kib();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    let hosts: Vec<_> = (0..hosts_wanted)
        .map(|number| {
            let guid = Uuid::from_u128(number as u128 + 1).to_string();
            let spec = crate::player::host_spec(&guid, "child", 60);
            let host = stage.hosts.define_host(&spec, health.clock()).unwrap();
            host.attach(health.clock()).unwrap();
            health.child_connected(&host, &on);
            for number in 0..CHARTS {
                stage.chart(&host, &chart(&format!("test.chart{number}")));
            }
            host
        })
        .collect();
    let with_charts = resident_kib();
    let collect = |value| {
        stage.clock.pass(1);
        for host in &hosts {
            for chart in host.charts() {
                stage.collect(&chart, &[("value", value)]);
            }
        }
    };
    for _ in 0..12 {
        collect(1);
    }
    let mut rounds = Rounds::default();
    let mut round = |what: &str| {
        let start = std::time::Instant::now();
        health.round(&mut rounds);
        println!("{what}: {:?}", start.elapsed());
    };
    round("alerts are made, and evaluated for the first time");
    collect(1);
    round("nothing is due");
    for turn in 0..3 {
        for _ in 0..10 {
            collect(1);
        }
        round(&format!("all are evaluated, turn {turn}"));
    }
    for _ in 0..10 {
        collect(1);
    }
    let alerts: usize = hosts
        .iter()
        .map(|host| health.alerts_of_host(host).len())
        .sum();
    assert_eq!(alerts, hosts_wanted * 100);
    println!(
        "{alerts} alerts; KiB for charts {}, then for alerts {}; memory() {:?}",
        with_charts - empty,
        resident_kib() - with_charts,
        health.memory()
    );
    for _ in 0..10 {
        collect(100);
    }
    round("all are raised, with their messages");
}

/// A child with its charts, and what takes it away once when a probe calls.
struct Leaving {
    child: Arc<Host>,
    charts: Vec<Arc<Chart>>,
    calls: AtomicUsize,
}

const ON: Child = Child {
    is_on: true,
    delay: 0,
    log_retention: 86_400,
};

impl Leaving {
    fn new(daemon: &Daemon) -> Arc<Self> {
        let (stage, health) = (&daemon.stage, &daemon.stage.health);
        let spec = crate::player::host_spec(CHILD, "child", 3600);
        let pin = stage.hosts.define_host(&spec, health.clock()).unwrap();
        pin.attach(health.clock()).unwrap();
        let child = Arc::clone(&pin);
        drop(pin);
        health.child_connected(&child, &ON);
        let charts = (0..4)
            .map(|number| stage.chart(&child, &chart(&format!("test.child{number}"))))
            .collect();
        Arc::new(Self {
            child,
            charts,
            calls: AtomicUsize::new(0),
        })
    }

    /// The child disconnects at this call.
    fn at(self: &Arc<Self>, call: usize) -> Box<dyn Fn(&Health) + Send + Sync> {
        let leaving = Arc::clone(self);
        Box::new(move |health| {
            if leaving.calls.fetch_add(1, Ordering::Relaxed) == call {
                health.child_disconnected(&leaving.child, true);
            }
        })
    }

    /// It comes back, and each chart has its alert again.
    fn comes_back(&self, daemon: &mut Daemon) {
        daemon.run_host(&self.child, 2);
        assert_eq!(daemon.stage.health.alerts_of_host(&self.child).len(), 0);
        daemon.stage.health.child_connected(&self.child, &ON);
        daemon.run_host(&self.child, 4);
        let alerts = daemon.stage.health.alerts_of_host(&self.child);
        assert_eq!(alerts.len(), self.charts.len());
    }
}

#[test]
fn a_child_that_leaves_while_its_first_alerts_are_made_gets_them_when_it_is_back() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let leaving = Leaving::new(&daemon);
    let probe = &daemon.stage.health.probe;
    assert!(probe.beginning.set(leaving.at(0)).is_ok());
    leaving.comes_back(&mut daemon);
}

#[test]
fn a_child_that_leaves_during_a_reload_gets_its_alerts_when_it_is_back() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let leaving = Leaving::new(&daemon);
    daemon.run_host(&leaving.child, 4);
    let health = daemon.stage.health.clone();
    assert_eq!(health.alerts_of_host(&leaving.child).len(), 4);
    // the local host has one chart, so the second call is about a chart of the child at the latest
    assert!(health.probe.attaching.set(leaving.at(2)).is_ok());
    health.reload();
    leaving.comes_back(&mut daemon);
}

#[test]
fn a_child_that_leaves_while_its_new_charts_get_alerts_gets_them_when_it_is_back() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let leaving = Leaving::new(&daemon);
    daemon.run_host(&leaving.child, 4);
    let health = daemon.stage.health.clone();
    health.child_disconnected(&leaving.child, true);
    health.child_connected(&leaving.child, &ON);
    assert!(health.probe.attaching.set(leaving.at(1)).is_ok());
    leaving.comes_back(&mut daemon);
}

fn run_sql(database: &Database, sql: &str) {
    database.lock().unwrap().execute_batch(sql).unwrap();
}

#[test]
fn events_that_wait_together_get_one_row_each_with_what_changed_since() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let health = daemon.stage.health.clone();
    // the second reload changes events of the first that are not in the database yet
    health.reload();
    health.reload();
    health.save_waiting();
    let entries = health.of_host(&daemon.stage.local).log.entries();
    let twice = "SELECT COUNT(*) - COUNT(DISTINCT unique_id) FROM health_log_detail";
    assert_eq!(daemon.count(twice), 0);
    assert!(entries.len() >= 5);
    for entry in entries {
        let found = format!(
            "SELECT COUNT(*) FROM health_log_detail WHERE unique_id = {} AND updated_by_id = {}",
            entry.event.number,
            entry.now().updated_by
        );
        assert_eq!(daemon.count(&found), 1, "{}", entry.event.number);
    }
}

#[test]
fn an_event_that_the_database_refuses_does_not_keep_others_of_its_batch_out() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    let health = daemon.stage.health.clone();
    run_sql(
        &daemon.stage.database,
        "CREATE TEMP TRIGGER no_end BEFORE INSERT ON health_log_detail WHEN new.new_status = -2 \
         BEGIN SELECT RAISE(ABORT, 'no'); END",
    );
    let ends = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    let all = "SELECT COUNT(*) FROM health_log_detail";
    let before = daemon.count(all);
    health.reload();
    health.save_waiting();
    assert_eq!(daemon.count(ends), 0);
    assert!(daemon.count(all) > before);
    run_sql(&daemon.stage.database, "DROP TRIGGER no_end");
    daemon.run(2, 15);
    assert_eq!(daemon.count(ends), 1);
}

/// The trigger rolls the whole transaction back, as SQLite does by itself on a full disk.
#[test]
fn a_transaction_that_the_database_rolls_back_stores_no_event_twice() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::new(Setup {
        cloud: Arc::new(Server::default()),
        ..Setup::new(directory.path())
    });
    daemon.stage.local.node_id.store(Some(Arc::new(NODE)));
    daemon.run(3, 15);
    let health = daemon.stage.health.clone();
    run_sql(
        &daemon.stage.database,
        "CREATE TEMP TRIGGER full BEFORE INSERT ON alert_queue WHEN new.status = -2 \
         BEGIN SELECT RAISE(ROLLBACK, 'full'); END",
    );
    health.reload();
    health.save_waiting();
    run_sql(&daemon.stage.database, "DROP TRIGGER full");
    daemon.run(2, 15);
    let twice = "SELECT COUNT(*) - COUNT(DISTINCT unique_id) FROM health_log_detail";
    assert_eq!(daemon.count(twice), 0);
    let ends = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    assert_eq!(daemon.count(ends), 1);
}

#[test]
fn a_file_as_notepad_of_windows_saves_it_is_read() {
    let rules = format!("\u{feff}{}", RAISED.replace('\n', "\r\n"));
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
}

#[test]
fn a_script_that_is_not_supported_is_not_tried() {
    let own = format!(
        "{}exec: /own\n",
        RAISED.replace("template: ", "template: own_")
    );
    let directory = directory(&format!("{RAISED}\n\n{own}"));
    let mut daemon = Daemon::new(Setup {
        is_script_supported: false,
        ..Setup::new(directory.path())
    });
    daemon.run(3, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert!(daemon.stage.health.is_silenced(b"", b"rule", b"", b""));
    daemon.stage.health.finish_messages();
    let lines = daemon.stage.scripts.take();
    let scripts: Vec<_> = lines.iter().map(|line| &*line[0]).collect();
    assert_eq!(scripts, ["/own"]);
    // both are in the history, and nothing waits or has failed
    let raised = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3";
    assert_eq!(daemon.count(raised), 2);
    let tried = "SELECT COUNT(*) FROM health_log_detail WHERE exec_run_timestamp > 0";
    assert_eq!(daemon.count(tried), 1);
}
