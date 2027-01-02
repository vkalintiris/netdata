// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts that are made again, move or go, and hosts that are loaded when they are needed.

use crate::support::*;
use nd_contexts::*;
use std::sync::{Arc, atomic::Ordering::Relaxed};

use crate::run::{HOST, Run, T};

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
fn a_chart_made_again_takes_over_and_late_calls_change_nothing() {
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
