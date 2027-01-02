// SPDX-License-Identifier: GPL-3.0-or-later
//! The times of the data: what the engine has, and the clock.

use crate::support::*;
use nd_contexts::*;
use std::sync::{Arc, atomic::Ordering::Relaxed};

use nd_base::Seconds;
use nd_storage::Retention;

use crate::run::{HOST, Run, T};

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
fn what_has_no_data_goes_although_the_clock_was_set_back() {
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
