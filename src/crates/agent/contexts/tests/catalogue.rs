// SPDX-License-Identifier: GPL-3.0-or-later
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use nd_base::{ChartType, Seconds};
use nd_contexts::*;
use nd_storage::Retention;
use nd_text::pattern::{PrefixMode, SimplePattern};
use support::*;
use uuid::Uuid;

const T: Seconds = 1_700_000_000;
const HOST: Uuid = Uuid::from_u128(0xabc);

fn pattern(text: &str) -> Option<SimplePattern> {
    SimplePattern::from_config(text, PrefixMode::Exact, true)
}

struct Run {
    world: Arc<World>,
    all: Catalogue<TestChart>,
    host: Arc<Host<TestChart>>,
    now: Seconds,
    cloud: Cloud,
}

impl Run {
    fn new(world: &Arc<World>, now: Seconds) -> Self {
        Self::with(world, now, Settings::default())
    }
    fn with(world: &Arc<World>, now: Seconds, settings: Settings) -> Self {
        let all = catalogue(world, settings, now);
        let host = all.add_host(HOST, identity("box"), true);
        while all.work() {}
        Self {
            world: world.clone(),
            all,
            host,
            now,
            cloud: Cloud::Unclaimed,
        }
    }
    fn start(&self, id: &str, context: &str, dimensions: &[&str]) -> Collector {
        Collector::start(&self.host, id, context, dimensions, |_| {})
    }
    fn describe(&self, collector: &Collector, edit: impl FnOnce(&mut ChartDescription)) {
        collector.chart.edit(edit);
        self.host.open().chart_changed(&collector.chart);
    }
    fn seconds(&mut self, count: Seconds, collectors: &[&Collector]) {
        for _ in 0..count {
            self.now += 1;
            for collector in collectors {
                collector.collect(&self.world, self.now);
            }
            self.all.tick(self.now, self.cloud);
            while self.all.work() {}
        }
    }
    /// `title|units|family|type|priority|first|last|collected`, times relative to now.
    fn context(&self, id: &str) -> String {
        let Some(context) = self.host.context(id) else {
            return "none".into();
        };
        let s = context.summary();
        let span = s.span.unwrap();
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            s.title,
            s.units,
            s.family,
            s.chart_type.name(),
            s.priority,
            span.first - self.now,
            span.last_at(self.now) - self.now,
            span.collected
        )
    }
    /// The metrics that have data: `instance/metric first last`, with a `*` when collected.
    fn metrics(&self, context: &str) -> Vec<String> {
        let open = self.host.open();
        let context = self.host.context(context).unwrap();
        let mut all = Vec::new();
        for instance in open.instances(&context) {
            for metric in instance.metrics() {
                let span = metric.span().unwrap();
                all.push(format!(
                    "{}/{} {} {}{}",
                    instance.id,
                    metric.id,
                    span.first - self.now,
                    span.last_at(self.now) - self.now,
                    if span.collected { "*" } else { "" }
                ));
            }
        }
        all
    }
    fn ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.host.contexts().map(|c| c.id.to_string()).collect();
        ids.sort();
        ids
    }
}

/// The same events were given to the C daemon at 5e09cda807 by a plugin; the expected values are those of its
/// `/api/v1/contexts?options=full` and `/api/v2/contexts`, before and after a restart.
#[test]
fn same_events_as_a_c_daemon() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let host = run.host.clone();
    let start = |id: &str, context: &str, edit: &dyn Fn(&mut InstanceInfo)| {
        Collector::start(&host, id, context, &["one", "two"], |d| edit(&mut d.info))
    };
    let a = start("t.a", "cx.disk", &|i| {
        i.title = "Disk sda usage".into();
        i.units = "KiB/s".into();
        i.family = "fam one".into();
        i.priority = 2000;
    });
    a.chart.label("device", "sda");
    let b = start("t.b", "cx.disk", &|i| {
        i.title = "Disk sdb usage".into();
        i.units = "KiB/s".into();
        i.family = "fam two".into();
        i.chart_type = ChartType::Area;
        i.priority = 1500;
    });
    b.chart.label("device", "sdb");
    let c = start("t.c", "cx.units", &|i| {
        i.units = "MB".into();
        i.priority = 5;
    });
    let d = start("t.d", "cx.units", &|i| {
        i.units = "GB".into();
        i.chart_type = ChartType::Stacked;
        i.priority = 3000;
    });
    let h = start("t.h", "cx.hidden", &|i| i.hidden = true);
    let o = start("t.o", "cx.obs", &|_| {});
    let m = start("t.m", "cx.old", &|_| {});

    run.seconds(8, &[&a, &b, &c, &d, &h, &o, &m]);
    assert_eq!(
        run.context("cx.disk"),
        "Disk sd[x] usage|KiB/s|fam [x]|area|1500|-7|0|true"
    );
    assert_eq!(run.context("cx.units"), "Title|GB|f|stacked|3000|-7|0|true");
    assert_eq!(run.context("cx.hidden"), "Title|x|f|line|100|-7|0|true");
    assert!(run.host.context("cx.hidden").unwrap().summary().hidden);
    assert_eq!(run.context("cx.old"), "Title|x|f|line|100|-7|0|true");
    assert_eq!(
        run.metrics("cx.disk"),
        [
            "t.a/one -7 0*",
            "t.a/two -7 0*",
            "t.b/one -7 0*",
            "t.b/two -7 0*"
        ]
    );

    // A chart changes its context, with its history and its identity.
    let moved = m.uuids();
    run.describe(&m, |d| d.context = "cx.new".into());
    run.describe(&o, |d| d.obsolete = true);
    run.seconds(30, &[&a, &b, &c, &d, &h, &m]);
    assert_eq!(run.context("cx.old"), "none");
    assert_eq!(run.context("cx.new"), "Title|x|f|line|100|-37|0|true");
    assert_eq!(run.metrics("cx.new"), ["t.m/one -37 0*", "t.m/two -37 0*"]);
    assert_eq!(m.uuids(), moved);
    // C goes on to call it collected until it frees the chart, an hour later.
    assert_eq!(run.context("cx.obs"), "Title|x|f|line|100|-37|-30|false");

    for collector in [&a, &b, &c, &d, &h, &o, &m] {
        collector.save(&world, HOST);
    }
    let before = a.uuids();
    let now = run.now + 12;
    drop((run, host));

    // Restart. Only two charts are left, one of them with fewer dimensions, the other with a third context.
    let mut run = Run::new(&world, now);
    let a = Collector::start(&run.host, "t.a", "cx.disk", &["one"], |d| {
        d.info.title = "Disk sda usage new".into();
        d.info.units = "KiB/s".into();
        d.info.family = "fam one".into();
        d.info.priority = 2000;
    });
    let m = run.start("t.m", "cx.third", &["one", "two"]);
    assert_eq!(a.uuids(), before);
    assert_ne!(m.uuids(), moved);
    run.seconds(5, &[&a, &m]);
    assert_eq!(
        run.ids(),
        [
            "cx.disk",
            "cx.hidden",
            "cx.new",
            "cx.obs",
            "cx.third",
            "cx.units"
        ]
    );
    assert_eq!(
        run.context("cx.disk"),
        "Disk sda usage new|KiB/s|fam one|line|2000|-54|0|true"
    );
    assert_eq!(
        run.metrics("cx.disk"),
        [
            "t.a/one -54 0*",
            "t.a/two -54 -17",
            "t.b/one -54 -17",
            "t.b/two -54 -17"
        ]
    );
    assert_eq!(
        run.context("cx.units"),
        "Title|GB|f|stacked|3000|-54|-17|false"
    );
    assert_eq!(run.context("cx.new"), "Title|x|f|line|100|-54|-17|false");
    assert_eq!(run.context("cx.obs"), "Title|x|f|line|100|-54|-47|false");
    assert_eq!(run.context("cx.third"), "Title|x|f|line|100|-4|0|true");
    let open = run.host.open();
    let labels = open.instance("cx.disk", "t.b").unwrap().labels().unwrap();
    assert_eq!(labels.get("device").map(|v| &**v), Some("sdb"));
}

#[test]
fn cloud_is_kept_in_step() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    run.cloud = Cloud::Online;
    let hide = |d: &mut ChartDescription| d.info.hidden = true;
    let a = run.start("a.a", "cx.a", &["one"]);
    let h = Collector::start(&run.host, "a.h", "cx.h", &["one"], hide);
    run.seconds(20, &[&a, &h]);
    assert_eq!(world.take_events(), [], "nobody asked");
    assert_eq!(run.host.version_hash(), 0);

    // The first tick has the retention read again, the second one answers.
    run.host.checkpoint(12345);
    run.seconds(2, &[&a, &h]);
    let events = world.take_events();
    let [Event::Snapshot(records, hash)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(
        (&*record.id, record.first, record.last, record.deleted),
        ("cx.a", T + 1, 0, false)
    );
    // `rrdcontext_version_hash()`: version + last - first, with last 0 while collected.
    assert_eq!(*hash, record.version.wrapping_sub(record.first as u64));
    assert_eq!(run.host.version_hash(), *hash);
    let version = record.version;

    // It is in step.
    run.host.checkpoint(*hash);
    run.seconds(70, &[&a, &h]);
    assert_eq!(world.take_events(), []);

    // A new context is told soon, other changes after a while without another one.
    let b = run.start("b.b", "cx.b", &["one"]);
    run.seconds(5, &[&a, &b]);
    assert_eq!(world.take_events(), []);
    run.seconds(1, &[&a, &b]);
    let events = world.take_events();
    assert!(
        matches!(&events[..], [Event::Updates(r, _)] if &*r[0].id == "cx.b"),
        "{events:?}"
    );
    run.describe(&a, |d| d.info.title = "Other".into());
    run.seconds(65, &[&a, &b]);
    assert_eq!(world.take_events(), []);
    run.seconds(1, &[&a, &b]);
    let events = world.take_events();
    let [Event::Updates(records, hash)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(&*records[0].title, "Other");
    assert!(records[0].version > version);
    assert_eq!(*hash, run.host.version_hash());

    // Gone while offline: Cloud and the database learn of it later.
    let metric = b.dimensions[0].uuid;
    b.remove(&run.host);
    world.set(metric, None);
    run.cloud = Cloud::Offline;
    run.seconds(300, &[&a]);
    assert_eq!(world.take_events(), []);
    assert_eq!(run.context("cx.b"), "none");
    let row = (HOST, "cx.b".to_owned());
    assert!(world.contexts.lock().unwrap().contains_key(&row));
    run.cloud = Cloud::Online;
    run.host.checkpoint(run.host.version_hash());
    run.seconds(1, &[&a]);
    let events = world.take_events();
    let [Event::Updates(records, _)] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(records.len(), 1);
    assert_eq!((&*records[0].id, records[0].deleted), ("cx.b", true));
    assert!(!world.contexts.lock().unwrap().contains_key(&row));
    assert_eq!(*world.deleted_metrics.lock().unwrap(), [metric]);

    // A restart changes nothing for Cloud, once the charts are collected again.
    let hash = run.host.version_hash();
    a.save(&world, HOST);
    h.save(&world, HOST);
    let now = run.now;
    drop(run);
    let mut run = Run::new(&world, now + 5);
    run.cloud = Cloud::Online;
    let a = Collector::start(&run.host, "a.a", "cx.a", &["one"], |d| {
        d.info.title = "Other".into();
    });
    let h = Collector::start(&run.host, "a.h", "cx.h", &["one"], hide);
    run.seconds(3, &[&a, &h]);
    run.host.checkpoint(hash);
    run.seconds(100, &[&a, &h]);
    assert_eq!(world.take_events(), []);
}

#[test]
fn archived_hosts_are_loaded_when_needed() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let a = run.start("a.a", "cx.a", &["one", "two"]);
    run.seconds(10, &[&a]);
    a.save(&world, HOST);
    let metric = a.dimensions[0].uuid;
    let now = run.now;
    drop(run);

    let mut run = Run::new(&world, now + 100);
    let loads = || world.loads.load(Relaxed);
    let before = loads();
    assert!(run.host.is_surveyed());
    let span = Span {
        first: T + 1,
        last: now,
        collected: false,
    };
    assert_eq!(run.host.span(), Some(span));
    assert_eq!(world.surveys.load(Relaxed), 2, "once for each start");
    let HostCounts {
        contexts,
        within: counts,
        ..
    } = run.host.counts();
    assert_eq!((contexts, counts.instances), (1, 1));
    assert_eq!((counts.metrics, counts.collected_metrics), (2, 0));

    // Outside of the window, nothing is loaded.
    let mut wanted = Selection::new(Window {
        after: now + 50,
        before: now + 60,
    });
    assert!(run.all.select(&wanted).nodes.is_empty());
    assert_eq!(loads(), before);
    wanted.window = Window {
        after: now - 5,
        before: now,
    };
    let found = run.all.select(&wanted);
    assert_eq!(found.nodes[0].contexts[0].instances[0].metrics.len(), 2);
    assert_eq!(loads(), before + 1);
    run.seconds(700, &[]);
    assert_eq!(run.metrics("cx.a").len(), 2);
    assert_eq!(loads(), before + 1, "in use");
    drop(found);
    run.seconds(601, &[]);
    assert_eq!(run.host.counts().within.metrics, 2);
    assert_eq!(run.metrics("cx.a").len(), 2);
    assert_eq!(loads(), before + 2);

    // Rotation takes one metric, then the other, and the context with it.
    run.seconds(601, &[]);
    world.set(metric, None);
    run.all.rotated(Some(Window {
        after: T,
        before: T + 5,
    }));
    run.seconds(130, &[]);
    assert_eq!(run.host.counts().within.metrics, 1);
    world.samples.lock().unwrap().clear();
    run.all.rotated(None);
    run.seconds(200, &[]);
    assert_eq!(run.ids(), Vec::<String>::new());
    assert!(world.contexts.lock().unwrap().is_empty());
    assert_eq!(world.first_times.lock().unwrap().last(), Some(&None));
}

/// A chart that got another identity left two rows with the same id.
#[test]
fn the_last_of_two_stored_charts_wins() {
    let world = Arc::new(World::default());
    let mut charts = Vec::new();
    for (n, hidden) in [(1, true), (2, false)] {
        let run = Run::new(&Arc::new(World::default()), T);
        let mut chart = Collector::start(&run.host, "a.a", "cx.a", &[], |d| {
            d.info.title = format!("Title {n}").as_str().into();
        });
        chart.add("one", Uuid::from_u128(n), hidden);
        chart.add(&format!("own {n}"), Uuid::from_u128(10 + n), false);
        chart.collect(&world, T + n as Seconds);
        chart.save(&world, HOST);
        charts.push(chart);
    }
    let run = Run::new(&world, T + 10);
    assert_eq!(
        run.metrics("cx.a"),
        ["a.a/one -8 -8", "a.a/own 1 -9 -9", "a.a/own 2 -8 -8"]
    );
    let open = run.host.open();
    let instance = open.instance("cx.a", "a.a").unwrap();
    assert_eq!(instance.info().uuid, charts[1].uuids().0);
    let one = instance.metric("one").unwrap();
    assert_eq!((one.uuid, one.is_hidden()), (Uuid::from_u128(2), true));
    assert_eq!(run.context("cx.a"), "Title 2|x|f|line|100|-9|-8|false");
}

/// A clock that is behind, or a file that cannot be read, takes the samples away for one run. The identities stay.
#[test]
fn a_chart_without_samples_keeps_its_identity() {
    let world = Arc::new(World::default());
    let before = Run::new(&Arc::new(World::default()), T);
    let chart = Collector::start(&before.host, "a.a", "cx.a", &["one"], |_| {});
    chart.save(&world, HOST);
    assert!(world.samples.lock().unwrap().is_empty());

    let (instance, metric) = chart.uuids();
    let run = Run::new(&world, T + 10);
    assert_eq!(run.ids(), Vec::<String>::new());
    let open = run.host.open();
    assert_eq!(open.known_chart("cx.a", "a.a"), Some(instance));
    assert_eq!(open.known_chart("cx.b", "a.a"), Some(instance));
    assert_eq!(
        open.known_dimension("cx.a", "a.a", instance, "one"),
        Some(metric)
    );
    assert_eq!(
        open.known_dimension("cx.b", "a.a", instance, "one"),
        Some(metric)
    );
    assert_eq!(open.known_dimension("cx.a", "a.a", instance, "two"), None);
    assert_eq!(open.known_chart("cx.a", "a.b"), None);

    // and for a host that is in memory now
    let memory = catalogue(&world, Settings::default(), T + 10);
    let host = memory.add_host(HOST, identity("here"), false);
    assert_eq!(
        host.open().known_dimension("cx.a", "a.a", instance, "one"),
        Some(metric)
    );
}

/// The same chart in another context is another chart, also for its dimensions that never had a sample.
#[test]
fn a_dimension_takes_only_an_identity_of_its_chart() {
    let world = Arc::new(World::default());
    let before = Run::new(&Arc::new(World::default()), T);
    let chart = Collector::start(&before.host, "a.a", "cx.a", &["one", "two"], |_| {});
    world.sample(chart.dimensions[0].uuid, T);
    chart.save(&world, HOST);

    let run = Run::new(&world, T + 10);
    let moved = Collector::start(&run.host, "a.a", "cx.b", &["one", "two"], |_| {});
    assert_ne!(moved.uuids().0, chart.uuids().0);
    assert_ne!(moved.dimensions[1].uuid, chart.dimensions[1].uuid);
}

#[test]
fn a_chart_that_is_freed_while_rows_are_kept_keeps_its_identity() {
    let world = Arc::new(World::default());
    world.keeps.store(true, Relaxed);
    let mut run = Run::new(&world, T);
    let chart = run.start("a.a", "cx.a", &["one"]);
    let (uuids, one) = (chart.uuids(), chart.dimensions[0].uuid);
    chart.remove(&run.host);
    run.seconds(3, &[]);
    assert!(world.deleted_metrics.lock().unwrap().contains(&one));
    let again = run.start("a.a", "cx.a", &["one"]);
    assert_eq!(again.uuids(), uuids);
}

#[test]
fn identities_are_read_again_after_a_failure_but_not_for_each_chart() {
    let world = Arc::new(World::default());
    let before = Run::new(&Arc::new(World::default()), T);
    let chart = Collector::start(&before.host, "a.a", "cx.a", &["one"], |_| {});
    chart.save(&world, HOST);
    let (instance, metric) = chart.uuids();

    world.broken.store(true, Relaxed);
    let run = Run::new(&world, T + 10);
    let open = run.host.open();
    assert_eq!(open.known_chart("cx.a", "a.a"), None);
    let asked = world.asked.load(Relaxed);
    for _ in 0..1000 {
        assert_eq!(open.known_chart("cx.a", "a.a"), None);
    }
    assert_eq!(world.asked.load(Relaxed), asked);

    // a host in memory reads them at its first opening, which fails too
    let memory = catalogue(&world, Settings::default(), T + 10);
    let host = memory.add_host(HOST, identity("here"), false);
    let open = host.open();
    world.broken.store(false, Relaxed);
    assert_eq!(open.known_chart("cx.a", "a.a"), Some(instance));
    assert_eq!(
        open.known_dimension("cx.a", "a.a", instance, "one"),
        Some(metric)
    );
}

/// What could not be loaded is known only by its identity.
#[test]
fn identities_stay_after_a_load_that_failed() {
    let world = Arc::new(World::default());
    let before = Run::new(&Arc::new(World::default()), T);
    let chart = Collector::start(&before.host, "a.a", "cx.a", &["one"], |_| {});
    chart.save(&world, HOST);
    world.broken.store(true, Relaxed);
    let all = catalogue(&world, Settings::default(), T);
    all.tick(T, Cloud::Unclaimed);
    let host = all.add_host(HOST, identity("here"), true);
    let open = host.open();
    world.broken.store(false, Relaxed);
    assert!(open.known_chart("cx.a", "a.a").is_some());
    all.tick(T + 7200, Cloud::Unclaimed);
    assert!(open.known_chart("cx.a", "a.a").is_some());
}

/// The instance that is left keeps the identity: a chart of the same id elsewhere is another one.
#[test]
fn a_freed_dimension_does_not_give_away_the_identity_of_its_chart() {
    let world = Arc::new(World::default());
    world.keeps.store(true, Relaxed);
    let mut run = Run::new(&world, T);
    let chart = run.start("a.a", "cx.a", &["one", "two"]);
    let (uuid, one) = (chart.uuids().0, chart.dimensions[0].uuid);
    world.sample(chart.dimensions[1].uuid, T);
    chart.remove(&run.host);
    run.seconds(3, &[]);
    assert!(world.deleted_metrics.lock().unwrap().contains(&one));
    let other = run.start("a.a", "cx.b", &["one"]);
    assert_ne!(other.uuids().0, uuid);
}

#[test]
fn identities_are_freed_when_the_rows_are_gone() {
    for keeps in [false, true] {
        let world = Arc::new(World::default());
        world.keeps.store(keeps, Relaxed);
        let before = Run::new(&Arc::new(World::default()), T);
        let chart = Collector::start(&before.host, "a.a", "cx.a", &["one"], |_| {});
        chart.save(&world, HOST);
        let all = catalogue(&world, Settings::default(), T);
        all.tick(T, Cloud::Unclaimed);
        let host = all.add_host(HOST, identity("here"), false);
        let open = host.open();
        all.tick(T + 3599, Cloud::Unclaimed);
        assert!(open.known_chart("cx.a", "a.a").is_some());
        all.tick(T + 3600, Cloud::Unclaimed);
        assert_eq!(open.known_chart("cx.a", "a.a").is_some(), keeps);
    }
}

#[test]
fn an_unreadable_database_deletes_nothing() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let a = run.start("a.a", "cx.a", &["one"]);
    run.seconds(80, &[&a]);
    a.save(&world, HOST);
    let now = run.now;
    drop(run);
    assert_eq!(world.contexts.lock().unwrap().len(), 1);

    world.broken.store(true, Relaxed);
    let mut run = Run::new(&world, now);
    run.seconds(100, &[]);
    assert_eq!(world.contexts.lock().unwrap().len(), 1);
    assert_eq!(run.ids(), ["cx.a"]);
    world.broken.store(false, Relaxed);
    run.seconds(601, &[]);
    assert_eq!(run.metrics("cx.a").len(), 1);
}

#[test]
fn takeovers_and_late_calls() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let old = run.start("a.a", "cx.a", &["one", "two"]);
    run.seconds(5, &[&old]);
    // The chart is made again before the old one is gone.
    let new = run.start("a.a", "cx.a", &["one"]);
    assert!(Arc::ptr_eq(&old.instance(), &new.instance()));
    old.remove(&run.host);
    // A change that is told after the removal.
    run.host.open().chart_changed(&old.chart);
    old.instance()
        .dimension_changed(&old.chart, &old.dimensions[0]);
    run.seconds(5, &[&new]);
    assert_eq!(run.metrics("cx.a"), ["a.a/one -9 0*", "a.a/two -9 -5"]);
    let charts = run.host.charts_of("cx.a");
    assert!(charts.len() == 1 && Arc::ptr_eq(&charts[0], &new.chart));

    // The child is gone, and comes back.
    run.host.disconnected();
    run.seconds(3, &[]);
    assert_eq!(run.metrics("cx.a"), ["a.a/one -12 -3", "a.a/two -12 -8"]);
    run.seconds(2, &[&new]);
    assert_eq!(run.metrics("cx.a")[0], "a.a/one -14 0*");

    // A chart without samples is no context for anybody but alerts, and leaves nothing.
    let empty = run.start("e.e", "cx.e", &["one"]);
    run.seconds(3, &[&new]);
    assert_eq!(run.ids(), ["cx.a"]);
    assert_eq!(run.host.charts_of("cx.e").len(), 1);
    let structure = run.host.versions().structure;
    empty.remove(&run.host);
    run.seconds(3, &[&new]);
    assert_eq!(run.host.charts_of("cx.e").len(), 0);
    assert_eq!(run.host.versions().structure, structure + 1);
}

#[test]
fn a_chart_that_moves_meets_its_past() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let first = run.start("a.a", "cx.a", &["one", "gone"]);
    run.seconds(5, &[&first]);
    first.remove(&run.host);
    let second = run.start("a.a", "cx.b", &["one"]);
    run.seconds(5, &[&second]);
    run.describe(&second, |d| d.context = "cx.a".into());
    run.seconds(5, &[&second]);
    assert_eq!(run.metrics("cx.a"), ["a.a/one -9 0*", "a.a/gone -14 -10"]);
    assert_eq!(run.ids(), ["cx.a"]);
}

/// An engine shows no samples ahead of the clock, so they come and go with it.
#[test]
fn the_retention_is_read_again_when_the_clock_was_set() {
    let world = Arc::new(World::default());
    let before = Run::new(&Arc::new(World::default()), T);
    let chart = Collector::start(&before.host, "a.a", "cx.a", &["one"], |_| {});
    chart.save(&world, HOST);
    let metric = chart.dimensions[0].uuid;
    world.sample(metric, T);
    let mut run = Run::new(&world, T);
    let last = |run: &Run| run.host.span().map(|span| span.last);
    assert_eq!(last(&run), Some(T));
    world.sample(metric, T + 3000);
    run.seconds(10, &[]);
    while run.all.work() {}
    assert_eq!(last(&run), Some(T));
    run.now += 3600;
    run.seconds(1, &[]);
    while run.all.work() {}
    assert_eq!(last(&run), Some(T + 3000));
}

/// The part of a metric that is ahead of the clock comes without a step of the clock too, whether its host is loaded or not.
#[test]
fn the_retention_is_read_again_when_the_clock_comes_to_more_samples() {
    for step in [1, 60] {
        let world = Arc::new(World::default());
        let before = Run::new(&Arc::new(World::default()), T);
        let chart = Collector::start(&before.host, "a.a", "cx.a", &["one"], |d| {
            d.info.update_every = step;
        });
        chart.save(&world, HOST);
        let metric = chart.dimensions[0].uuid;
        // an engine shows up to a second after the clock what is on the grid of the metric
        world.sample(metric, T + 1 - Seconds::from(step - 1));
        let mut run = Run::new(&world, T);
        while run.all.work() {}
        world.sample(metric, T + 3000);
        run.seconds(3500, &[]);
        while run.all.work() {}
        assert_ne!(run.host.span().map(|span| span.last), Some(T + 3000));
        run.seconds(200, &[]);
        while run.all.work() {}
        assert_eq!(run.host.span().map(|span| span.last), Some(T + 3000));
        // it is over then
        let reads = world.reads.load(Relaxed);
        run.seconds(4000, &[]);
        while run.all.work() {}
        assert_eq!(world.reads.load(Relaxed), reads);
    }
}

#[test]
fn a_clock_that_is_set_back() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let a = run.start("a.a", "cx.a", &["one"]);
    run.seconds(5, &[&a]);
    a.remove(&run.host);
    world.samples.lock().unwrap().clear();
    run.all.rotated(None);
    run.now -= 1_000_000;
    run.seconds(3, &[]);
    assert_eq!(run.ids(), Vec::<String>::new());
    assert!(world.contexts.lock().unwrap().is_empty());
}

#[test]
fn contexts_with_too_many_dead_instances() {
    let world = Arc::new(World::default());
    let settings = Settings {
        cardinality_limit: Some(CardinalityLimit {
            keep_instances: 10,
            min_ephemerality: 50,
        }),
        ..Settings::default()
    };
    let mut run = Run::with(&world, T, settings);
    let live: Vec<_> = (0..5)
        .map(|n| run.start(&format!("l.{n}"), "cx.a", &["one"]))
        .collect();
    let live: Vec<_> = live.iter().collect();
    for n in 0..35 {
        let dead = run.start(&format!("d.{n}"), "cx.a", &["one"]);
        dead.collect(&world, T + 1);
        dead.remove(&run.host);
        let retention = Retention {
            first: T - 1000,
            last: T - 500,
        };
        let stored = Stored {
            retention,
            in_tier0: false,
        };
        world.set(dead.dimensions[0].uuid, Some(stored));
    }
    run.seconds(10, &live);
    assert_eq!(run.metrics("cx.a").len(), 40, "nothing was rotated yet");
    run.all.rotated(None);
    run.seconds(130, &live);
    // As `rrdcontext_post_process_updates()`: 50% of 40 instances are more than 10, so 20 stay, and the first ones go.
    let left = run.metrics("cx.a");
    assert_eq!(left.len(), 25);
    assert!(left[5].starts_with("d.15/"), "{left:?}");
    assert_eq!(world.samples.lock().unwrap().len(), 25);
}

/// The case of C's test: a metric without any data says nothing of where the samples of its instance are.
#[test]
fn a_metric_without_data_does_not_get_an_instance_cleared() {
    let world = Arc::new(World::default());
    let settings = Settings {
        cardinality_limit: Some(CardinalityLimit {
            keep_instances: 1000,
            min_ephemerality: 50,
        }),
        ..Settings::default()
    };
    let mut run = Run::with(&world, T, settings);
    let retention = Retention {
        first: T - 1000,
        last: T - 500,
    };
    let mut uuids = Vec::new();
    // more than the limit, in C's numbers
    for n in 0..1102 {
        let mut dead = run.start(&format!("d.{n}"), "cx.a", &["stored"]);
        // the first two, which are looked at first
        if n < 2 {
            dead.add("empty", Uuid::new_v4(), false);
        }
        dead.collect(&world, T + 1);
        dead.remove(&run.host);
        let stored = Stored {
            retention,
            in_tier0: n == 0,
        };
        world.set(dead.dimensions[0].uuid, Some(stored));
        if n < 2 {
            world.set(dead.dimensions[1].uuid, None);
        }
        uuids.push(dead.dimensions[0].uuid);
    }
    run.seconds(10, &[]);
    run.all.rotated(None);
    run.seconds(130, &[]);
    // 1101 have samples in higher tiers only: the first 101 of those go, not the one before them
    let samples = world.samples.lock().unwrap();
    assert!(samples.contains_key(&uuids[0]) && !samples.contains_key(&uuids[1]));
    drop(samples);
    assert_eq!(run.metrics("cx.a").len(), 1001);
}

#[test]
fn selections() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let other = run
        .all
        .add_host(Uuid::from_u128(7), identity("other"), false);
    let a = Collector::start(&run.host, "disk.sda", "disk.io", &["in", "out"], |d| {
        d.info.name = "disk.root".into();
    });
    a.chart.label("mount", "/");
    let b = run.start("disk.sdb", "disk.io", &["in"]);
    let c = Collector::start(&other, "disk.sda", "disk.io", &["in"], |_| {});
    let mut e = run.start("cpu.cpu", "cpu.cpu", &["user"]);
    e.add("idle", Uuid::new_v4(), true);
    run.seconds(10, &[&a, &b, &c, &e]);

    let window = Window {
        after: run.now - 5,
        before: run.now,
    };
    let find = |edit: &dyn Fn(&mut Selection<'_, TestChart>)| {
        let mut wanted = Selection::new(window);
        edit(&mut wanted);
        let mut found = Vec::new();
        for node in run.all.select(&wanted).nodes {
            let hostname = node.host.identity().hostname.clone();
            for instance in node.contexts.iter().flat_map(|c| &c.instances) {
                for m in &instance.metrics {
                    let mark = match m.role {
                        Chosen::Selected => "",
                        Chosen::Hidden => "~",
                        Chosen::Excluded => "-",
                    };
                    found.push(format!(
                        "{mark}{hostname}/{}/{}",
                        instance.instance.id, m.metric.id
                    ));
                }
            }
        }
        found.join(" ")
    };
    assert_eq!(
        find(&|w| w.contexts = pattern("disk.*")),
        "box/disk.sda/in box/disk.sda/out box/disk.sdb/in other/disk.sda/in"
    );
    assert_eq!(find(&|w| w.nodes = pattern("other")), "other/disk.sda/in");
    assert_eq!(
        find(&|w| {
            w.scope_nodes = pattern("*o*");
            w.nodes = pattern("other");
            w.contexts = pattern("disk.io");
            w.dimensions = pattern("in");
        }),
        "-box/disk.sda/in -box/disk.sda/out -box/disk.sdb/in other/disk.sda/in"
    );
    assert_eq!(
        find(&|w| w.scope_instances = pattern("disk.root")),
        "box/disk.sda/in box/disk.sda/out"
    );
    assert_eq!(
        find(&|w| w.scope_instances = pattern("disk.sda@other,disk.sdb@box")),
        "box/disk.sdb/in other/disk.sda/in"
    );
    let by_guid = format!("disk.sda@{}", other.guid);
    assert_eq!(
        find(&|w| w.scope_instances = pattern(&by_guid)),
        "other/disk.sda/in"
    );
    assert_eq!(
        find(&|w| {
            w.contexts = pattern("disk.io");
            w.scope_nodes = pattern("box");
            w.instances = pattern("disk.sda");
            w.match_names = false;
        }),
        "box/disk.sda/in box/disk.sda/out -box/disk.sdb/in"
    );
    assert_eq!(
        find(&|w| {
            w.scope_labels = LabelFilter::parse("mount:*");
            w.dimensions = pattern("!in,*");
        }),
        "-box/disk.sda/in box/disk.sda/out"
    );
    assert_eq!(
        find(&|w| w.contexts = pattern("cpu.*")),
        "box/cpu.cpu/user -box/cpu.cpu/idle"
    );
    assert_eq!(
        find(&|w| {
            w.contexts = pattern("cpu.*");
            w.all_dimensions = true;
        }),
        "box/cpu.cpu/user ~box/cpu.cpu/idle"
    );
    assert_eq!(
        find(&|w| {
            w.contexts = pattern("cpu.*");
            w.scope_dimensions = pattern("idle");
            w.dimensions = pattern("idle");
        }),
        "box/cpu.cpu/idle"
    );
    let long_ago = Window {
        after: T - 100,
        before: T - 50,
    };
    assert_eq!(find(&|w| w.window = long_ago), "");
    assert_eq!(find(&|w| w.stop = Some(&|| true)), "");
    let charts = run.host.charts_of("disk.io");
    let ids: Vec<_> = charts.iter().map(|c| c.describe().unwrap().id).collect();
    assert_eq!(ids, ["disk.sda".into(), "disk.sdb".into()]);
    assert_eq!(run.all.unique_contexts(), 2);
}

/// Such a chart is listed as collected until it is obsolete, but a query of the time after its last sample does not find it.
#[test]
fn a_silent_chart_is_listed_but_not_selected() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let live = run.start("l.l", "cx.a", &["one", "two"]);
    let mut silent = run.start("s.s", "cx.a", &["one"]);
    silent.add("hidden", Uuid::new_v4(), true);
    run.seconds(10, &[&live, &silent]);
    let last = run.now;
    run.seconds(100, &[&live]);

    let find = |run: &Run, after, before, dimensions| {
        let mut wanted = Selection::new(Window { after, before });
        wanted.dimensions = pattern(dimensions);
        let found = run.all.select(&wanted);
        let contexts = found.nodes.iter().flat_map(|n| &n.contexts);
        let instances = contexts.flat_map(|c| &c.instances);
        let metrics = instances.flat_map(|i| i.metrics.iter().map(|m| (&i.instance.id, m)));
        let names = metrics.map(|(id, m)| format!("{id}/{} {:?}", m.metric.id, m.role));
        names.collect::<Vec<_>>()
    };
    let reads = world.reads.load(Relaxed);
    let now = run.now;
    // What is not selected anyway is reported as the lists have it.
    assert_eq!(
        find(&run, now - 20, now, "*"),
        [
            "l.l/one Selected",
            "l.l/two Selected",
            "s.s/hidden Excluded"
        ]
    );
    let asked = world.reads.load(Relaxed) - reads;
    assert_eq!(asked, 1, "the engine is asked for the silent chart only");
    assert_eq!(
        find(&run, now - 20, now, "two"),
        [
            "l.l/one Excluded",
            "l.l/two Selected",
            "s.s/one Excluded",
            "s.s/hidden Excluded"
        ]
    );
    // Within the slack of two samples, and before.
    assert_eq!(find(&run, last + 2, now, "one").len(), 4);
    assert_eq!(find(&run, last + 3, now, "one").len(), 3);
    assert_eq!(
        find(&run, last - 5, now, "one"),
        [
            "l.l/one Selected",
            "l.l/two Excluded",
            "s.s/one Selected",
            "s.s/hidden Excluded"
        ]
    );
    // Nothing changed for the lists.
    let span = silent.instance().span().unwrap();
    assert!(span.collected);
    assert_eq!(run.metrics("cx.a").len(), 4);
    let counts = run.host.context("cx.a").unwrap().summary().counts;
    assert_eq!(counts.collected_metrics, 4);
}

/// Engines in memory never tell of a rotation.
#[test]
fn memory_is_looked_at_again_and_again() {
    let world = Arc::new(World::default());
    let all = catalogue(&world, Settings::default(), T);
    let host = all.add_host(HOST, identity("box"), false);
    let mut run = Run {
        world: world.clone(),
        all,
        host,
        now: T,
        cloud: Cloud::Online,
    };
    let live = run.start("l.l", "cx.a", &["one"]);
    let gone = run.start("g.g", "cx.g", &["one"]);
    run.seconds(10, &[&live, &gone]);
    run.host.checkpoint(1);
    run.seconds(100, &[&live, &gone]);
    world.take_events();

    // Somebody still holds the samples, for longer than one look.
    gone.remove(&run.host);
    run.seconds(300, &[&live]);
    assert_eq!(run.ids(), ["cx.a", "cx.g"]);
    world.set(gone.dimensions[0].uuid, None);
    run.seconds(121, &[&live]);
    assert_eq!(run.ids(), ["cx.a"]);
    run.seconds(70, &[&live]);
    let events = world.take_events();
    let is_told = |e: &Event| matches!(e, Event::Updates(r, _) if r.iter().any(|r| &*r.id == "cx.g" && r.deleted));
    assert!(events.iter().any(is_told), "{events:?}");

    // The ring wraps. That alone is nothing to tell Cloud, which would get it all the time.
    let hash = run.host.version_hash();
    let retention = Retention {
        first: run.now - 60,
        last: run.now,
    };
    let ring = Stored {
        retention,
        in_tier0: true,
    };
    world.set(live.dimensions[0].uuid, Some(ring));
    run.seconds(121, &[&live]);
    let span = run.host.context("cx.a").unwrap().summary().span.unwrap();
    assert_eq!((span.first, span.collected), (retention.first, true));
    assert_eq!(run.host.span().unwrap().first, retention.first);
    run.seconds(200, &[&live]);
    assert_eq!(world.take_events(), []);
    assert_eq!(run.host.version_hash(), hash);
}

/// These looks are no rotations, which would let the protection against cardinality begin.
#[test]
fn looking_at_memory_is_no_rotation() {
    let world = Arc::new(World::default());
    let settings = Settings {
        cardinality_limit: Some(CardinalityLimit {
            keep_instances: 1,
            min_ephemerality: 1,
        }),
        ..Settings::default()
    };
    let all = catalogue(&world, settings, T);
    let host = all.add_host(HOST, identity("box"), false);
    let mut run = Run {
        world: world.clone(),
        all,
        host,
        now: T,
        cloud: Cloud::Unclaimed,
    };
    for n in 0..5 {
        let dead = run.start(&format!("d.{n}"), "cx.a", &["one"]);
        dead.collect(&world, T);
        dead.remove(&run.host);
        let retention = Retention { first: T, last: T };
        let stored = Stored {
            retention,
            in_tier0: false,
        };
        world.set(dead.dimensions[0].uuid, Some(stored));
    }
    run.seconds(400, &[]);
    assert_eq!(run.metrics("cx.a").len(), 5);
    run.all.rotated(None);
    run.seconds(130, &[]);
    assert_eq!(run.metrics("cx.a").len(), 1);
}

#[test]
fn hidden_contexts_stay_hidden_when_their_host_is_unloaded() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let hide = |d: &mut ChartDescription| d.info.hidden = true;
    let shown = run.start("a.a", "cx.a", &["one"]);
    let hidden = Collector::start(&run.host, "h.h", "cx.h", &["one"], hide);
    // One of each: the context is shown for as long as the shown one has data.
    let both = [
        run.start("b.a", "cx.b", &["one"]),
        Collector::start(&run.host, "b.h", "cx.b", &["one"], hide),
    ];
    let charts = [&shown, &hidden, &both[0], &both[1]];
    run.seconds(10, &charts);
    for chart in charts {
        chart.save(&world, HOST);
        chart.remove(&run.host);
    }
    run.cloud = Cloud::Online;
    run.host.checkpoint(1);
    run.seconds(100, &[]);
    let hash = run.host.version_hash();
    world.take_events();

    let loads = world.loads.load(Relaxed);
    run.seconds(601, &[]);
    assert_eq!(run.metrics("cx.h").len(), 1);
    assert_eq!(world.loads.load(Relaxed), loads + 1, "it was unloaded");
    run.seconds(100, &[]);
    assert!(run.host.context("cx.h").unwrap().summary().hidden);
    assert!(!run.host.context("cx.b").unwrap().summary().hidden);
    assert_eq!(run.host.version_hash(), hash);
    run.host.checkpoint(1);
    run.seconds(2, &[]);
    let events = world.take_events();
    let [Event::Snapshot(records, _)] = &events[..] else {
        panic!("{events:?}")
    };
    let mut ids: Vec<_> = records.iter().map(|r| &*r.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["cx.a", "cx.b"]);

    // Now only the hidden one is left.
    world.set(both[0].dimensions[0].uuid, None);
    run.all.rotated(None);
    let open = run.host.open();
    run.seconds(130, &[]);
    assert!(run.host.context("cx.b").unwrap().summary().hidden);
    drop(open);
}

#[test]
fn a_snapshot_has_the_retention_of_now() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    run.cloud = Cloud::Online;
    let a = run.start("a.a", "cx.a", &["one"]);
    let b = run.start("b.b", "cx.b", &["one"]);
    run.seconds(10, &[&a, &b]);
    b.remove(&run.host);
    run.seconds(10, &[&a]);

    // The engine dropped samples, and the metrics are not looked at yet.
    let first = run.now - 3;
    let stored = Stored {
        retention: Retention {
            first,
            last: run.now,
        },
        in_tier0: true,
    };
    world.set(a.dimensions[0].uuid, Some(stored));
    world.set(b.dimensions[0].uuid, None);
    run.all.rotated(None);
    run.host.checkpoint(1);
    // The tick only asks for it: reading is slow where there are many metrics.
    let reads = world.reads.load(Relaxed);
    for _ in 0..3 {
        run.now += 1;
        run.all.tick(run.now, run.cloud);
    }
    assert_eq!(world.reads.load(Relaxed), reads);
    assert_eq!(world.take_events(), []);
    while run.all.work() {}
    // Cloud asks once more before it has the answer.
    run.host.checkpoint(2);
    run.seconds(1, &[&a]);
    let events = world.take_events();
    let [Event::Snapshot(records, hash)] = &events[..] else {
        panic!("{events:?}")
    };
    let found: Vec<_> = records.iter().map(|r| (&*r.id, r.first)).collect();
    assert_eq!(found, [("cx.a", first)]);
    assert_eq!(*hash, run.host.version_hash());

    // Later changes are sent, and the connection can go while a check runs.
    run.describe(&a, |d| d.info.title = "Other".into());
    run.seconds(70, &[&a]);
    assert!(matches!(&world.take_events()[..], [Event::Updates(..)]));
    run.host.checkpoint(3);
    run.all.tick(run.now, run.cloud);
    run.host.stop_streaming();
    run.seconds(5, &[&a]);
    assert_eq!(world.take_events(), []);
}

/// Charts come, move, are made again and go on many threads, while others read, tick, rotate and unload.
#[test]
fn many_threads() {
    let world = Arc::new(World::default());
    let settings = Settings {
        unload_after: 0,
        ..Settings::default()
    };
    let mut run = Run::with(&world, T, settings);
    let done = AtomicBool::new(false);
    let (all, host, world) = (&run.all, &run.host, &run.world);
    std::thread::scope(|scope| {
        let writers: Vec<_> = (0..4)
            .map(|thread| {
                scope.spawn(move || {
                    for round in 0..400 {
                        let id = format!("s.{}", (thread + round) % 6);
                        let context = format!("cx.{}", round % 3);
                        let own = Collector::start(host, &id, &context, &["a", "b"], |_| {});
                        own.collect(world, T + 1);
                        let next = format!("cx.{}", (round + 1) % 3);
                        own.chart.edit(|d| d.context = next.as_str().into());
                        // Two threads tell of the same chart.
                        std::thread::scope(|scope| {
                            scope.spawn(|| host.open().chart_changed(&own.chart));
                            own.instance()
                                .dimension_changed(&own.chart, &own.dimensions[0]);
                            host.open().chart_changed(&own.chart);
                        });
                        own.collect(world, T + 2);
                        own.remove(host);
                        host.open().chart_changed(&own.chart);
                    }
                })
            })
            .collect();
        for _ in 0..2 {
            scope.spawn(|| {
                while !done.load(Relaxed) {
                    let wanted = Selection::new(Window {
                        after: T - 100,
                        before: T + 1000,
                    });
                    for node in all.select(&wanted).nodes {
                        for context in node.contexts {
                            assert!(!context.instances.is_empty());
                        }
                    }
                    host.charts_of("cx.1");
                    host.disconnected();
                    all.rotated(None);
                    all.work();
                }
            });
        }
        scope.spawn(|| {
            let mut now = T;
            while !done.load(Relaxed) {
                now += 30;
                all.tick(now, Cloud::Unclaimed);
            }
        });
        let ends: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
        done.store(true, Relaxed);
        ends.into_iter().for_each(|end| end.unwrap());
    });

    // Nothing is collected, and every context agrees with what the engine has.
    run.now = T + 10_000_000;
    let open = run.host.open();
    run.seconds(100, &[]);
    for context in run.host.contexts() {
        assert_eq!(run.host.charts_of(&context.id).len(), 0);
        let summary = context.summary();
        assert_eq!(summary.counts.collected_metrics, 0);
        assert!(!summary.span.unwrap().collected);
        assert_eq!(
            open.instances(&context).count(),
            summary.counts.instances as usize
        );
    }
    drop(open);
    run.world.samples.lock().unwrap().clear();
    run.all.rotated(None);
    run.seconds(300, &[]);
    assert_eq!(run.ids(), Vec::<String>::new());
}

/// A child that only replicated has metrics that never were collected: its leaving has them read too.
#[test]
fn what_a_child_replicated_is_known_when_it_leaves() {
    let world = Arc::new(World::default());
    let mut run = Run::new(&world, T);
    let child = run.start("a.a", "cx.a", &["one"]);
    let uuid = child.dimensions[0].uuid;
    world.sample(uuid, T - 100);
    run.seconds(1, &[]);
    assert_eq!(run.metrics("cx.a"), ["a.a/one -101 -101"]);
    world.sample(uuid, T - 10);
    run.seconds(1, &[]);
    assert_eq!(run.metrics("cx.a"), ["a.a/one -102 -102"]);
    run.host.disconnected();
    run.seconds(1, &[]);
    assert_eq!(run.metrics("cx.a"), ["a.a/one -103 -13"]);
}
