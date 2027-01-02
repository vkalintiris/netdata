// SPDX-License-Identifier: GPL-3.0-or-later
//! More samples than the disk takes: what waits, and what is dropped.

use nd_base::now_s;

use super::*;
use crate::format::files::faults::{Broken, Fault};

fn end_all(collectors: Vec<Vec<Box<dyn Collector>>>) {
    thread::scope(|scope| {
        for part in collectors {
            scope.spawn(move || drop(part));
        }
    });
}

#[test]
fn the_end_of_many_metrics_loses_nothing_and_waits_for_nobody() {
    for fault in [Fault::SlowWrite(10 << 20), Fault::HangWrite] {
        in_time("the end of many metrics", move || {
            let temp = tempfile::tempdir().unwrap();
            let (engine, tier, dir) = open(temp.path());
            let start = now_s() - 100_000;
            let ending = many_open_pages(&tier, 10_000, start);
            let before = engine.shared.unsaved();
            assert!(before > 10 << 20, "{before}");
            let mut going_on: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
            for collector in &mut going_on {
                collector.store(sample(start, 1.0));
            }

            let broken = Broken::new(&dir, fault);
            let waits = || of_tier(&engine).collection_waits;
            let waits_before = waits();
            end_all(ending);
            assert_eq!(waits(), waits_before);
            // others start and end pages all the time
            for time in start + 1..start + 5000 {
                for collector in &mut going_on {
                    collector.store(sample(time, 1.0));
                }
            }
            assert_eq!(of_tier(&engine).pages_lost, 0, "{fault:?}");
            drop(broken);
            drop(going_on);
            engine.flush();
            assert_eq!(engine.statistics().dirty_bytes, 0);
            // the memory of that time is not for ever
            let (most, _) = engine.shared.limits();
            assert!(most < 2 << 20, "{most}");
            drop((engine, tier));
            let (_engine, tier, _) = open(temp.path());
            for metric in (1000..11_000).step_by(97) {
                assert_eq!(values(&tier, metric).len(), 100, "metric {metric}");
            }
            assert_eq!(values(&tier, 1).len(), 5000);
        });
    }
}

#[test]
fn the_memory_has_a_limit_after_many_metrics_ended() {
    for fault in [Fault::SlowWrite(1 << 20), Fault::HangWrite] {
        in_time("collection", move || {
            let temp = tempfile::tempdir().unwrap();
            let (engine, tier, dir) = open(temp.path());
            let start = now_s() - 100_000;
            let ending = many_open_pages(&tier, 1500, start);
            let peak = engine.shared.unsaved();
            let _broken = Broken::new(&dir, fault);
            end_all(ending);
            // more than fits, by metrics that take little at a time
            let mut collectors: Vec<_> = (0..METRICS).map(|n| collect(&tier, n)).collect();
            let mut largest = 0;
            for time in start..start + 30_000 {
                for (n, collector) in collectors.iter_mut().enumerate() {
                    collector.store(sample(time, noise(time, n)));
                }
                largest = largest.max(engine.shared.unsaved());
            }
            // what was collected, once more for the disk, a quarter of it, and pages of the last second
            let limit = peak * 9 / 4 + (1 << 20);
            assert!(largest < limit, "{largest} of {limit}");
            let statistics = of_tier(&engine);
            if fault == Fault::HangWrite {
                assert!(statistics.pages_lost > 100, "{statistics:?}");
            } else {
                assert!(statistics.collection_waits > 0, "{statistics:?}");
            }
            let last = start + 29_999;
            assert_eq!(values(&tier, 7).last(), Some(&(last, noise(last, 7))));
        });
    }
}
