// SPDX-License-Identifier: GPL-3.0-or-later
//! What a query selects.

use crate::support::*;
use nd_contexts::*;
use std::sync::{Arc, atomic::Ordering::Relaxed};

use uuid::Uuid;

use crate::run::{Run, T, pattern};

#[test]
fn a_selection_has_what_its_window_and_patterns_ask_for() {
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
