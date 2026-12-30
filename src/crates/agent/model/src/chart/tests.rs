// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Algorithm, ChartType, DbMode};
use nd_storage::Retention;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{testing::*, *};

fn chart<'a>(type_id: &'a str, id: &'a str, name: &'a str) -> ChartSpec<'a> {
    ChartSpec {
        type_id,
        id,
        name,
        title: "T",
        units: "u",
        priority: 1000,
        update_every: 1,
        ..ChartSpec::default()
    }
}
fn by_name(host: &Host, name: &str) -> Option<Arc<Chart>> {
    host.charts.read().by_name.get(name).cloned()
}
fn dimension(id: &str) -> DimensionSpec<'_> {
    DimensionSpec {
        id,
        ..DimensionSpec::default()
    }
}

/// Answers of the C daemon: a plugin sent `CHART` lines in this order, and `/api/v1/charts` gave the names at the end.
#[test]
fn names_are_those_of_c() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let long = "y".repeat(1300);
    for (type_id, id, name) in [
        ("t1", "a", ""),
        ("t1", "b", "B name"),
        ("t1", "c", "B name"),
        ("t1", "d", "e"),
        ("t1", "e", ""),
        ("t1", "f", "e"),
        ("t1", "g", "g1"),
        ("t1", "g", "g2"),
        ("t1", "h", "g1"),
        ("t1", "i", "i1"),
        ("t1", "i", "g2"),
        ("t1", "i2", "keep"),
        ("t1", "i2", ""),
        ("t1", "x$y&z", ""),
        ("t1", "sp ace", ""),
        ("t1", "excl", "!foo"),
        ("t1", "uni", "naïve, x=1"),
        ("ty$p", "id", "n%m"),
        ("t1", "k_1", ""),
        ("t1", "l", "k"),
        ("t1", "k", ""),
        ("t1", "m", "n"),
        ("t1", "n", ""),
        ("t1", "m", "m2"),
        ("t1", "n", ""),
        ("t1", "o", "other"),
        ("t1", "long2", &long),
        ("t1", "dot.ted", "p.q"),
        ("t1", "under", "_"),
        ("t1", "ctl", "a\u{1}b"),
    ] {
        host.define_chart(&chart(type_id, id, name), 1000).unwrap();
    }
    for (id, name) in [
        ("t1.a", "t1.a"),
        ("t1.b", "t1.B_name"),
        ("t1.c", "t1.c"),
        ("t1.d", "t1.e"),
        ("t1.e", "t1.e_1"),
        ("t1.f", "t1.f"),
        ("t1.g", "t1.g2"),
        ("t1.h", "t1.g1"),
        ("t1.i", "t1.i1"),
        ("t1.i2", "t1.i2"),
        ("t1.x$y&z", "t1.x_y_z"),
        ("t1.sp ace", "t1.sp_ace"),
        ("t1.excl", "t1.!foo"),
        ("t1.uni", "t1.naïve._x_1"),
        ("ty$p.id", "ty_p.n_m"),
        ("t1.k_1", "t1.k_1"),
        ("t1.l", "t1.k"),
        ("t1.k", "t1.k_2"),
        ("t1.m", "t1.m2"),
        ("t1.n", "t1.n"),
        ("t1.o", "t1.other"),
        ("t1.dot.ted", "t1.p.q"),
        ("t1.under", "t1._"),
        ("t1.ctl", "t1.a_b"),
    ] {
        let found = host.chart_by_id(id).unwrap();
        assert_eq!(&*found.info().name, name, "{id}");
        assert!(Arc::ptr_eq(&by_name(&host, name).unwrap(), &found));
    }
    assert_eq!(
        host.chart_by_id("t1.long2").unwrap().info().name.len(),
        1199
    );
    let long = host
        .define_chart(&chart("t1", &"x".repeat(1300), ""), 1)
        .unwrap();
    assert_eq!((long.id.len(), long.info().name.len()), (1199, 1199));
    assert!(by_name(&host, "t1.keep").is_none());
    assert_eq!(
        host.charts.read().by_id.len(),
        host.charts.read().by_name.len()
    );
}

/// As [`names_are_those_of_c`].
#[test]
fn descriptions_are_those_of_c() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let first = ChartSpec {
        title: "First",
        units: "u1",
        family: "f1",
        context: "c.one",
        priority: 5,
        plugin: "plug1",
        module: "mod1",
        ..chart("t1", "upd", "")
    };
    let known = host.define_chart(&first, 1).unwrap();
    known.clear_flags(ChartFlags::PENDING_HEALTH_INITIALIZATION);
    let version = known.version();
    host.define_chart(&first, 1).unwrap();
    assert_eq!(known.version(), version, "nothing changed");

    let again = ChartSpec {
        title: "",
        units: "",
        priority: 6,
        update_every: 2,
        chart_type: ChartType::Area,
        ..chart("t1", "upd", "")
    };
    assert!(Arc::ptr_eq(&host.define_chart(&again, 1).unwrap(), &known));
    let info = ChartInfo::clone(&known.info());
    assert_eq!(
        [
            &*info.title,
            &info.units,
            &info.family,
            &info.context,
            &info.plugin,
            &info.module
        ],
        ["First", "u1", "f1", "c.one", "plug1", "mod1"]
    );
    assert_eq!((info.priority, info.chart_type), (6, ChartType::Area));
    assert_eq!(known.update_every(), 2);
    assert_eq!(known.version(), version + 1);
    assert!(
        known
            .flags()
            .contains(ChartFlags::PENDING_HEALTH_INITIALIZATION)
    );
    assert!(!known.flags().contains(ChartFlags::PENDING_LABEL_RECHECK));

    let other_module = ChartSpec {
        module: "mod2",
        ..again
    };
    host.define_chart(&other_module, 1).unwrap();
    assert!(known.flags().contains(ChartFlags::PENDING_LABEL_RECHECK));
    assert_eq!(
        known.labels().get("_collect_module").unwrap().as_str(),
        "mod2"
    );

    let texts = host
        .define_chart(
            &ChartSpec {
                title: "a  b\\c\td\"e",
                units: "k\"b",
                family: "fam\\x",
                context: "c.\"q\" z",
                update_every: 0,
                ..chart("t1", "txt", "")
            },
            1,
        )
        .unwrap();
    let info = texts.info();
    assert_eq!(
        [&*info.title, &info.units, &info.family, &info.context],
        ["a b/c d'e", "k'b", "fam/x", "c.'q' z"]
    );
    assert_eq!(texts.update_every(), 1, "that of the host");
    assert_eq!(
        texts.labels().get("_collect_plugin").unwrap().as_str(),
        "[none]"
    );
    let plain = host.define_chart(&chart("t1", "plain", ""), 1).unwrap();
    assert_eq!(
        [&*plain.info().family, &plain.info().context],
        ["t1", "t1.plain"]
    );
    for (type_id, id) in [("", "x"), ("x", "")] {
        let refused = host.define_chart(&chart(type_id, id, ""), 1);
        assert_eq!(refused.err(), Some(DefineError::NoId));
    }
}

/// `test_chart_names()` and the renames of dimensions in unit_test.c.
#[test]
fn charts_take_their_turns_as_they_are_made() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let turn = |id| {
        let chart = host.define_chart(&chart("t", id, ""), 1).unwrap();
        chart.lock_collection().modulo
    };
    // other tests make charts meanwhile
    let (first, second) = (turn("a"), turn("b"));
    assert!(
        (1..100).contains(&second.wrapping_sub(first)),
        "{first} {second}"
    );
}

#[test]
fn renames_keep_the_id() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let known = host.define_chart(&chart("chart", "ID", ""), 1).unwrap();
    assert_eq!(&*known.info().name, "chart.ID");
    known.set_flags(ChartFlags::EXPORTING_IGNORE);
    let renamed = |name| host.define_chart(&chart("chart", "ID", name), 1).unwrap();
    assert!(Arc::ptr_eq(&renamed("CHARTNAME1"), &known));
    assert!(!known.flags().contains(ChartFlags::EXPORTING_IGNORE));
    renamed("CHARTNAME2");
    assert_eq!(
        (&*known.id, &*known.info().name),
        ("chart.ID", "chart.CHARTNAME2")
    );
    assert!(by_name(&host, "chart.CHARTNAME1").is_none());
    assert!(host.find_chart("chart.CHARTNAME2", 5).is_some());

    let made = known.define_dimension(&dimension("DIM1"), 1).unwrap();
    assert_eq!(&*made.info().name, "DIM1");
    for name in ["DIM1NAME1", "DIM1NAME2"] {
        let spec = DimensionSpec {
            name,
            ..dimension("DIM1")
        };
        known.define_dimension(&spec, 1).unwrap();
        assert_eq!((&*made.id, &*made.info().name), ("DIM1", name));
    }
}

/// The dimensions of the C comparison, and what it does not show there.
#[test]
fn dimensions_are_described() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let known = host.define_chart(&chart("t1", "dims", ""), 1).unwrap();
    let define = |spec: DimensionSpec<'_>| known.define_dimension(&spec, 1).unwrap();
    let named = |id, name| DimensionSpec {
        name,
        ..dimension(id)
    };
    assert_eq!(&*define(dimension("id 1")).info().name, "id 1");
    assert_eq!(
        &*define(named("id2", "Name \"x\"  y")).info().name,
        "Name 'x' y"
    );
    let zero = define(DimensionSpec {
        multiplier: 0,
        divisor: 0,
        ..dimension("id3")
    });
    assert_eq!((zero.info().multiplier, zero.info().divisor), (0, 1));
    let five = define(named("id5", "one"));
    assert!(Arc::ptr_eq(&five, &define(named("id5", "two"))));
    assert_eq!(&*five.info().name, "two");
    define(dimension("id5"));
    assert_eq!(&*five.info().name, "two", "an empty name changes nothing");
    let ids: Vec<_> = known.dimensions().iter().map(|d| d.id.clone()).collect();
    assert_eq!(ids, ["id 1", "id2", "id3", "id5"].map(Text::from));
    assert_eq!(
        known.define_dimension(&dimension(""), 1).err(),
        Some(DefineError::NoId)
    );

    assert!(
        known.flags().contains(ChartFlags::HETEROGENEOUS),
        "id3 multiplies by zero"
    );
    define(dimension("id3"));
    assert!(!known.flags().contains(ChartFlags::HETEROGENEOUS));
    define(DimensionSpec {
        multiplier: -1,
        ..dimension("id3")
    });
    assert!(
        !known.flags().contains(ChartFlags::HETEROGENEOUS),
        "the sign does not matter"
    );
    define(DimensionSpec {
        algorithm: Algorithm::Incremental,
        ..dimension("id3")
    });
    assert!(known.flags().contains(ChartFlags::HETEROGENEOUS));

    let hidden = define(DimensionSpec {
        hidden: true,
        float: true,
        ..dimension("id2")
    });
    assert!(hidden.flags().contains(DimensionFlags::META_HIDDEN));
    let mut collection = known.lock_collection();
    let lane = collection.dimension_mut(&hidden).unwrap().lane;
    assert!(matches!(lane, Lane::Float { .. }));
    drop(collection);
    define(dimension("id2"));
    assert!(!hidden.flags().contains(DimensionFlags::META_HIDDEN));
}

#[test]
fn tiers_follow_the_interval() {
    let engines: Vec<_> = (0..3).map(|_| Arc::new(Engine::default())).collect();
    let hosts = Hosts::new(settings(), Arc::new(()));
    let host = hosts
        .define_localhost(&host_spec(LOCAL, "", &engines), 1)
        .unwrap();
    let known = host.define_chart(&chart("a", "b", ""), 1).unwrap();
    let made = known.define_dimension(&dimension("d"), 1).unwrap();
    let every = || {
        made.metrics
            .iter()
            .map(|m| m.update_every())
            .collect::<Vec<_>>()
    };
    assert_eq!(every(), [1, 60, 3600]);
    host.define_chart(
        &ChartSpec {
            update_every: 10,
            ..chart("a", "b", "")
        },
        1,
    )
    .unwrap();
    assert_eq!(every(), [10, 600, 36000]);
    // 3600 times this does not fit: the tier keeps what it had
    host.define_chart(
        &ChartSpec {
            update_every: 1_000_000,
            ..chart("a", "b", "")
        },
        1,
    )
    .unwrap();
    assert_eq!(every(), [1_000_000, 60_000_000, 36000]);
    host.define_chart(
        &ChartSpec {
            update_every: u32::MAX,
            ..chart("a", "b", "")
        },
        1,
    )
    .unwrap();
    assert_eq!(known.update_every(), 1_000_000);
}

#[derive(Default)]
struct Journal {
    lines: Mutex<Vec<String>>,
    chart: Option<Uuid>,
    dimension: Option<Uuid>,
}
impl Journal {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.lock())
    }
}
impl Hooks for Journal {
    fn known_chart(&self, _: &Host, _: &str, _: &str) -> Option<Uuid> {
        self.chart
    }
    fn known_dimension(&self, _: &Chart, _: &str) -> Option<Uuid> {
        self.dimension
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        assert!(
            chart.collection.try_lock().is_some(),
            "the chart is unlocked"
        );
        self.lines.lock().push(format!("chart {}", chart.id));
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        assert!(chart.flags().contains(ChartFlags::REMOVED));
        self.lines.lock().push(format!("no chart {}", chart.id));
    }
    fn dimension_changed(&self, _: &Arc<Chart>, dimension: &Arc<Dimension>) {
        self.lines
            .lock()
            .push(format!("dimension {}", dimension.id));
    }
    fn dimension_removed(&self, _: &Arc<Chart>, dimension: &Arc<Dimension>, kept: bool) {
        self.lines
            .lock()
            .push(format!("no dimension {} {kept}", dimension.id));
    }
}

#[test]
fn subsystems_hear_once_of_each_change() {
    let journal = Arc::new(Journal {
        chart: Some(Uuid::from_u128(1)),
        dimension: Some(Uuid::from_u128(2)),
        ..Journal::default()
    });
    let (_hosts, host, _) = daemon(journal.clone());
    let known = host.define_chart(&chart("a", "b", ""), 1).unwrap();
    let made = known.define_dimension(&dimension("d"), 1).unwrap();
    assert_eq!(
        (known.uuid, made.uuid),
        (Uuid::from_u128(1), Uuid::from_u128(2))
    );
    assert_eq!(journal.take(), ["chart a.b", "dimension d"]);
    host.define_chart(&chart("a", "b", ""), 1).unwrap();
    known.define_dimension(&dimension("d"), 1).unwrap();
    assert!(journal.take().is_empty());

    let version = known.version();
    known.set_obsolete(5);
    known.set_obsolete(6);
    known.set_dimension_obsolete(&made);
    known.set_dimension_obsolete(&made);
    assert_eq!(journal.take(), ["chart a.b", "dimension d"]);
    assert_eq!(known.version(), version + 2);
    assert!(host.find_chart("a.b", 7).is_none());
    assert!(made.flags().contains(DimensionFlags::OBSOLETE));
    host.define_chart(&chart("a", "b", ""), 8).unwrap();
    known.define_dimension(&dimension("d"), 8).unwrap();
    assert_eq!(journal.take(), ["chart a.b", "dimension d"]);
    assert_eq!(known.version(), version + 4);
    assert!(host.find_chart("a.b", 9).is_some());
    assert_eq!(known.last_accessed(), 9);

    assert!(known.remove());
    assert!(!known.remove());
    assert_eq!(journal.take(), ["no chart a.b", "no dimension d false"]);
}

#[test]
fn the_cleanup_waits_for_the_age() {
    let journal = Arc::new(Journal::default());
    let (hosts, host, _) = daemon(journal.clone());
    let known = host.define_chart(&chart("a", "b", ""), 1000).unwrap();
    let old = known.define_dimension(&dimension("old"), 1000).unwrap();
    let live = known.define_dimension(&dimension("live"), 1000).unwrap();
    assert!(collect(&known, 1000));
    known.set_dimension_obsolete(&old);
    journal.take();

    hosts.clean_up(1100);
    assert!(journal.take().is_empty(), "exactly the time is not enough");
    assert!(
        host.flags()
            .contains(HostFlags::PENDING_OBSOLETE_DIMENSIONS)
    );
    known.set_flags(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    hosts.clean_up(1101);
    assert!(journal.take().is_empty(), "it replicates");
    known.clear_flags(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    let locked = known.lock_collection();
    assert_eq!(hosts.clean_up(1101), CleanupReport::default());
    drop(locked);
    let report = hosts.clean_up(1101);
    assert_eq!((report.charts, report.dimensions), (0, 1));
    assert_eq!(journal.take(), ["no dimension old true"]);
    assert!(
        !host
            .flags()
            .contains(HostFlags::PENDING_OBSOLETE_DIMENSIONS)
    );
    assert_eq!(live.position.load(std::sync::atomic::Ordering::Relaxed), 0);

    known.set_obsolete(1150);
    hosts.clean_up(1250);
    assert!(host.chart_by_id("a.b").is_some(), "it was accessed at 1150");
    host.define_chart(&chart("a", "b", ""), 1250).unwrap();
    hosts.clean_up(5000);
    assert!(host.chart_by_id("a.b").is_some(), "it is alive");
    known.set_obsolete(5000);
    assert_eq!(hosts.clean_up(5101).charts, 1);
    assert!(host.charts().is_empty() && by_name(&host, "a.b").is_none());
    assert!(!collect(&known, 5101));
    assert_eq!(
        known.define_dimension(&dimension("x"), 1).err(),
        Some(DefineError::Removed)
    );
}

/// `pluginsd_obsolete_dimension-unittest.c`: reviving waits for whoever has the chart, and what was removed can be made again.
#[test]
fn reviving_waits_for_the_lock() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let known = host.define_chart(&chart("a", "b", ""), 1).unwrap();
    let made = known.define_dimension(&dimension("d"), 1).unwrap();
    known.set_dimension_obsolete(&made);
    let locked = known.lock_collection_owned();
    std::thread::scope(|scope| {
        let revive = scope.spawn(|| known.define_dimension(&dimension("d"), 2));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!revive.is_finished());
        drop(locked);
        assert!(revive.join().unwrap().is_ok());
    });
    assert!(!made.flags().contains(DimensionFlags::OBSOLETE));

    assert!(known.remove_dimension(&made));
    assert!(!known.remove_dimension(&made));
    let again = known.define_dimension(&dimension("d"), 3).unwrap();
    assert!(!Arc::ptr_eq(&again, &made));
    assert!(collect(&known, 4));
}

#[test]
fn only_disks_keep_identities() {
    let journal = Arc::new(Journal::default());
    let engine = Arc::new(Engine {
        mode: Some(DbMode::Ram),
        ..Engine::default()
    });
    let hosts = Hosts::new(settings(), journal.clone());
    let spec = HostSpec {
        mode: DbMode::Ram,
        ..host_spec(LOCAL, "", &[engine])
    };
    let host = hosts.define_localhost(&spec, 1).unwrap();
    let known = host.define_chart(&chart("a", "b", ""), 1).unwrap();
    known.define_dimension(&dimension("d"), 1).unwrap();
    assert_eq!(known.lock_collection().entries, 4096);
    collect(&known, 5);
    journal.take();
    known.remove();
    assert_eq!(journal.take(), ["no chart a.b", "no dimension d false"]);
}

#[test]
fn retention_ends_with_the_last_update() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let known = host.define_chart(&chart("a", "b", ""), 1).unwrap();
    assert_eq!(known.retention(None, 100), None);
    known.define_dimension(&dimension("d"), 1).unwrap();
    collect(&known, 50);
    assert_eq!(
        known.retention(Some(0), 100),
        Some(Retention {
            first: 49,
            last: 50
        })
    );
    collect(&known, 60);
    assert_eq!(
        known.retention(None, 100),
        Some(Retention {
            first: 50,
            last: 60
        })
    );
    assert_eq!(
        known.retention(None, 55),
        Some(Retention {
            first: 50,
            last: 55
        })
    );
    assert_eq!(
        known.retention(Some(7), 100),
        Some(Retention {
            first: 59,
            last: 60
        })
    );
}

#[test]
fn many_dimensions_go_in_one_pass() {
    const MANY: usize = 20_000;
    let journal = Arc::new(Journal::default());
    let (hosts, host, _) = daemon(journal.clone());
    let known = host.define_chart(&chart("a", "b", ""), 1000).unwrap();
    let ids: Vec<_> = (0..MANY).map(|n| n.to_string()).collect();
    let made: Vec<_> = ids
        .iter()
        .map(|id| known.define_dimension(&dimension(id), 1000).unwrap())
        .collect();
    let (stay, go): (Vec<_>, Vec<_>) = made.iter().enumerate().partition(|(at, _)| at % 100 == 0);
    for (_, dimension) in &go {
        known.set_dimension_obsolete(dimension);
    }
    journal.take();
    let start = std::time::Instant::now();
    assert_eq!(hosts.clean_up(1101).dimensions, go.len());
    // one by one it takes several seconds
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    assert_eq!(journal.take().len(), go.len());
    let live: Vec<_> = stay.iter().map(|(_, d)| Arc::clone(d)).collect();
    let left = known.dimensions();
    assert!(left.len() == live.len() && left.iter().zip(&live).all(|(a, b)| Arc::ptr_eq(a, b)));
    let mut collection = known.lock_collection();
    for dimension in &live {
        assert!(collection.dimension_mut(dimension).is_some());
    }
    assert!(collection.dimension_mut(go[0].1).is_none());
    assert!(go[0].1.flags().contains(DimensionFlags::REMOVED));
}

#[test]
fn variables_of_a_chart_go_to_the_parent() {
    let (_hosts, host, _) = daemon(Arc::new(()));
    let known = host.define_chart(&chart("a", "b", ""), 1).unwrap();
    let must_send = || {
        known
            .clear_flags(ChartFlags::UPSTREAM_SEND_VARIABLES)
            .contains(ChartFlags::UPSTREAM_SEND_VARIABLES)
    };
    assert!(!must_send());
    known.set_variable("max", 5.0);
    assert_eq!(known.variables.get("max"), Some(5.0));
    assert!(must_send());
    known.set_variable("max", 5.0);
    assert!(!must_send(), "nothing changed");
}

#[test]
fn a_clock_that_jumped_forward_keeps_no_chart() {
    let (hosts, host, _) = daemon(Arc::new(()));
    let far = 1_000_000;
    let known = host.define_chart(&chart("a", "b", ""), 1000).unwrap();
    known.define_dimension(&dimension("d"), 1000).unwrap();
    assert!(collect(&known, far));
    assert!(host.find_chart("a.b", far).is_some());
    assert!(host.find_chart("a.b", 1010).is_some());
    assert_eq!(known.last_accessed(), 1010);
    known.touch_accessed(far);
    known.set_flags(ChartFlags::OBSOLETE);
    host.set_flags(HostFlags::PENDING_OBSOLETE_CHARTS);
    assert_eq!(hosts.clean_up(1020).charts, 0, "its age starts now");
    assert_eq!(hosts.clean_up(1120).charts, 0);
    assert_eq!(hosts.clean_up(1121).charts, 1);
}
