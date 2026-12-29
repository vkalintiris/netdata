// SPDX-License-Identifier: GPL-3.0-or-later
//! What the scenarios of [`player`](crate::player) do not reach.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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

use crate::health::lock;
use crate::log::MOST_REFUSED;
use crate::page::{self, Command, Item, ROOT, Request, id_of};
use crate::player::{Setup, Stage};
use crate::sql::{each, number};
use crate::{
    Child, Cloud, Counted, Delivery, Health, HistoryQuestion, OtherAlerts, Page, Processes, Rounds,
    STOPPED, Scripts, Sums, ToCloud, Which,
};

const RAISED: &str = "template: high\non: test.load\nclass: Errors\nto: sysadmin\nevery: 1s\ncalc: $value\n\
    units: %\nwarn: $this > 10\ncrit: $this > 20\ninfo: it is high\n";

const NODE: Uuid = Uuid::from_u128(0x11);
const CLAIM: Uuid = Uuid::from_u128(0x22);

/// A daemon with one chart, whose rounds are played.
struct Daemon {
    stage: Stage,
    rounds: Rounds,
    next: i64,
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
            next: 0,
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
        if health.clock() >= self.next {
            self.next = health.round(&mut self.rounds);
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
        number(&conn, sql, &[]).unwrap().unwrap_or_default()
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

#[test]
fn messages_wait_for_a_free_place_and_a_script_that_hangs_is_stopped() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let charts: Vec<_> = (0..100)
        .map(|number| {
            let chart = chart(&format!("test.chart{number}"));
            daemon.stage.chart(&daemon.stage.local, &chart)
        })
        .collect();
    let scripts = daemon.stage.scripts.clone();
    scripts.hangs.store(true, Ordering::Relaxed);
    for value in [1, 1, 1, 15, 15] {
        daemon.stage.clock.pass(1);
        for chart in &charts {
            daemon.stage.collect(chart, &[("value", value)]);
        }
        daemon.round();
    }
    assert_eq!(scripts.take().len(), 64);
    daemon.run(20, 1);
    assert_eq!(scripts.take().len(), 0);
    daemon.run(15, 1);
    assert_eq!(scripts.take().len(), 36);
    let stopped = format!("SELECT COUNT(*) FROM health_log_detail WHERE exec_code = {STOPPED}");
    assert_eq!(daemon.count(&stopped), 64);
}

#[test]
fn processes_end_with_a_code() {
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
        let mut script = processes.start(line.into()).unwrap();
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
        each(&conn, "SELECT hash_id FROM alert_hash", &[], |row| {
            hash = row.id(0)
        })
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
    daemon.next -= 30;
    daemon.run(20, 1);
    // nothing new was stored: the alert stays as it was
    assert_eq!(daemon.status(), Some(Status::Warning));
    daemon.run(20, 1);
    assert_eq!(daemon.status(), Some(Status::Clear));
    assert_eq!(daemon.told().len(), 1);
}

fn resident_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    line.and_then(|line| line.split_whitespace().next()?.parse().ok())
        .unwrap_or_default()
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
