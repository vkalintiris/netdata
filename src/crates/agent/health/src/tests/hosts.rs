// SPDX-License-Identifier: GPL-3.0-or-later
//! Hosts and charts that come, go and come back.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use nd_model::{Chart, Host, HostFlags};
use netdata_health_engine::engine::Status;

use crate::{
    Child, Health, Rounds,
    tests::daemon::{CHILD, Daemon, RAISED, chart, directory, short_lived, written},
};

#[test]
fn a_child_waits_comes_and_goes() {
    let directory = directory(RAISED);
    let daemon = Daemon::of(directory.path());
    let (stage, health) = (&daemon.stage, &daemon.stage.health);
    let guid = "11111111-0000-4000-8000-000000000000";
    let spec = crate::tests::harness::host_spec(guid, "child", 3600);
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

#[test]
fn a_host_that_is_back_from_the_archive_has_alerts_again() {
    let directory = directory(RAISED);
    let mut daemon = short_lived(directory.path());
    let health = daemon.stage.health.clone();
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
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
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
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
    let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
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
        let spec = crate::tests::harness::host_spec(CHILD, "child", 3600);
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
