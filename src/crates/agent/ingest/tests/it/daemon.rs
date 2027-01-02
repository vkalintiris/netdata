// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon with memory storage, an outward that notes what it gets, and a clock that tests set.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use nd_functions::{Definition, Reply, Uuid};
use nd_ingest::{Child, Clock, Outward, Replication, Session, Stop};
use nd_model::collect::Now;
use nd_model::{Backfill, Hooks, Host, HostSpec, HostTier, Hosts, Settings};
use nd_model_test::{host_spec, memory};
use nd_plugin_proto::command::Config;
use nd_storage::Priority;

pub use nd_model_test::LOCAL;

/// The second of the daemon's clock when a test begins.
pub const NOW: i64 = 1_700_000_000;
/// How many samples of a dimension a host keeps.
const HISTORY: u32 = 3600;
pub const CHILD: &str = "22222222-2222-2222-2222-222222222222";

#[derive(Default)]
pub struct Noted(pub Vec<String>);

impl Outward for Noted {
    fn function_add(&mut self, host: &Arc<Host>, d: Definition<'_>) {
        self.0.push(format!(
            "function {} {} timeout={}",
            host.info().hostname.as_str(),
            String::from_utf8_lossy(d.name),
            d.timeout_s
        ));
    }
    fn function_del(&mut self, _: &Arc<Host>, _: bool, name: &[u8]) {
        self.0
            .push(format!("del {}", String::from_utf8_lossy(name)));
    }
    fn function_result(&mut self, _: Uuid, reply: Reply) {
        self.0.push(format!(
            "result {} {} {:?}",
            reply.status,
            reply.expires,
            String::from_utf8_lossy(&reply.body)
        ));
    }
    fn function_progress(&mut self, _: Uuid, done: u64, all: u64) {
        self.0.push(format!("progress {done}/{all}"));
    }
    fn config(&mut self, line: &Config<'_>) -> bool {
        self.0
            .push(format!("config {}", String::from_utf8_lossy(line.id)));
        true
    }
    fn stream_path(&mut self, _: &Arc<Host>, json: &[u8]) {
        self.0
            .push(format!("path {}", String::from_utf8_lossy(json).trim()));
    }
    fn ml_model(&mut self, _: &Arc<Host>, _: &[u8]) {
        self.0.push("model".into());
    }
    fn claimed_id(&mut self, _: &Arc<Host>, claim: Option<Uuid>) {
        self.0.push(format!("claim {claim:?}"));
    }
}

fn spec<'a>(guid: &'a str, hostname: &'a str, tiers: Box<[HostTier]>) -> HostSpec<'a> {
    HostSpec {
        tiers,
        ..host_spec(guid, hostname)
    }
}

pub struct Daemon {
    pub hosts: Arc<Hosts>,
    pub localhost: Arc<Host>,
    /// Microseconds.
    pub clock: Arc<AtomicU64>,
}

impl Daemon {
    pub fn new() -> Self {
        Self::with(Backfill::New, Arc::new(()))
    }

    pub fn with(backfill: Backfill, hooks: Arc<dyn Hooks>) -> Self {
        let settings = Settings {
            gap_when_lost: 3,
            backfill,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 0,
        };
        let hosts = Hosts::new(settings, hooks);
        let localhost = hosts
            .define_localhost(&spec(LOCAL, "local", memory(HISTORY)), 1)
            .unwrap();
        Self {
            hosts,
            localhost,
            clock: Arc::new(AtomicU64::new(NOW as u64 * 1_000_000 + 500_000)),
        }
    }

    pub fn clock(&self) -> Clock {
        let clock = self.clock.clone();
        Arc::new(move || {
            let wall = clock.load(Ordering::Relaxed);
            Now {
                wall,
                since_boot: (wall / 1_000_000) as i64 - 1_600_000_000,
            }
        })
    }

    pub fn set_time(&self, us: u64) {
        self.clock.store(us, Ordering::Relaxed);
    }

    pub fn plugin(&self) -> Session<Noted> {
        let mut session = Session::plugin(
            self.hosts.clone(),
            self.localhost.clone(),
            "test.plugin",
            1,
            Noted::default(),
        );
        session.set_clock(self.clock());
        session
    }

    /// A host that a child may feed.
    pub fn define_child(&self, guid: &str, hostname: &str) -> nd_model::HostPin {
        self.hosts
            .define_host(&spec(guid, hostname, memory(HISTORY)), 1)
            .unwrap()
    }

    pub fn child_host(&self) -> Arc<Host> {
        self.child_host_with(memory(HISTORY))
    }

    pub fn child_host_with(&self, tiers: Box<[HostTier]>) -> Arc<Host> {
        let now = (self.clock.load(Ordering::Relaxed) / 1_000_000) as i64;
        let pin = self
            .hosts
            .define_host(&spec(CHILD, "child", tiers), now)
            .unwrap();
        let host = Arc::clone(&pin);
        pin.attach(now).unwrap();
        host
    }

    pub fn child(&self, host: Arc<Host>, ml_models: bool) -> Session<Noted> {
        self.child_with(host, ml_models, Replication::default())
    }

    pub fn child_with(
        &self,
        host: Arc<Host>,
        ml_models: bool,
        replication: Replication,
    ) -> Session<Noted> {
        let child = Child {
            update_every: 1,
            float_baseline: true,
            ml_models,
            replication,
        };
        let mut session = Session::child(self.hosts.clone(), host, child, Noted::default());
        session.set_clock(self.clock());
        session
    }
}

/// The stored points of a dimension that are not gaps, as `(end, value)`.
pub fn points(host: &Host, chart: &str, dimension: &str) -> Vec<(i64, f64)> {
    let chart = host.chart_by_id(chart).unwrap();
    let dimension = chart.dimension(dimension).unwrap();
    dimension_points(&dimension)
}

pub fn dimension_points(dimension: &nd_model::Dimension) -> Vec<(i64, f64)> {
    let Some(last) = dimension.metrics.first().and_then(|m| m.retention()) else {
        return Vec::new();
    };
    let Some(metric) = dimension.metrics.first() else {
        return Vec::new();
    };
    let mut cursor = metric.query(last.first, last.last, Priority::Normal);
    let mut out = Vec::new();
    while let Some(point) = cursor.next() {
        if point.sum.is_finite() && point.count != 0 {
            out.push((point.end_time, point.sum / f64::from(point.count)));
        }
    }
    out
}

/// The times of the stored points that are anomalous.
pub fn anomalous(dimension: &nd_model::Dimension) -> Vec<i64> {
    let Some(metric) = dimension.metrics.first() else {
        return Vec::new();
    };
    let Some(span) = metric.retention() else {
        return Vec::new();
    };
    let mut cursor = metric.query(span.first, span.last, Priority::Normal);
    let mut out = Vec::new();
    while let Some(point) = cursor.next() {
        if point.anomaly_count != 0 && point.sum.is_finite() {
            out.push(point.end_time);
        }
    }
    out
}

/// Applies a log of `<microseconds> <line>`, each line at its time.
pub fn replay(daemon: &Daemon, session: &mut Session<Noted>, log: &str) -> Vec<u8> {
    let mut reply = Vec::new();
    for entry in log.split_inclusive('\n') {
        let (time, line) = entry.split_once(' ').unwrap();
        daemon.set_time(time.parse().unwrap());
        session
            .feed(line.as_bytes(), &mut reply)
            .unwrap_or_else(|stop| panic!("{stop}: {line:?}"));
    }
    reply
}

/// What the C daemon answered for the charts, their points and variables, against what `host` has. `since` and `until`
/// are the window of the queries.
pub fn assert_like_c(host: &Host, expected: &str, since: i64, until: i64) {
    let expected: serde_json::Value = serde_json::from_str(expected).unwrap();
    let mut differences = Vec::new();
    let mut compared = 0;
    for (id, want) in expected["charts"].as_object().unwrap() {
        let Some(chart) = host.chart_by_id(id) else {
            differences.push(format!("{id}: no such chart"));
            continue;
        };
        let info = chart.info();
        let text = |key: &str| want[key].as_str().unwrap_or_default();
        for (key, have) in [
            ("name", info.name.as_str()),
            ("family", info.family.as_str()),
            ("context", info.context.as_str()),
            ("title", info.title.as_str()),
            ("units", info.units.as_str()),
            ("plugin", info.plugin.as_str()),
            ("module", info.module.as_str()),
            ("chart_type", info.chart_type.name()),
        ] {
            if have != text(key) {
                differences.push(format!("{id} {key}: {have:?}, C {:?}", text(key)));
            }
        }
        let have = (i64::from(info.priority), i64::from(chart.update_every()));
        let wanted = (
            want["priority"].as_i64().unwrap(),
            want["update_every"].as_i64().unwrap(),
        );
        if have != wanted {
            differences.push(format!(
                "{id} priority, update_every: {have:?}, C {wanted:?}"
            ));
        }
        for (label, value) in want["labels"].as_object().unwrap() {
            let have = chart.labels().get(label).map(|v| v.as_str().to_owned());
            if have.as_deref() != value.as_str() {
                differences.push(format!("{id} label {label}: {have:?}, C {value}"));
            }
        }
        for (name, value) in want["variables"].as_object().unwrap() {
            let have = chart.variables.get(name);
            if have != value.as_f64() {
                differences.push(format!("{id} variable {name}: {have:?}, C {value}"));
            }
        }
        for (dim_id, name) in want["dimensions"].as_object().unwrap() {
            let Some(dimension) = chart.dimension(dim_id) else {
                differences.push(format!("{id} {dim_id}: no such dimension"));
                continue;
            };
            let name = name.as_str().unwrap();
            if dimension.info().name.as_str() != name {
                differences.push(format!(
                    "{id} {dim_id}: name {:?}, C {name:?}",
                    dimension.info().name
                ));
            }
        }
        for (name, points) in want["points"].as_object().unwrap() {
            let Some(dimension) = chart
                .dimensions()
                .into_iter()
                .find(|d| d.info().name.as_str() == name)
            else {
                differences.push(format!("{id}: no dimension named {name:?}"));
                continue;
            };
            let have: Vec<_> = dimension_points(&dimension)
                .into_iter()
                .filter(|&(t, _)| t > since && t <= until)
                .collect();
            let wanted: Vec<(i64, f64)> = points
                .as_array()
                .unwrap()
                .iter()
                .map(|p| (p[0].as_i64().unwrap(), p[1].as_f64().unwrap()))
                .collect();
            compared += wanted.len();
            let close = |a: &(i64, f64), b: &(i64, f64)| {
                a.0 == b.0 && (a.1 - b.1).abs() <= 1e-3 * b.1.abs().max(1.0)
            };
            let first_off = have.iter().zip(&wanted).find(|(a, b)| !close(a, b));
            if have.len() != wanted.len() || first_off.is_some() {
                differences.push(format!(
                    "{id} {name}: {} points, C {}; first difference (ours, C): {first_off:?}",
                    have.len(),
                    wanted.len()
                ));
            }
        }
    }
    for (name, value) in expected["host_variables"].as_object().into_iter().flatten() {
        if host.variables.get(name) != value.as_f64() {
            differences.push(format!("host variable {name}"));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    println!("compared {compared} points");
}

/// Feeds the lines, and gives what the session replied.
pub fn feed(session: &mut Session<Noted>, lines: &str) -> Result<String, Stop> {
    let mut reply = Vec::new();
    for line in lines.split_inclusive('\n') {
        session.feed(line.as_bytes(), &mut reply)?;
    }
    Ok(String::from_utf8(reply).unwrap())
}

/// [`feed`] for lines that do not end the peer.
pub fn send(session: &mut Session<Noted>, lines: &str) -> String {
    feed(session, lines).unwrap()
}

/// The chart `t.c` with the dimension `a`.
pub fn define(session: &mut Session<Noted>) {
    let lines = "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\n";
    assert_eq!(send(session, lines), "");
}

/// Sets the clock to so many seconds after [`NOW`].
pub fn later(daemon: &Daemon, seconds: i64) {
    daemon.set_time((NOW + seconds) as u64 * 1_000_000);
}
