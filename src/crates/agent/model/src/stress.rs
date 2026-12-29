// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads that create, revive, collect, make obsolete, clean up and remove the same objects at once, and that take hosts
//! from each other.

use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    time::Duration,
};

use nd_base::{DbMode, Seconds};
use nd_storage::Retention;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    collect::{Anomalies, Now, Timing},
    testing::*,
    *,
};

const THREADS: u64 = 8;
const ROUNDS: usize = 30_000;
const GUIDS: [&str; 2] = [CHILD, "33333333-3333-3333-3333-333333333333"];
const CHARTS: [&str; 3] = ["one", "two", "three"];
const DIMENSIONS: [&str; 3] = ["x", "y", "z"];

fn identity(parts: &[&str]) -> Uuid {
    Uuid::from_bytes(nd_text::uuid::from_hash(parts.join("/").as_bytes()))
}

/// Gives equal identities to equal ids, so that a chart that replaces another meets its metrics. Keeps a list of the charts
/// and hosts that live, in the way the documentation of [`Hooks`] asks for.
#[derive(Default)]
struct Subsystem {
    charts: Mutex<HashMap<Uuid, Weak<Chart>>>,
    hosts: Mutex<HashMap<Uuid, Weak<Host>>>,
    revived: AtomicUsize,
    evicted: AtomicUsize,
    asked: AtomicUsize,
    removed: AtomicUsize,
    archived: AtomicUsize,
    deleted: AtomicUsize,
}

impl Hooks for Subsystem {
    fn known_chart(&self, host: &Host, id: &str, _: &str) -> Option<Uuid> {
        Some(identity(&[&host.machine_guid_text, id]))
    }
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        Some(identity(&[&chart.uuid.to_string(), id]))
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        let mut charts = self.charts.lock();
        if !chart.flags().contains(ChartFlags::REMOVED) {
            let host = chart.host.upgrade().expect("a chart that lives has a host");
            let is_ready = host.slots.get::<AtomicBool>(SlotId::Contexts);
            assert!(is_ready.is_none_or(|is| is.load(SeqCst)), "too early");
            charts.insert(chart.uuid, Arc::downgrade(chart));
        }
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        self.charts.lock().remove(&chart.uuid);
        self.removed.fetch_add(1, SeqCst);
    }
    fn dimension_removed(&self, _: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        assert!(dimension.flags().contains(DimensionFlags::REMOVED));
    }
    fn host_data(&self, _: &Host) -> HostData {
        // Between the first look of the cleanup and its decision a child can connect.
        std::thread::sleep(Duration::from_micros(20));
        // Archived hosts stay for a while, so that some come back.
        let is_empty = self.asked.fetch_add(1, SeqCst).is_multiple_of(5);
        HostData {
            retention: (!is_empty).then_some(Retention { first: 1, last: 2 }),
            ..HostData::default()
        }
    }
    fn chart_collected(&self, chart: &Arc<Chart>) {
        // Told without the lock, so this would wait for ever.
        drop(chart.lock_collection());
    }
    fn host_archiving(&self, host: &Arc<Host>) {
        assert!(!host.is_online(), "a host that is collected is archived");
        self.archived.fetch_add(1, SeqCst);
    }
    fn host_changed(&self, host: &Arc<Host>) {
        let mut hosts = self.hosts.lock();
        if !host.flags().contains(HostFlags::REMOVED) {
            hosts.insert(host.machine_guid, Arc::downgrade(host));
        }
    }
    fn host_revived(&self, host: &Arc<Host>) {
        let is_ready = Arc::new(AtomicBool::new(false));
        host.slots.set(SlotId::Contexts, is_ready.clone());
        std::thread::sleep(Duration::from_micros(50));
        assert!(host.charts().is_empty() && !host.is_online());
        is_ready.store(true, SeqCst);
        self.revived.fetch_add(1, SeqCst);
    }
    fn disconnect_child(&self, host: &Arc<Host>) {
        assert!(!host.is_virtual());
        // Some children do not go in time.
        let id = host.connection.id();
        if !id.is_multiple_of(3) && host.detach(id, host.last_connected()) {
            self.evicted.fetch_add(1, SeqCst);
        }
    }
    fn host_removed(&self, host: &Arc<Host>, _: bool) {
        assert!(host.flags().contains(HostFlags::REMOVED));
        self.hosts.lock().remove(&host.machine_guid);
        self.deleted.fetch_add(1, SeqCst);
    }
}

struct World {
    hosts: Arc<Hosts>,
    engines: [Arc<Engine>; 2],
    hooks: Arc<Subsystem>,
    clock: AtomicI64,
    raw: AtomicUsize,
    points: AtomicUsize,
    replicated: AtomicUsize,
    attached: AtomicUsize,
    claimed: AtomicUsize,
}

/// The child that a thread plays.
struct Child {
    host: Arc<Host>,
    id: u32,
    name: String,
}

struct Random(u64);
impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % limit
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// What a collector keeps between its rounds, also when it is long gone.
#[derive(Default)]
struct Kept {
    chart: Option<Arc<Chart>>,
    dimension: Option<Arc<Dimension>>,
}

impl World {
    fn now(&self) -> Seconds {
        self.clock.fetch_add(1, SeqCst)
    }

    /// Call it while an update holds the lock of the chart: nothing can change.
    fn check_locked(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) -> bool {
        assert!(chart.collection.is_locked());
        assert!(!chart.flags().contains(ChartFlags::REMOVED));
        let host = chart.host.upgrade().expect("a chart that lives has a host");
        let found = host.chart_by_id(&chart.id).expect("it is in the index");
        assert!(Arc::ptr_eq(&found, chart), "two charts with one id");
        if dimension.flags().contains(DimensionFlags::REMOVED) {
            return false;
        }
        let found = chart.dimension(&dimension.id).expect("it is in the index");
        assert!(Arc::ptr_eq(&found, dimension), "two dimensions with one id");
        true
    }

    fn collect(&self, random: &mut Random, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        let second = self.now();
        let now = Now {
            wall: second as u64 * 1_000_000,
            since_boot: second,
        };
        let flags = nd_base::SnFlags::DEFAULT;
        match random.below(3) {
            0 => {
                let Ok(mut update) = chart.begin_update(now) else {
                    return;
                };
                let is_known = self.check_locked(chart, dimension);
                assert_eq!(update.set(dimension, second).is_ok(), is_known);
                // Some give up.
                if random.below(10) != 0 && update.finish(Timing::Now) && is_known {
                    self.raw.fetch_add(1, SeqCst);
                }
            }
            1 => {
                let every = random.pick(&[1, 1, 1, 2]);
                let who = random.pick(&[Anomalies::Child, Anomalies::Here]);
                let Ok(mut points) = chart.begin_points(now, every, second, second, who) else {
                    return;
                };
                let is_known = self.check_locked(chart, dimension);
                let stored = points.store(dimension, second.into(), 1.0, flags);
                assert_eq!(stored.is_ok(), is_known);
                assert!(!chart.flags().contains(ChartFlags::OBSOLETE));
                assert!(!is_known || !dimension.flags().contains(DimensionFlags::OBSOLETE));
                points.finish();
                self.points.fetch_add(usize::from(is_known), SeqCst);
            }
            _ => {
                let Ok(mut replication) = chart.begin_replication(now) else {
                    return;
                };
                let is_known = self.check_locked(chart, dimension);
                for end in second - 3..second {
                    replication.point(end - 1, end, Some(second)).unwrap();
                    let stored = replication.store(dimension, 1.0, flags);
                    assert_eq!(stored.is_ok(), is_known);
                }
                replication.finish_and_go_live(1, 1);
                self.replicated.fetch_add(usize::from(is_known), SeqCst);
            }
        }
    }

    fn step(
        &self,
        random: &mut Random,
        kept: &mut Kept,
        connection: &mut Option<Child>,
        thread: u64,
    ) {
        let now = self.now();
        if let Some(child) = connection
            && let Some(work) = child.host.connection.acquire(child.id)
        {
            // While the child has work the host is its own, whatever others try.
            assert!(child.host.is_online() && !child.host.is_virtual());
            assert_eq!(&*child.host.info().hostname, child.name);
            if random.below(50) == 0 {
                // The work may do what needs the host, also while another thread ends the connection.
                let spec = host_spec(&child.host.machine_guid_text, "other", &self.engines);
                assert!(self.hosts.define_host(&spec, now).is_err());
                child.host.release_virtual();
            }
            drop(work);
        }
        let guid = random.pick(&GUIDS);
        let host = self.hosts.by_guid(&machine_guid(guid).unwrap());
        match random.below(100) {
            0..4 => {
                let name = format!("child {thread} {now}");
                let spec = HostSpec {
                    mode: random.pick(&[DbMode::DbEngine, DbMode::DbEngine, DbMode::Alloc]),
                    ..host_spec(guid, &name, &self.engines)
                };
                if let Ok(pin) = self.hosts.define_host(&spec, now)
                    && connection.is_none()
                    && let Ok(id) = pin.attach(now)
                {
                    self.attached.fetch_add(1, SeqCst);
                    let host = Arc::clone(&pin);
                    *connection = Some(Child { host, id, name });
                }
            }
            4..6 => {
                if let Some(Child { host, id, .. }) = connection.take() {
                    // False when a plugin took the host.
                    host.detach(id, now);
                }
            }
            6 => {
                let labels = Labels::default();
                let node = self.hosts.define_virtual_node(guid, "node", &labels, now);
                self.claimed.fetch_add(usize::from(node.is_ok()), SeqCst);
            }
            7..9 => {
                if let Some(host) = host {
                    host.release_virtual();
                }
            }
            9..30 => {
                let Some(host) = host else { return };
                let id = random.pick(&CHARTS);
                let spec = ChartSpec {
                    type_id: "t",
                    id,
                    name: random.pick(&["", "one", "two", "other"]),
                    module: random.pick(&["", "a", "b"]),
                    obsolete: random.below(20) == 0,
                    ..ChartSpec::default()
                };
                let Ok(chart) = host.define_chart(&spec, now) else {
                    return;
                };
                let spec = DimensionSpec {
                    id: random.pick(&DIMENSIONS),
                    float: random.below(2) == 0,
                    ..DimensionSpec::default()
                };
                kept.dimension = chart.define_dimension(&spec, now).ok();
                kept.chart = Some(chart);
            }
            30..70 => {
                if let (Some(chart), Some(dimension)) = (&kept.chart, &kept.dimension) {
                    self.collect(random, chart, dimension);
                }
            }
            70..74 => {
                if let Some(chart) = &kept.chart {
                    chart.set_obsolete(now);
                }
            }
            74..80 => {
                if let (Some(chart), Some(dimension)) = (&kept.chart, &kept.dimension) {
                    chart.set_dimension_obsolete(dimension);
                }
            }
            80..84 => {
                if let (Some(chart), Some(dimension)) = (&kept.chart, &kept.dimension) {
                    chart.revive(now);
                    chart.revive_dimension(dimension, now);
                }
            }
            84..92 => {
                self.hosts.clean_up(now);
            }
            92 => {
                if let Some(chart) = &kept.chart {
                    chart.remove();
                }
            }
            93 => {
                if let (Some(chart), Some(dimension)) = (&kept.chart, &kept.dimension) {
                    chart.remove_dimension(dimension);
                }
            }
            94 => {
                if let Some(host) = host.filter(|_| random.below(4) == 0) {
                    let _ = self.hosts.remove_host(&host);
                }
            }
            95 => {
                if let Some(chart) = &kept.chart {
                    chart.set_name(random.pick(&["one", "free"]));
                    chart.change_labels(|labels| labels.set("a", "b", LabelSource::AUTO));
                }
            }
            _ => {
                let Some(host) = host else { return };
                host.status(now, 1);
                for name in ["t.one", "t.other", "t.free"] {
                    if let Some(chart) = host.find_chart(name, 0) {
                        chart.retention(None, now);
                    }
                }
            }
        }
    }

    fn check_indexes(&self) {
        let mut live = 0;
        for host in self.hosts.all() {
            let charts = host.charts.read();
            assert_eq!(charts.by_id.len(), charts.by_name.len());
            let flags = host.flags();
            let is_collected = flags.contains(HostFlags::COLLECTOR_ONLINE);
            assert_eq!(host.connection.is_active(), is_collected);
            assert!(is_collected || !flags.contains(HostFlags::VIRTUAL));
            let known = self.hooks.hosts.lock()[&host.machine_guid].upgrade();
            assert!(Arc::ptr_eq(&known.unwrap(), &host));
            for (name, chart) in &charts.by_name {
                assert_eq!(chart.info().name, *name);
                assert!(Arc::ptr_eq(&charts.by_id[&chart.id], chart));
            }
            for chart in charts.by_id.values() {
                let collection = chart.lock_collection();
                assert_eq!(collection.dimensions.len(), chart.dimensions.read().len());
                for (at, state) in collection.dimensions.iter().enumerate() {
                    assert_eq!(state.dimension.position.load(SeqCst) as usize, at);
                }
                let known = self.hooks.charts.lock()[&chart.uuid].upgrade().unwrap();
                assert!(Arc::ptr_eq(&known, chart));
                live += 1;
            }
        }
        assert_eq!(self.hooks.charts.lock().len(), live);
        assert_eq!(self.hooks.hosts.lock().len(), self.hosts.all().len());
    }
}

fn run() {
    let hooks = Arc::new(Subsystem::default());
    let engines = [(); 2].map(|()| Arc::new(Engine::default()));
    let quick = Settings {
        cleanup_obsolete_charts_after: 40,
        cleanup_orphan_hosts_after: 50,
        cleanup_ephemeral_hosts_after: 0,
        ..settings()
    };
    let hosts = Hosts::new(quick, hooks.clone());
    let local = host_spec(LOCAL, "here", &engines);
    hosts.define_localhost(&local, 1000).unwrap();
    let world = World {
        hosts,
        engines: engines.clone(),
        hooks: hooks.clone(),
        clock: AtomicI64::new(1000),
        raw: AtomicUsize::new(0),
        points: AtomicUsize::new(0),
        replicated: AtomicUsize::new(0),
        attached: AtomicUsize::new(0),
        claimed: AtomicUsize::new(0),
    };
    std::thread::scope(|scope| {
        for seed in 1..=THREADS {
            let world = &world;
            scope.spawn(move || {
                let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                let mut kept = Kept::default();
                let mut connection = None;
                for _ in 0..ROUNDS {
                    world.step(&mut random, &mut kept, &mut connection, seed);
                }
            });
        }
    });
    world.check_indexes();

    let counted = [
        &world.raw,
        &world.points,
        &world.replicated,
        &hooks.removed,
        &hooks.archived,
        &hooks.deleted,
        &hooks.revived,
        &hooks.evicted,
        &world.attached,
        &world.claimed,
    ]
    .map(|counter| counter.load(SeqCst));
    println!(
        "samples, points, replications, charts removed, hosts archived, deleted, revived, evicted, attached, claimed: {counted:?}"
    );
    assert!(
        counted.iter().all(|count| *count > 5),
        "{counted:?} exercise too little"
    );

    let last: Vec<_> = world.hosts.all().iter().map(Arc::downgrade).collect();
    drop(world);
    assert!(
        last.iter().all(|host| host.upgrade().is_none()),
        "a host leaks"
    );
    for engine in engines {
        assert_eq!(engine.alive.load(SeqCst), 0, "metrics or collectors leak");
    }
}

#[test]
fn objects_survive_threads() {
    let (done, wait) = mpsc::channel();
    let test = std::thread::spawn(move || {
        run();
        let _ = done.send(());
    });
    // A failure drops the sender, which ends the wait too.
    let ended = wait.recv_timeout(Duration::from_secs(120));
    assert_ne!(ended, Err(mpsc::RecvTimeoutError::Timeout), "deadlock");
    if let Err(failure) = test.join() {
        std::panic::resume_unwind(failure);
    }
}
