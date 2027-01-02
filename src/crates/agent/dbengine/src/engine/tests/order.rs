// SPDX-License-Identifier: GPL-3.0-or-later
//! Which pages are written before which.

use nd_base::now_s;

use super::*;
use crate::format::files::faults::{Broken, Fault};

#[test]
fn a_page_of_a_deleted_metric_takes_no_other_with_it() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    let broken = Broken::new(&dir, Fault::HangWrite);
    a_batch(&tier, start, 1.0);
    wait_until("the writer is at work", || {
        lock(&engine.tiers[0].queue).is_writing()
    });
    tier.delete_retention(&id(5));
    let mut collector = collect(&tier, 5);
    for time in start..start + 10 {
        collector.store(sample(time, 2.0));
    }
    drop(collector);
    drop(broken);
    // the old page is written, the new one is not
    wait_until("the old page is written", || {
        !lock(&engine.tiers[0].queue).is_writing()
    });
    let expected: Vec<_> = (start..start + 10).map(|time| (time, 2.0)).collect();
    assert_eq!(values(&tier, 5), expected);
    engine.flush();
    let retention = tier.retention(&id(5)).unwrap();
    assert_eq!((retention.first, retention.last), (start, start + 9));
}

/// Others close pages all the time, so that the slow writer never gets to the end of them: a flush that waited for these too
/// would not come back.
#[test]
fn a_flush_does_not_wait_for_what_comes_later() {
    const WAITING: u64 = 1000;
    in_time("the flushes", || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        lose_nothing(&engine);
        let _slow = Broken::new(&dir, Fault::SlowWrite(2 << 20));
        let unwritten = || lock(&engine.tiers[0].queue).unwritten();
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            let _end = SetAtEnd(&done);
            for thread in 0..4 {
                let (tier, done) = (&tier, &done);
                scope.spawn(move || {
                    let mut collector = collect(tier, thread);
                    let mut time = now_s() - 10_000_000;
                    while !done.load(Relaxed) {
                        if unwritten() >= WAITING {
                            thread::sleep(Duration::from_micros(100));
                            continue;
                        }
                        // each sample has its own page
                        collector.store(sample(time, 1.0));
                        collector.flush();
                        time += 1;
                    }
                });
            }
            wait_until("the pages of many extents", || unwritten() >= WAITING);
            for _ in 0..20 {
                let closed = lock(&engine.tiers[0].queue).closed_pages();
                engine.flush();
                let queue = lock(&engine.tiers[0].queue);
                assert!(queue.oldest().is_none_or(|oldest| oldest > closed));
            }
        });
    });
}
