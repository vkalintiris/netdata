// SPDX-License-Identifier: GPL-3.0-or-later
//! Which identity a chart and a dimension get, and how long it is kept.

use crate::support::*;
use nd_contexts::*;
use std::sync::{Arc, atomic::Ordering::Relaxed};

use nd_base::Seconds;
use uuid::Uuid;

use crate::run::{HOST, Run, T};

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
