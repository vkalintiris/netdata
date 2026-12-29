// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::BTreeMap;

use nd_sqlite::{Location, rusqlite};

use super::*;
use crate::busy::{Access, Busy};

fn fail(daemon: &Daemon, fails: bool) {
    daemon.stage.scripts.fails.store(fails, Ordering::Relaxed);
}

fn statuses(daemon: &Daemon) -> Vec<String> {
    let started = daemon.started();
    started.into_iter().map(|[_, status, _]| status).collect()
}

/// It may have done its work before it hung.
#[test]
fn a_clear_whose_script_took_too_long_is_told() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    daemon.told();
    hang(&daemon, true);
    daemon.run(40, 1);
    assert_eq!(statuses(&daemon), ["CLEAR"]);
    let mut daemon = daemon.restart(directory.path(), true);
    daemon.run(4, 1);
    assert_eq!(daemon.told(), []);
}

#[test]
fn a_locked_database_does_not_hold_up_the_alerts() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::new(Setup {
        database: crate::player::database(Location::Directory(directory.path().into())),
        ..Setup::new(directory.path())
    });
    let charts = daemon.charts(20);
    daemon.run_charts(3, &charts, 1);
    let events = "SELECT COUNT(*) FROM health_log_detail";
    let before = daemon.count(events);
    let other = rusqlite::Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = std::time::Instant::now();
    daemon.run_charts(3, &charts, 15);
    // One statement was tried, and is refused after about 4 seconds. Each of the alerts has several.
    let took = start.elapsed();
    assert!(took < Duration::from_secs(12), "{took:?}");
    assert_eq!(daemon.started().len(), charts.len());
    assert_eq!(daemon.count(events), before);
    other.execute_batch("ROLLBACK").unwrap();
    // the end does not wait for the next attempt
    daemon.stage.health.stop();
    daemon.stage.health.run();
    assert_eq!(daemon.count(events), before + charts.len() as i64);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3 AND flags & 4";
    assert_eq!(daemon.count(sent), charts.len() as i64);
}

#[test]
fn a_database_that_refuses_gets_rest() {
    let clock = TestClock::at(1_700_000_000);
    let busy = Busy::new(clock.clone());
    let locked = || {
        let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
        Err::<(), _>(rusqlite::Error::SqliteFailure(code, None))
    };
    let database = crate::player::database(Location::Memory);
    let conn = database.lock().unwrap();
    let db = Db::new(&conn, &busy);
    let tries = std::cell::Cell::new(0);
    let try_for = |seconds: u32, access: Access, is_locked: bool| {
        tries.set(0);
        for _ in 0..seconds {
            clock.pass(1);
            let _ = db.with(access, |_| {
                tries.set(tries.get() + 1);
                if is_locked { locked() } else { Ok(()) }
            });
        }
        tries.get()
    };
    // after 5, 10, 20, 40 and then 60 seconds
    assert_eq!(try_for(600, Access::Write, true), 13);
    assert!(!busy.is_for_now());
    // who writes does not hold up who reads
    assert_eq!(try_for(10, Access::Read, false), 10);
    clock.pass(60);
    assert_eq!(try_for(10, Access::Write, false), 10);
    assert_eq!(try_for(4, Access::Write, true), 1);
    assert!(busy.is_for_now());
    busy.end();
    assert_eq!(try_for(600, Access::Write, true), 1);
    // what is wrong with one statement does not count for the others
    let busy = Busy::new(clock.clone());
    let db = Db::new(&conn, &busy);
    assert!(crate::sql::run(db, "DELETE FROM nothing", &[]).is_err());
    assert!(!db.rests(Access::Write));
}

/// While the database is locked at the start, a host waits for its log. It would have new alerts otherwise.
#[test]
fn a_host_does_not_begin_without_its_log() {
    let directory = directory(RAISED);
    let file = || crate::player::database(Location::Directory(directory.path().into()));
    let mut daemon = Daemon::new(Setup {
        database: file(),
        ..Setup::new(directory.path())
    });
    daemon.run(4, 15);
    let clock = daemon.stage.clock.clone();
    drop(daemon);
    clock.pass(3);
    let mut daemon = Daemon::new(Setup {
        database: file(),
        clock,
        ..Setup::new(directory.path())
    });
    // so that the log is the first thing that is refused
    daemon.stage.health.save_waiting();
    let other = rusqlite::Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    daemon.run(3, 15);
    assert_eq!(daemon.status(), None);
    other.execute_batch("ROLLBACK").unwrap();
    daemon.run(10, 15);
    assert_eq!(daemon.status(), Some(Status::Warning));
    assert_eq!(daemon.count("SELECT COUNT(*) FROM health_log"), 1);
    let removed = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = -2";
    assert_eq!(daemon.count(removed), 1);
}

#[test]
fn a_child_whose_clock_is_ahead_goes_on_when_the_clock_is_set_back() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let clock = daemon.stage.clock.clone();
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let hosts = daemon.stage.hosts.clone();
    let child = hosts.define_host(&spec, health.clock()).unwrap();
    child.attach(health.clock()).unwrap();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    let chart = daemon.stage.chart(&child, &chart("test.child"));
    let mut of_child = health.clock() + 8;
    let mut run = |seconds: u32, value: Option<i64>| {
        for _ in 0..seconds {
            clock.pass(1);
            of_child += 1;
            if let Some(value) = value {
                let at = of_child;
                daemon.stage.collect_at(&chart, at, &[("value", value)]);
            }
            daemon.round();
        }
    };
    let status = || health.alerts_of_chart(&chart)[0].status;
    // longer than the step: the samples of the child have to begin before the time of now
    run(50, Some(1));
    assert_eq!(status(), Status::Clear);
    clock.realtime.fetch_sub(30_000_000, Ordering::Relaxed);
    // no new sample
    run(5, None);
    run(5, Some(15));
    assert_eq!(status(), Status::Warning);
    run(5, Some(1));
    assert_eq!(status(), Status::Clear);
}

/// The clock went ahead for a minute, and was put right.
#[test]
fn a_step_that_is_undone_leaves_no_trace() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(5, 15);
    let changed = |daemon: &Daemon| {
        let shown = written(|sink| {
            let stage = &daemon.stage;
            stage.health.alarms(&stage.local, true, false, sink);
        });
        let alerts = shown["alarms"].as_object().unwrap();
        let alert = alerts.values().next().unwrap();
        alert["last_status_change"].as_i64().unwrap()
    };
    let before = changed(&daemon);
    let clock = daemon.stage.clock.clone();
    clock.realtime.fetch_add(3_600_000_000, Ordering::Relaxed);
    daemon.run(70, 15);
    clock.realtime.fetch_sub(3_600_000_000, Ordering::Relaxed);
    daemon.run(20, 15);
    assert_eq!(changed(&daemon), before);
}

/// The history that the user wants is shorter than the alert.
#[test]
fn the_end_of_a_long_alert_is_told() {
    let rules = RAISED.replace("to: ", "delay: down 1m\nto: ");
    for is_restarted in [false, true] {
        let directory = directory(&rules);
        let mut daemon = Daemon::of(directory.path());
        daemon.run(3, 1);
        daemon.run(3, 15);
        assert_eq!(statuses(&daemon), ["WARNING"]);
        daemon.stage.clock.pass(10 * 86_400);
        daemon.run(70, 15);
        daemon.stage.health.clean_logs();
        // the message of the end is decided after the delay
        daemon.run(5, 1);
        assert_eq!(daemon.status(), Some(Status::Clear));
        daemon.stage.health.clean_logs();
        let mut daemon = if is_restarted {
            daemon.restart(directory.path(), true)
        } else {
            daemon
        };
        daemon.run(70, 1);
        assert_eq!(statuses(&daemon), ["CLEAR"], "{is_restarted}");
    }
}

/// Else an alert that is raised again after years would count as told.
#[test]
fn what_was_told_of_an_alert_that_is_over_is_forgotten() {
    let rules = RAISED.replace("to: ", "options: no-clear-notification\nto: ");
    let directory = directory(&rules);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 15);
    daemon.run(3, 1);
    assert_eq!(statuses(&daemon), ["WARNING"]);
    daemon.stage.clock.pass(10 * 86_400);
    daemon.run(70, 1);
    daemon.stage.health.clean_logs();
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE flags & 4";
    assert_eq!(daemon.count(sent), 0);
    daemon.run(3, 15);
    assert_eq!(statuses(&daemon), ["WARNING"]);
}

#[test]
fn a_message_that_does_not_start_holds_up_no_other() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    let charts = daemon.charts(40);
    daemon.run_charts(3, &charts, 1);
    let (bad, good) = charts.split_at(10);
    *lock(&daemon.stage.scripts.bad) = Some("CRITICAL");
    daemon.run_charts(1, bad, 25);
    daemon.run_charts(1, good, 15);
    assert_eq!(daemon.started().len(), good.len());
    daemon.run_charts(2, &good[..5], 1);
    assert_eq!(statuses(&daemon), ["CLEAR"; 5]);
    // a line that can be started later is
    *lock(&daemon.stage.scripts.bad) = None;
    daemon.run_charts(3, bad, 25);
    assert_eq!(statuses(&daemon), ["CRITICAL"; 10]);
}

/// In C its script would have started before the host was archived.
#[test]
fn a_message_that_waits_is_sent_although_its_host_is_archived() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let spec = crate::player::host_spec(CHILD, "child", 3600);
    let hosts = daemon.stage.hosts.clone();
    let child = hosts.define_host(&spec, health.clock()).unwrap();
    let connection = child.attach(health.clock()).unwrap();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    health.child_connected(&child, &on);
    daemon.stage.chart(&child, &chart("test.child"));
    daemon.started();
    fail(&daemon, true);
    daemon.run_host(&child, 4);
    health.child_disconnected(&child, true);
    assert!(child.detach(connection, health.clock()));
    let host = Arc::clone(&child);
    drop(child);
    daemon.archive(&host);
    fail(&daemon, false);
    daemon.round();
    let [chart, status, _] = &daemon.started()[0];
    assert_eq!([&**chart, &**status], ["test.child", "WARNING"]);
    let sent = "SELECT COUNT(*) FROM health_log_detail WHERE new_status = 3 AND flags & 4";
    assert_eq!(daemon.count(sent), 2);
}

#[test]
fn an_alert_that_flaps_does_not_fill_the_queue() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::of(directory.path());
    daemon.run(3, 1);
    fail(&daemon, true);
    for value in [25, 15, 1].repeat(7) {
        daemon.run(1, value);
        let (waiting, is_right) = daemon.stage.health.waiting_messages();
        assert!(is_right);
        assert!(waiting.iter().all(|count| *count <= 2), "{waiting:?}");
    }
    fail(&daemon, false);
    daemon.run(3, 1);
    assert_eq!(statuses(&daemon), ["CRITICAL", "CLEAR"]);
    // the others are decided
    let open = "SELECT COUNT(*) FROM health_log_detail WHERE NOT flags & 1";
    assert_eq!(daemon.count(open), 0);
}

#[test]
fn a_message_does_not_wait_for_ever_for_those_of_higher_urgency() {
    let directory = directory(RAISED);
    let mut daemon = Daemon::new(Setup {
        scripts_at_once: 8,
        ..Setup::new(directory.path())
    });
    let charts = daemon.charts(160);
    daemon.run_charts(3, &charts, 1);
    daemon.run(3, 1);
    hang(&daemon, true);
    daemon.run_charts(1, &charts[..8], 25);
    daemon.run(1, 15);
    daemon.run_charts(1, &charts[8..], 25);
    // eight of them each 30 seconds: ten minutes for all
    let mut waited = 0;
    while !statuses(&daemon).contains(&"WARNING".to_owned()) {
        daemon.run(1, 15);
        waited += 1;
        assert!(waited < 400);
    }
    assert!(waited > 280, "{waited}");
}

/// The same numbers for the same seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % end
    }
}

/// What people know of one alert.
#[derive(Default)]
struct Known {
    /// The number of the event, and the status.
    last: Option<(u32, String)>,
    /// The daemon has started again since, and tells once more what is raised.
    is_new_start: bool,
    /// The daemon ended while the last script ran.
    is_cut_off: bool,
}

impl Known {
    fn hear(&mut self, event: u32, status: &str) {
        if let Some((before, last)) = &self.last {
            assert!(event > *before, "{status} {event} after {last} {before}");
            let is_clear = status == "CLEAR";
            let may_be_again = if is_clear {
                self.is_cut_off
            } else {
                self.is_new_start
            };
            assert!(last != status || may_be_again, "{status} twice");
        } else {
            assert_ne!(status, "CLEAR", "of nothing");
        }
        *self = Self {
            last: Some((event, status.to_owned())),
            ..Self::default()
        };
    }
}

const PLACES: usize = 4;

struct Game {
    daemon: Daemon,
    charts: Vec<Arc<Chart>>,
    values: Vec<i64>,
    known: BTreeMap<String, Known>,
    /// The alert of each script of this daemon.
    started: Vec<String>,
}

impl Game {
    fn second(&mut self) {
        let stage = &self.daemon.stage;
        stage.clock.pass(1);
        for (chart, value) in self.charts.iter().zip(&self.values) {
            stage.collect(chart, &[("value", *value)]);
        }
        self.daemon.round();
        self.check();
    }

    fn check(&mut self) {
        let stage = &self.daemon.stage;
        for line in stage.scripts.take() {
            let known = self.known.entry(line[8].clone()).or_default();
            known.hear(line[5].parse().unwrap(), &line[9]);
            self.started.push(line[8].clone());
        }
        assert!(lock(&stage.scripts.running).len() <= PLACES);
        let (waiting, is_right) = stage.health.waiting_messages();
        assert!(is_right);
        assert!(waiting.iter().all(|count| *count <= 2), "{waiting:?}");
    }

    fn restart(mut self, directory: &Path, is_killed: bool) -> Self {
        // of the others a daemon that is not killed sees the end
        let mut cut_off = lock(&self.daemon.stage.scripts.running).clone();
        cut_off.retain(|_, hangs| is_killed || *hangs);
        if !is_killed {
            self.daemon.stage.health.stop();
            self.daemon.stage.health.run();
            self.check();
        }
        let clock = self.daemon.stage.clock.clone();
        let database = self.daemon.stage.database.clone();
        for number in cut_off.into_keys() {
            // it is the last one of its alert: none can follow it while it runs
            self.known
                .get_mut(&self.started[number])
                .unwrap()
                .is_cut_off = true;
        }
        for known in self.known.values_mut() {
            known.is_new_start = true;
        }
        drop(self.daemon);
        clock.pass(3);
        let daemon = Daemon::new(Setup {
            clock,
            database,
            scripts_at_once: PLACES,
            ..Setup::new(directory)
        });
        let charts = daemon.charts(self.charts.len());
        Self {
            daemon,
            charts,
            values: self.values,
            known: self.known,
            started: Vec::new(),
        }
    }
}

fn play(seed: u64) {
    let mut dice = Dice(seed);
    let directory = directory(RAISED);
    let daemon = Daemon::new(Setup {
        scripts_at_once: PLACES,
        ..Setup::new(directory.path())
    });
    let charts = daemon.charts(5);
    let mut game = Game {
        values: vec![1; charts.len()],
        charts,
        daemon,
        known: BTreeMap::new(),
        started: Vec::new(),
    };
    for _ in 0..300 {
        match dice.below(30) {
            0..19 => {
                let chart = dice.below(5) as usize;
                game.values[chart] = [1, 15, 25][dice.below(3) as usize];
            }
            19..23 => hang(&game.daemon, dice.below(2) == 0),
            23 => {
                // shorter than the attempts for one message
                fail(&game.daemon, true);
                for _ in 0..dice.below(8) {
                    game.second();
                }
                fail(&game.daemon, false);
            }
            24 => (0..dice.below(40)).for_each(|_| game.second()),
            25 => game = game.restart(directory.path(), dice.below(8) != 0),
            _ => {}
        }
        for _ in 0..dice.below(3) {
            game.second();
        }
    }
    hang(&game.daemon, false);
    (0..100).for_each(|_| game.second());
    for (chart, value) in game.charts.iter().zip(&game.values) {
        let known = game.known.get(&*chart.id).and_then(|of| of.last.as_ref());
        let status = known.map(|(_, status)| &**status);
        match value {
            1 => assert!(matches!(status, None | Some("CLEAR")), "{status:?}"),
            15 => assert_eq!(status, Some("WARNING")),
            _ => assert_eq!(status, Some("CRITICAL")),
        }
    }
    assert_eq!(game.daemon.stage.health.waiting_messages().0, [0; 0]);
}

/// Whatever happens, people hear the last status of each alert, in the order of its events, and nothing twice.
#[test]
fn people_know_the_last_status_in_the_end() {
    std::thread::scope(|scope| {
        for seed in 1..=6 {
            std::thread::Builder::new()
                .name(format!("seed {seed}"))
                .spawn_scoped(scope, move || {
                    play(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed))
                })
                .unwrap();
        }
    });
}
