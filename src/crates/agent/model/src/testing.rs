// SPDX-License-Identifier: GPL-3.0-or-later
//! A storage engine and a daemon for the tests. The engine counts what is alive and fails when a metric gets two collectors.

use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst},
    },
};

use nd_base::{DbMode, Seconds, StoragePoint};
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Sample, Tier, TierStatistics,
};
use nd_system_info::SystemInfo;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    collect::{Anomalies, Now},
    *,
};

#[derive(Default)]
pub struct Engine {
    pub mode: Option<DbMode>,
    pub statistics: TierStatistics,
    pub metrics: Mutex<HashMap<Uuid, Weak<State>>>,
    /// Metrics and collectors that exist.
    pub alive: Arc<AtomicUsize>,
}

struct Stored(Arc<State>);

pub struct State {
    id: Uuid,
    is_collected: AtomicBool,
    update_every: AtomicUsize,
    first: AtomicI64,
    last: AtomicI64,
    alive: Arc<AtomicUsize>,
}

struct Group;
impl MetricGroup for Group {}

struct Writer(Arc<State>);

struct Nothing;
impl Cursor for Nothing {
    fn next(&mut self) -> Option<StoragePoint> {
        None
    }
    fn extend_to_optimal_before(&mut self) -> Seconds {
        0
    }
}

impl Tier for Engine {
    fn mode(&self) -> DbMode {
        self.mode.unwrap_or(DbMode::DbEngine)
    }
    fn metric(&self, id: &Uuid) -> Option<Arc<dyn Metric>> {
        Some(Arc::new(Stored(self.metrics.lock().get(id)?.upgrade()?)))
    }
    fn metric_or_create(&self, id: &Uuid, _: u32, _: u32) -> Arc<dyn Metric> {
        let mut metrics = self.metrics.lock();
        if let Some(known) = metrics.get(id).and_then(Weak::upgrade) {
            return Arc::new(Stored(known));
        }
        self.alive.fetch_add(1, SeqCst);
        let made = Arc::new(State {
            id: *id,
            is_collected: AtomicBool::new(false),
            update_every: AtomicUsize::new(0),
            first: AtomicI64::new(0),
            last: AtomicI64::new(0),
            alive: self.alive.clone(),
        });
        metrics.insert(*id, Arc::downgrade(&made));
        Arc::new(Stored(made))
    }
    fn retention(&self, id: &Uuid) -> Option<Retention> {
        self.metric(id)?.retention()
    }
    fn delete_retention(&self, _: &Uuid) {}
    fn group(&self, _: u64) -> Arc<dyn MetricGroup> {
        Arc::new(Group)
    }
    fn statistics(&self) -> TierStatistics {
        self.statistics
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, SeqCst);
    }
}

impl Metric for Stored {
    fn id(&self) -> Uuid {
        self.0.id
    }
    fn retention(&self) -> Option<Retention> {
        let (first, last) = (self.0.first.load(SeqCst), self.0.last.load(SeqCst));
        (last != 0).then_some(Retention { first, last })
    }
    fn update_every(&self) -> u32 {
        self.0.update_every.load(SeqCst) as u32
    }
    fn collect(&self, update_every: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        assert!(
            !self.0.is_collected.swap(true, SeqCst),
            "a second collector of one metric"
        );
        self.0.update_every.store(update_every as usize, SeqCst);
        self.0.alive.fetch_add(1, SeqCst);
        Box::new(Writer(self.0.clone()))
    }
    fn query(&self, _: Seconds, _: Seconds, _: Priority) -> Box<dyn Cursor> {
        Box::new(Nothing)
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

impl Collector for Writer {
    fn store(&mut self, sample: Sample) {
        let time = (sample.end_time / 1_000_000) as Seconds;
        let _ = self.0.first.compare_exchange(0, time, SeqCst, SeqCst);
        self.0.last.fetch_max(time, SeqCst);
    }
    fn restart_at(&mut self, time: Seconds) {
        self.0.last.fetch_min(time - 1, SeqCst);
    }
    fn flush(&mut self) {}
    fn set_update_every(&mut self, update_every: u32) {
        self.0.update_every.store(update_every as usize, SeqCst);
    }
    fn finish(self: Box<Self>) -> bool {
        self.0.last.load(SeqCst) != 0
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.0.is_collected.store(false, SeqCst);
        self.0.alive.fetch_sub(1, SeqCst);
    }
}

pub const LOCAL: &str = "11111111-1111-1111-1111-111111111111";
pub const CHILD: &str = "22222222-2222-2222-2222-222222222222";

pub fn settings() -> Settings {
    Settings {
        gap_when_lost: 3,
        backfill: Backfill::New,
        cleanup_obsolete_charts_after: 100,
        cleanup_orphan_hosts_after: 200,
        cleanup_ephemeral_hosts_after: 300,
    }
}

pub fn tiers(engines: &[Arc<Engine>]) -> Box<[HostTier]> {
    engines
        .iter()
        .zip([1, 60, 3600])
        .map(|(engine, grouping)| HostTier {
            engine: engine.clone(),
            grouping,
        })
        .collect()
}

pub fn host_spec<'a>(guid: &'a str, hostname: &'a str, engines: &[Arc<Engine>]) -> HostSpec<'a> {
    HostSpec {
        machine_guid: guid,
        hostname,
        registry_hostname: "",
        os: "linux",
        timezone: "Europe/Athens",
        abbreviated_timezone: "EET",
        utc_offset: 7200,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::new(SystemInfo::default()),
        mode: DbMode::DbEngine,
        history: 3600,
        tiers: tiers(engines),
    }
}

/// This daemon alone, with one tier.
pub fn daemon(hooks: Arc<dyn Hooks>) -> (Arc<Hosts>, Arc<Host>, Arc<Engine>) {
    let engine = Arc::new(Engine::default());
    let hosts = Hosts::new(settings(), hooks);
    let spec = host_spec(LOCAL, "here", std::slice::from_ref(&engine));
    let local = hosts.define_localhost(&spec, 1000).unwrap();
    (hosts, local, engine)
}

/// Stores a point in all dimensions. False when the chart was removed.
pub fn collect(chart: &Arc<Chart>, now: Seconds) -> bool {
    let clock = Now {
        wall: now as u64 * 1_000_000,
        since_boot: now,
    };
    let Ok(mut points) = chart.begin_points(clock, 0, now, now, Anomalies::Here) else {
        return false;
    };
    for dimension in chart.dimensions() {
        let stored = points.store(&dimension, 1.into(), 1.0, nd_base::SnFlags::NONE);
        stored.expect("a dimension of a live chart is collected");
    }
    points.finish();
    true
}

/// Says what it heard, and answers what a test gives it.
#[derive(Default)]
pub struct Daemon {
    pub data: Mutex<HostData>,
    lines: Mutex<Vec<String>>,
    /// The connection to end when a virtual node wants the host.
    pub child: Mutex<Option<u32>>,
}
impl Daemon {
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.lock())
    }
    fn say(&self, line: impl Into<String>) {
        self.lines.lock().push(line.into());
    }
}
impl Hooks for Daemon {
    fn host_changed(&self, _: &Arc<Host>) {
        self.say("changed");
    }
    fn host_archiving(&self, host: &Arc<Host>) {
        assert!(host.pin().is_none(), "nobody can use a host that goes");
        self.say("archiving");
    }
    fn host_revived(&self, _: &Arc<Host>) {
        self.say("revived");
    }
    fn host_removed(&self, host: &Arc<Host>, replaced: bool) {
        assert!(host.charts().is_empty());
        self.say(format!("removed {replaced}"));
    }
    fn chart_removed(&self, _: &Arc<Chart>) {
        self.say("chart removed");
    }
    fn disconnect_child(&self, host: &Arc<Host>) {
        if let Some(id) = self.child.lock().take() {
            host.detach(id, 2000);
        }
    }
    fn host_data(&self, _: &Host) -> HostData {
        *self.data.lock()
    }
}

/// Of a host with samples.
pub fn known_data() -> HostData {
    HostData {
        retention: Some(Retention {
            first: 500,
            last: 900,
        }),
        metrics: 10,
        instances: 5,
        contexts: 2,
        collected_metrics: 8,
        ..HostData::default()
    }
}

pub fn dimension(id: &str) -> DimensionSpec<'_> {
    DimensionSpec {
        id,
        ..DimensionSpec::default()
    }
}

pub fn a_chart() -> ChartSpec<'static> {
    ChartSpec {
        type_id: "a",
        id: "b",
        ..ChartSpec::default()
    }
}
