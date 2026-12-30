// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon that collects, with a model and a storage in memory.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use nd_base::{DbMode, Microseconds, Seconds, SnFlags};
use nd_functions::{Functions, HostFunctions, Limits};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{
    Backfill, Chart, ChartSpec, DimensionSpec, Hooks, Host, HostSpec, HostTier, Hosts,
    UpdateStream,
    collect::{Anomalies, Now, Timing},
};
use nd_storage::Priority;
use nd_stream_proto::{conf, handshake::HandshakeReason};
use nd_system_info::SystemInfo;
use parking_lot::Mutex;
use tokio::runtime::Runtime;
use uuid::Uuid;

use super::super::{Route, Sender, Settings, parents::Waits};
use crate::{Agent, Environment, Features, HostCalls, News};

pub const LOCAL: &str = "11111111-1111-1111-1111-111111111111";
pub const KEY: &str = "33333333-3333-3333-3333-333333333333";
pub const HISTORY: u32 = 50_000;

#[derive(Default)]
struct Daemon(OnceLock<Arc<Sender>>);

impl Hooks for Daemon {
    fn chart_changed(&self, chart: &Arc<Chart>) {
        if let Some(sender) = self.0.get() {
            sender.chart_changed(chart);
        }
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        if let Some(sender) = self.0.get() {
            sender.chart_removed(chart);
        }
    }
    fn host_changed(&self, host: &Arc<Host>) {
        if let Some(sender) = self.0.get() {
            sender.host_changed(host);
        }
    }
    fn host_variable_changed(&self, host: &Host, name: &str, value: f64) {
        if let Some(sender) = self.0.get() {
            sender.host_variable_changed(host, name, value);
        }
    }
    fn update_stream(
        &self,
        chart: &Arc<Chart>,
        now: Microseconds,
    ) -> Option<Box<dyn UpdateStream>> {
        self.0.get()?.update_stream(chart, now)
    }
}

pub struct World {
    pub service: Arc<Functions>,
    pub functions: Arc<HostFunctions>,
    pub news: Mutex<Vec<News>>,
    pub claim_id: Option<Uuid>,
    /// The next question for the features of a host fails by a bug.
    pub panics: AtomicBool,
}

impl Environment for World {
    fn agent(&self) -> Agent {
        Agent {
            claim_id: self.claim_id,
            started: 1000,
            ..Agent::default()
        }
    }
    fn features(&self, _: &Host) -> Features {
        assert!(
            !self.panics.swap(false, Ordering::Relaxed),
            "a test makes this fail"
        );
        Features {
            health: false,
            ml: true,
        }
    }
    fn calls(&self, _: &Host) -> Option<HostCalls> {
        Some(HostCalls {
            service: self.service.clone(),
            host: self.functions.clone(),
        })
    }
    fn tell_child(&self, _: &Arc<Host>, news: News) {
        self.news.lock().push(news);
    }
}

pub struct Child {
    pub sender: Arc<Sender>,
    pub hosts: Arc<Hosts>,
    pub local: Arc<Host>,
    pub world: Arc<World>,
    // last, because the tasks of the others run in it
    _runtime: Runtime,
}

impl Drop for Child {
    fn drop(&mut self) {
        self.sender.stop(&self.local, HandshakeReason::SHUTDOWN);
        self.sender.shutdown();
    }
}

pub fn conf(destination: &str) -> conf::StreamConf {
    let text = conf::ConfSections::default();
    conf::StreamConf {
        enabled: true,
        incomplete: false,
        destination: Some(destination.into()),
        api_key: Some(KEY.into()),
        reconnect_delay_s: 15,
        verify_certificate: false,
        ..conf::StreamConf::load(&text, &conf::StreamDefaults::default())
    }
}

impl Child {
    pub fn new(stream: conf::StreamConf) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let service = Arc::new(Functions::new(Limits::default()));
        let world = Arc::new(World {
            functions: service.host(()),
            service,
            news: Mutex::default(),
            claim_id: Some(Uuid::from_u128(77)),
            panics: AtomicBool::new(false),
        });
        let settings = Settings {
            stream,
            replication_threads: 2,
            anomaly_charts: false,
        };
        // a second of waiting is a millisecond
        let waits = Waits(Duration::from_millis(1));
        let sender =
            Sender::with_waits(settings, world.clone(), runtime.handle().clone(), waits).unwrap();
        let sender = Arc::new(sender);
        let daemon = Arc::new(Daemon::default());
        assert!(daemon.0.set(sender.clone()).is_ok());
        let settings = nd_model::Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 100,
            cleanup_orphan_hosts_after: 200,
            cleanup_ephemeral_hosts_after: 300,
        };
        let hosts = Hosts::new(settings, daemon);
        let local = hosts
            .define_localhost(&host_spec(LOCAL, "child"), wall())
            .unwrap();
        Self {
            sender,
            hosts,
            local,
            world,
            _runtime: runtime,
        }
    }
}

pub fn host_spec<'a>(guid: &'a str, hostname: &'a str) -> HostSpec<'a> {
    HostSpec {
        machine_guid: guid,
        hostname,
        registry_hostname: hostname,
        os: "linux",
        timezone: "Etc/UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2.0.0",
        update_every: 1,
        ephemeral: false,
        system: Arc::new(SystemInfo::default()),
        mode: DbMode::Alloc,
        history: HISTORY,
        tiers: Box::new([HostTier {
            engine: Arc::new(MemTier::new(MemoryMode::Alloc, HISTORY, 1)),
            grouping: 1,
        }]),
    }
}

pub fn wall() -> Seconds {
    super::super::host::wall_seconds()
}
fn clock(at: Seconds) -> Now {
    Now {
        wall: at as u64 * 1_000_000,
        since_boot: at,
    }
}

/// `system.<id>` with dimensions `d0`, `d1` and so on.
pub fn chart(host: &Arc<Host>, id: &str, dimensions: usize) -> Arc<Chart> {
    let spec = ChartSpec {
        type_id: "system",
        id,
        title: "A title",
        units: "units",
        context: "system.context",
        ..ChartSpec::default()
    };
    let chart = host.define_chart(&spec, wall()).unwrap();
    for number in 0..dimensions {
        dimension(&chart, number);
    }
    chart
}
pub fn dimension(chart: &Arc<Chart>, number: usize) {
    let id = format!("d{number}");
    let spec = DimensionSpec {
        id: &id,
        ..DimensionSpec::default()
    };
    chart.define_dimension(&spec, wall()).unwrap();
}

/// The storage gives small numbers back with an error in the last bit.
fn value(at: Seconds, dimension: usize) -> i64 {
    at % 9973 + dimension as i64 * 10_000
}

/// One update like that of a plugin.
pub fn collect(chart: &Arc<Chart>, at: Seconds) -> bool {
    let Ok(mut update) = chart.begin_update(clock(at)) else {
        return false;
    };
    for (number, dimension) in chart.dimensions().iter().enumerate() {
        let _ = update.set(dimension, value(at, number));
    }
    update.finish(Timing::At(at as u64 * 1_000_000))
}
/// One point like that of a child.
pub fn point(chart: &Arc<Chart>, at: Seconds) -> bool {
    let Ok(mut update) = chart.begin_points(clock(at), 1, at, at, Anomalies::Child) else {
        return false;
    };
    for (number, dimension) in chart.dimensions().iter().enumerate() {
        let value = value(at, number);
        let _ = update.store(
            dimension,
            value.into(),
            value as f64,
            SnFlags::NOT_ANOMALOUS,
        );
    }
    update.finish();
    true
}

pub type Samples = BTreeMap<Seconds, f64>;

/// All that the child has of a chart, by dimension.
pub fn stored(chart: &Arc<Chart>) -> HashMap<String, Samples> {
    let mut all = HashMap::new();
    for dimension in chart.dimensions() {
        let mut samples = Samples::new();
        let metric = &dimension.metrics[0];
        let Some(has) = metric.retention() else {
            continue;
        };
        let mut cursor = metric.query(has.first, has.last, Priority::Low);
        while let Some(point) = cursor.next() {
            if !point.sum.is_nan() {
                samples.insert(point.end_time, point.sum);
            }
        }
        all.insert(dimension.id.to_string(), samples);
    }
    all
}

pub fn eventually(what: &str, mut is_true: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_true() {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn route(destination: &str) -> Route {
    Route {
        destination: destination.into(),
        api_key: KEY.into(),
        send_charts_matching: None,
    }
}
