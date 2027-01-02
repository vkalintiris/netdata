// SPDX-License-Identifier: GPL-3.0-or-later
//! Many threads at once.

use crate::support::*;
use nd_contexts::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use crate::run::{Run, T};

/// Charts come, move, are made again and go on many threads, while others read, tick, rotate and unload.
#[test]
fn changes_from_many_threads_leave_every_context_consistent() {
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
