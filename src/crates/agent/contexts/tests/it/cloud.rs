// SPDX-License-Identifier: GPL-3.0-or-later
//! What Netdata Cloud is told.

use crate::support::*;
use nd_contexts::*;
use std::sync::{Arc, atomic::Ordering::Relaxed};

use nd_storage::Retention;

use crate::run::{HOST, Run, T};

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
