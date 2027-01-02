// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon with one chart whose rounds the test plays, and what most subjects do with it.

use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
};

use nd_model::{Chart, Host, HostFlags};
use netdata_health_engine::{
    answers::{Place, Sink},
    engine::Status,
};
use serde_json::{Value, json};

use crate::{
    Child, Rounds,
    busy::Db,
    sql::number,
    tests::harness::{Setup, Stage},
};

pub(super) const RAISED: &str = "template: high\non: test.load\nclass: Errors\nto: sysadmin\nevery: 1s\ncalc: $value\n\
    units: %\nwarn: $this > 10\ncrit: $this > 20\ninfo: it is high\n";

/// A daemon with one chart, whose rounds are played.
pub(super) struct Daemon {
    pub(super) stage: Stage,
    pub(super) rounds: Rounds,
    pub(super) chart: Arc<Chart>,
}

pub(super) fn directory(rules: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("health.d")).unwrap();
    std::fs::write(directory.path().join("health.d/a.conf"), rules).unwrap();
    let settings = "[health]\nrun at least every = 1s\nnotification execution timeout = 30s\n";
    std::fs::write(directory.path().join("netdata.conf"), settings).unwrap();
    directory
}

pub(super) fn chart(id: &str) -> Value {
    json!({"id": id, "context": "test.load", "dims": [{"id": "value"}]})
}

impl Daemon {
    pub(super) fn new(setup: Setup<'_>) -> Self {
        let stage = Stage::new(setup);
        let chart = stage.chart(&stage.local, &chart("test.one"));
        Self {
            stage,
            rounds: Rounds::default(),
            chart,
        }
    }

    pub(super) fn of(directory: &Path) -> Self {
        Self::new(Setup::new(directory))
    }

    /// Each second the chart gets this value.
    pub(super) fn run(&mut self, seconds: u32, value: i64) {
        for _ in 0..seconds {
            self.stage.clock.pass(1);
            self.stage.collect(&self.chart, &[("value", value)]);
            self.round();
        }
    }

    pub(super) fn round(&mut self) {
        let health = &self.stage.health;
        if health.is_next_due(&self.rounds) {
            health.round(&mut self.rounds);
        }
        health.idle();
        health.tell_cloud();
    }

    pub(super) fn status(&self) -> Option<Status> {
        let alerts = self.stage.health.alerts_of_chart(&self.chart);
        alerts.first().map(|alert| alert.status)
    }

    /// The new and the old status of each message since the last call.
    pub(super) fn told(&self) -> Vec<(String, String)> {
        self.stage.health.finish_messages();
        let lines = self.stage.scripts.take();
        let of = |line: Vec<String>| (line[9].clone(), line[10].clone());
        lines.into_iter().map(of).collect()
    }

    pub(super) fn count(&self, sql: &str) -> i64 {
        let conn = self.stage.database.lock().unwrap();
        number(Db::patient(&conn), sql, &[])
            .unwrap()
            .unwrap_or_default()
    }
}

/// Charts that get values of their own each second.
impl Daemon {
    pub(super) fn charts(&self, count: usize) -> Vec<Arc<Chart>> {
        let of = |number| chart(&format!("test.chart{number}"));
        let make = |number| self.stage.chart(&self.stage.local, &of(number));
        (0..count).map(make).collect()
    }

    pub(super) fn run_charts(&mut self, seconds: u32, charts: &[Arc<Chart>], value: i64) {
        for _ in 0..seconds {
            self.stage.clock.pass(1);
            for chart in charts {
                self.stage.collect(chart, &[("value", value)]);
            }
            self.round();
        }
    }

    /// The chart, the new and the old status of each script that was started since the last call.
    pub(super) fn started(&self) -> Vec<[String; 3]> {
        let lines = self.stage.scripts.take().into_iter();
        let of = |line: Vec<String>| [8, 9, 10].map(|at: usize| line[at].clone());
        lines.map(of).collect()
    }

    /// The daemon ends, as after a signal or as after `kill -9`, and another one starts three seconds later.
    pub(super) fn restart(self, directory: &Path, is_killed: bool) -> Self {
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

impl Daemon {
    pub(super) fn run_host(&mut self, host: &Arc<Host>, seconds: u32) {
        for _ in 0..seconds {
            self.stage.clock.pass(1);
            for chart in host.charts() {
                self.stage.collect(&chart, &[("value", 15)]);
            }
            self.round();
        }
    }

    pub(super) fn raised(&self, host: &Host) -> u32 {
        self.stage.health.counts_of_host(host).of_health_d.warning
    }

    pub(super) fn archive(&self, host: &Host) {
        self.stage.clock.pass(10);
        for _ in 0..3 {
            self.stage.hosts.clean_up(self.stage.health.clock());
        }
        assert!(host.flags().contains(HostFlags::ARCHIVED));
        assert!(host.charts().is_empty());
    }
}

pub(super) fn written(write: impl for<'a> FnOnce(&'a mut Sink<'a>)) -> Value {
    let mut text = Vec::new();
    let mut sink = |piece: &[u8]| text.extend_from_slice(piece);
    write(&mut sink);
    serde_json::from_slice(&text).unwrap()
}

/// Members for an object that is written by somebody else.
pub(super) fn members(write: impl for<'a> FnOnce(Place, &'a mut Sink<'a>)) -> Value {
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

/// A daemon of which the hosts are archived a second after they went away.
pub(super) fn short_lived(directory: &Path) -> Daemon {
    let mut daemon = Daemon::new(Setup {
        cleanup_hosts_after: 1,
        ..Setup::new(directory)
    });
    daemon.run(3, 15);
    daemon
}

pub(super) const CHILD: &str = "11111111-0000-4000-8000-000000000000";

/// A child whose alerts begin at once.
pub(super) const ON: Child = Child {
    is_on: true,
    delay: 0,
    log_retention: 86_400,
};

pub(super) fn hang(daemon: &Daemon, hangs: bool) {
    daemon.stage.scripts.hangs.store(hangs, Ordering::Relaxed);
}

pub(super) fn fail(daemon: &Daemon, fails: bool) {
    daemon.stage.scripts.fails.store(fails, Ordering::Relaxed);
}

pub(super) fn statuses(daemon: &Daemon) -> Vec<String> {
    let started = daemon.started();
    started.into_iter().map(|[_, status, _]| status).collect()
}
