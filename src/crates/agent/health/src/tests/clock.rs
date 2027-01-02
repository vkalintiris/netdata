// SPDX-License-Identifier: GPL-3.0-or-later
//! Clocks that step, are wrong or stop, here and on a child.

use netdata_health_engine::answers::definition;
use std::sync::{Arc, atomic::Ordering};

use netdata_health_engine::{
    answers::{history::Transition, list::Alert},
    engine::Status,
};

use crate::{
    Child, OtherAlerts, Sums, Which,
    busy::Db,
    sql::number,
    tests::daemon::{CHILD, Daemon, RAISED, chart, directory, short_lived, written},
};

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

/// The clock of this computer was an hour ahead, and that of the child is right.
#[test]
fn alerts_of_a_child_go_on_when_the_clock_is_set_back() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let clock = daemon.stage.clock.clone();
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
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

#[test]
fn a_child_whose_clock_is_ahead_goes_on_when_the_clock_is_set_back() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let clock = daemon.stage.clock.clone();
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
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
