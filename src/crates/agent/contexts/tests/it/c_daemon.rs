// SPDX-License-Identifier: GPL-3.0-or-later
//! Against a C daemon.

use crate::support::*;
use nd_contexts::*;
use std::sync::Arc;

use nd_base::ChartType;

use crate::run::{HOST, Run, T};

/// The same events were given to the C daemon at 5e09cda807 by a plugin; the expected values are those of its
/// `/api/v1/contexts?options=full` and `/api/v2/contexts`, before and after a restart.
#[test]
fn the_same_events_give_what_the_c_daemon_gives() {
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
