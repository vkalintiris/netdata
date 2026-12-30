// SPDX-License-Identifier: GPL-3.0-or-later
//! Which metrics count as collected, with real charts of the model. Contexts look once per chart whether a metric waits for a
//! sample, so each way in which one starts to wait is here.

mod support;

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU32, Ordering},
};

use nd_base::{Algorithm, ChartType, DbMode, Seconds, SnFlags};
use nd_contexts::*;
use nd_model::{
    Chart, ChartSpec, Collected, Dimension, DimensionFlags, DimensionSpec, Hooks, HostSpec, Hosts,
    SlotId,
    collect::{Anomalies, Now, Timing},
};
use support::{Shared, World, identity};
use uuid::Uuid;

/// The hooks as the daemon has them, or with one look for each dimension.
struct Subsystems {
    all: OnceLock<Catalogue<Chart>>,
    once_per_chart: bool,
}

fn sampled(dimension: &Dimension) {
    let slot = &dimension.slots;
    slot.with(SlotId::Contexts, |metric: &Metric<Chart>| metric.sampled());
}

impl Hooks for Subsystems {
    fn known_chart(&self, host: &nd_model::Host, id: &str, context: &str) -> Option<Uuid> {
        model::known_chart(host, context, id)
    }
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        model::known_dimension(chart, id)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        model::chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        model::chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        model::dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        model::dimension_removed(chart, dimension);
    }
    fn chart_replicated(&self, chart: &Arc<Chart>) {
        model::chart_replicated(chart);
    }
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        _: Seconds,
        _: f64,
        _: bool,
    ) -> Option<bool> {
        if !self.once_per_chart {
            sampled(dimension);
        }
        None
    }
    fn collect_received_anomaly(&self, dimension: &Dimension, _: bool) {
        if !self.once_per_chart {
            sampled(dimension);
        }
    }
    fn collect_stored(&self, chart: &Chart, dimensions: &mut dyn Iterator<Item = &Dimension>) {
        if self.once_per_chart {
            model::collect_stored(chart, dimensions);
        }
    }
}

struct Daemon {
    world: Arc<World>,
    hooks: Arc<Subsystems>,
    local: Arc<nd_model::Host>,
    host: Arc<Host<Chart>>,
    now: Seconds,
    _hosts: Arc<Hosts>,
}

const START: Seconds = 1_000_000;

impl Daemon {
    fn new(once_per_chart: bool) -> Self {
        let world = Arc::new(World::default());
        let hooks = Arc::new(Subsystems {
            all: OnceLock::new(),
            once_per_chart,
        });
        let backend = Box::new(Shared(world.clone()));
        let all = hooks
            .all
            .get_or_init(|| Catalogue::new(Settings::default(), backend, START));
        let hosts = Hosts::new(nd_model::Settings::default(), hooks.clone());
        let spec = HostSpec {
            machine_guid: "11111111-1111-1111-1111-111111111111",
            hostname: "here",
            registry_hostname: "",
            os: "linux",
            timezone: "UTC",
            abbreviated_timezone: "UTC",
            utc_offset: 0,
            program_name: "netdata",
            program_version: "v2",
            update_every: 1,
            ephemeral: false,
            system: Arc::default(),
            mode: DbMode::Ram,
            history: 3600,
            tiers: Box::new([]),
        };
        let local = hosts.define_localhost(&spec, START).unwrap();
        let host = all.add_host(local.machine_guid, identity("here"), false);
        model::attach_host(&local, host.clone());
        Self {
            world,
            hooks,
            local,
            host,
            now: START,
            _hosts: hosts,
        }
    }

    fn chart(&self, id: &str, context: &str) -> Arc<Chart> {
        let spec = ChartSpec {
            type_id: "a",
            id,
            name: "",
            title: "Title",
            units: "x",
            family: "f",
            context,
            plugin: "p",
            module: "m",
            priority: 1,
            update_every: 1,
            chart_type: ChartType::Line,
            obsolete: false,
            hidden: false,
            store_first: true,
        };
        self.local.define_chart(&spec, self.now).unwrap()
    }
    fn dimension(&self, chart: &Arc<Chart>, id: &str) -> Arc<Dimension> {
        let spec = DimensionSpec {
            id,
            algorithm: Algorithm::Absolute,
            ..DimensionSpec::default()
        };
        chart.define_dimension(&spec, self.now).unwrap()
    }
    fn clock(&self) -> Now {
        Now {
            wall: self.now as u64 * 1_000_000,
            since_boot: self.now - START + 1,
        }
    }
    fn stored(&self, dimension: &Dimension) {
        self.world.sample(dimension.uuid, self.now);
    }

    /// A point as a child sends it.
    fn points(&self, chart: &Arc<Chart>, ids: &[&str]) {
        let (now, time) = (self.clock(), self.now);
        let mut points = chart
            .begin_points(now, 1, time, time, Anomalies::Child)
            .unwrap();
        for id in ids {
            if let Some(dimension) = chart.dimension(id) {
                let value = Collected::Integer(1);
                points
                    .store(&dimension, value, 1.0, SnFlags::NOT_ANOMALOUS)
                    .unwrap();
                self.stored(&dimension);
            }
        }
        points.finish();
    }
    /// A sample as a collector of this daemon has it. The other dimensions get a gap.
    fn collect(&self, chart: &Arc<Chart>, ids: &[&str]) {
        let mut update = chart.begin_update(self.clock()).unwrap();
        for id in ids {
            if let Some(dimension) = chart.dimension(id) {
                update.set(&dimension, Collected::Integer(1)).unwrap();
                self.stored(&dimension);
            }
        }
        update.finish(Timing::After {
            elapsed: 1_000_000,
            trusted: false,
            at: None,
        });
    }

    /// The next second, and what is collected then.
    fn tick(&mut self) -> Vec<String> {
        let all = self.hooks.all.get().unwrap();
        self.now += 1;
        all.tick(self.now, Cloud::Unclaimed);
        while all.work() {}
        let (mut found, open) = (Vec::new(), self.host.open());
        for context in self.host.contexts() {
            for instance in open.instances(&context) {
                for metric in instance.metrics() {
                    if metric.span().is_some_and(|span| span.collected) {
                        found.push(format!("{} {} {}", context.id, instance.id, metric.id));
                    }
                }
            }
        }
        found.sort();
        found
    }
}

#[test]
fn whoever_waits_for_a_sample_is_heard() {
    let mut daemon = Daemon::new(true);
    let chart = daemon.chart("b", "x");
    daemon.dimension(&chart, "one");
    let two = daemon.dimension(&chart, "two");

    // one of them is silent at first
    daemon.points(&chart, &["one"]);
    assert_eq!(daemon.tick(), ["x a.b one"]);
    daemon.points(&chart, &["one"]);
    assert_eq!(daemon.tick(), ["x a.b one"]);
    daemon.points(&chart, &["one", "two"]);
    assert_eq!(daemon.tick(), ["x a.b one", "x a.b two"]);

    // a new dimension in an old chart
    daemon.dimension(&chart, "zoe");
    daemon.points(&chart, &["one", "two", "zoe"]);
    let three = ["x a.b one", "x a.b two", "x a.b zoe"];
    assert_eq!(daemon.tick(), three);

    // obsolete, and collected again
    chart.set_dimension_obsolete(&two);
    daemon.points(&chart, &["one", "zoe"]);
    assert_eq!(daemon.tick(), ["x a.b one", "x a.b zoe"]);
    assert!(two.flags().contains(DimensionFlags::OBSOLETE));
    daemon.points(&chart, &["one", "two", "zoe"]);
    assert_eq!(daemon.tick(), three);

    // the whole chart is obsolete, and collected again
    chart.set_obsolete(daemon.now);
    assert!(daemon.tick().is_empty());
    daemon.points(&chart, &["one", "two", "zoe"]);
    assert_eq!(daemon.tick(), three);

    // the child left, and came back
    daemon.host.disconnected();
    assert!(daemon.tick().is_empty());
    daemon.points(&chart, &["zoe"]);
    assert_eq!(daemon.tick(), ["x a.b zoe"]);
    daemon.points(&chart, &["one", "two"]);
    assert_eq!(daemon.tick(), three);

    // the chart changes its context
    let chart = daemon.chart("b", "y");
    let three = ["y a.b one", "y a.b two", "y a.b zoe"];
    assert_eq!(daemon.tick(), three);
    daemon.dimension(&chart, "zzz");
    daemon.points(&chart, &["zzz"]);
    assert_eq!(daemon.tick()[3], "y a.b zzz");

    // archived, and made again
    assert!(chart.remove());
    assert!(daemon.tick().is_empty());
    let again = daemon.chart("b", "y");
    daemon.dimension(&again, "one");
    assert!(daemon.tick().is_empty());
    daemon.points(&again, &["one"]);
    assert_eq!(daemon.tick(), ["y a.b one"]);
}

/// The sample of a metric can be looked for before the engine has it.
#[test]
fn a_metric_whose_samples_are_lost_is_heard_again() {
    let mut daemon = Daemon::new(true);
    let chart = daemon.chart("b", "x");
    let one = daemon.dimension(&chart, "one");
    daemon.points(&chart, &["one"]);
    daemon.world.set(one.uuid, None);
    assert!(daemon.tick().is_empty());
    daemon.points(&chart, &["one"]);
    assert_eq!(daemon.tick(), ["x a.b one"]);
}

/// Samples of the past do not make a metric a collected one. The first live one does.
#[test]
fn replicated_samples_are_not_live() {
    let mut daemon = Daemon::new(true);
    let chart = daemon.chart("b", "x");
    let one = daemon.dimension(&chart, "one");
    let replicate = |daemon: &Daemon| {
        let mut replication = chart.begin_replication(daemon.clock()).unwrap();
        let (start, end) = (daemon.now - 10, daemon.now - 9);
        replication.point(start, end, Some(daemon.now)).unwrap();
        replication
            .store(&one, 1.0, SnFlags::NOT_ANOMALOUS)
            .unwrap();
        daemon.world.sample(one.uuid, end);
        replication.finish();
    };
    replicate(&daemon);
    assert!(daemon.tick().is_empty());
    let known = daemon.host.context("x").unwrap().summary().span.unwrap();
    assert!(!known.collected);
    daemon.points(&chart, &["one"]);
    assert_eq!(daemon.tick(), ["x a.b one"]);
    // it left, and replicates before it goes on
    daemon.host.disconnected();
    replicate(&daemon);
    assert!(daemon.tick().is_empty());
    daemon.points(&chart, &["one"]);
    assert_eq!(daemon.tick(), ["x a.b one"]);
}

/// Whatever happens to charts, one look for each chart finds the same as one for each dimension.
#[test]
fn the_same_as_with_a_look_for_each_dimension() {
    const IDS: [&str; 4] = ["one", "two", "three", "four"];
    let mut state = 88_172_645_463_325_252_u64;
    let mut random = move |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 20) % below
    };
    let (mut changes, mut seen) = (0, Vec::new());
    for round in 0..60 {
        let mut both = [Daemon::new(true), Daemon::new(false)];
        for step in 0..120 {
            let (what, which, other) = (random(12), random(2), random(4) as usize);
            let some = random(16);
            let ids: Vec<_> = (0..4)
                .filter(|i| some & (1 << i) != 0)
                .map(|i| IDS[i])
                .collect();
            let name = ["b", "c"][which as usize];
            let found = both.each_mut().map(|daemon| {
                let known = daemon.local.chart_by_id(&format!("a.{name}"));
                match (what, known) {
                    (0, _) | (_, None) => {
                        let chart = daemon.chart(name, ["x", "y"][other % 2]);
                        daemon.dimension(&chart, IDS[other]);
                    }
                    (1, Some(chart)) => {
                        chart.remove();
                    }
                    (2, Some(chart)) => chart.set_obsolete(daemon.now),
                    (3, Some(chart)) => {
                        if let Some(dimension) = chart.dimension(IDS[other]) {
                            chart.set_dimension_obsolete(&dimension);
                        }
                    }
                    (4, _) => daemon.host.disconnected(),
                    (5, Some(chart)) => {
                        daemon.dimension(&chart, IDS[other]);
                    }
                    (6, Some(chart)) => {
                        if let Some(dimension) = chart.dimension(IDS[other]) {
                            daemon.world.set(dimension.uuid, None);
                        }
                    }
                    (7..=8, Some(chart)) => daemon.collect(&chart, &ids),
                    (_, Some(chart)) => daemon.points(&chart, &ids),
                }
                daemon.tick()
            });
            assert_eq!(
                found[0], found[1],
                "round {round}, step {step}: {what} of {name}, {ids:?}"
            );
            changes += usize::from(found[0] != seen);
            seen = found[0].clone();
        }
    }
    assert!(changes > 2000, "it tested little: {changes}");
}

/// The child leaves while its samples are stored. A metric that starts to wait in that moment is heard with the next sample.
#[test]
fn a_child_that_leaves_while_it_is_collected() {
    const ROUNDS: u32 = 5000;
    let mut daemon = Daemon::new(true);
    // What the chart had before. The look at who waits goes over them after the only one that is collected, and the child
    // leaves meanwhile.
    let before = daemon.chart("b", "x");
    let old: Vec<_> = (0..1000).map(|n| format!("old{n}")).collect();
    let ids: Vec<_> = ["first"]
        .into_iter()
        .chain(old.iter().map(|id| &**id))
        .collect();
    for id in &ids {
        daemon.dimension(&before, id);
    }
    daemon.points(&before, &ids);
    assert_eq!(daemon.tick().len(), ids.len());
    assert!(before.remove());

    let chart = daemon.chart("b", "x");
    let dimension = daemon.dimension(&chart, "first");
    daemon.points(&chart, &["first"]);
    assert_eq!(daemon.tick(), ["x a.b first"]);
    let slot = &dimension.slots;
    let metric = slot.get::<Metric<Chart>>(SlotId::Contexts).unwrap();

    let point = || model::collect_stored(&chart, [&*dimension].into_iter());
    // Odd: the child leaves. Even: it left. A barrier would wake one of them only after the moment is over.
    let turn = AtomicU32::new(0);
    let wait_for = |wanted| {
        while turn.load(Ordering::Acquire) != wanted {
            std::thread::yield_now();
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for round in 0..ROUNDS {
                wait_for(2 * round + 1);
                // to meet each moment of what the other thread does
                (0..round % 100).for_each(|_| std::hint::spin_loop());
                daemon.host.disconnected();
                turn.store(2 * round + 2, Ordering::Release);
            }
        });
        for round in 0..ROUNDS {
            // so that the next point looks at who waits
            daemon.host.disconnected();
            turn.store(2 * round + 1, Ordering::Release);
            point();
            wait_for(2 * round + 2);
            point();
        }
    });
    // one that is lost stays so: of what is not collected, no child can leave
    assert!(metric.span().unwrap().collected);
}
