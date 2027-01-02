// SPDX-License-Identifier: GPL-3.0-or-later
//! A panic in one of the threads of the engine costs little.

use nd_base::now_s;

use super::*;
use crate::format::files::faults::{Broken, Fault};

#[test]
fn a_panic_in_the_writer_costs_one_extent() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 10_000;
    a_batch(&tier, start, 1.0);
    engine.flush();
    let _broken = Broken::new(&dir, Fault::Panic);
    a_batch(&tier, start + 10, 2.0);
    engine.flush();
    let statistics = of_tier(&engine);
    assert_eq!(statistics.writer_panics, 1);
    assert_eq!(u128::from(statistics.pages_lost), METRICS);
    assert_eq!(u128::from(statistics.samples_lost), METRICS * 10);
    assert_eq!(tier.retention(&id(5)).unwrap().last, start + 9);

    a_batch(&tier, start + 20, 3.0);
    engine.flush();
    let statistics = of_tier(&engine);
    assert_eq!(statistics.writer, WriterState::Working);
    assert_eq!(u128::from(statistics.pages_lost), METRICS);
    assert_eq!(engine.statistics().dirty_bytes, 0);
    drop((engine, tier));
    let (engine, tier, _) = open(temp.path());
    let kept: Vec<_> = values(&tier, 5).iter().map(|(_, value)| *value).collect();
    assert_eq!(kept, [[1.0; 10], [3.0; 10]].concat());
    engine.shutdown();
    assert_eq!(of_tier(&engine).writer, WriterState::Ended);
}

#[test]
fn a_panic_after_the_write_leaves_nothing_to_wait_for() {
    in_time("a flush or the shutdown", move || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 10_000;
        let _broken = Broken::new(&dir, Fault::PanicInPublish);
        a_batch(&tier, start, 1.0);
        engine.flush();
        let statistics = of_tier(&engine);
        assert_eq!(statistics.writer_panics, 1);
        assert_eq!(u128::from(statistics.pages_lost), METRICS);
        assert_eq!(statistics.dirty_bytes, 0);
        a_batch(&tier, start + 10, 2.0);
        engine.shutdown();
        assert_eq!(u128::from(of_tier(&engine).pages_lost), METRICS);
    });
}

#[test]
fn a_panic_in_a_write_of_several_extents_costs_only_what_has_caused_it() {
    in_time("a flush", move || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        // the pages of a round fit
        engine.shared.least_room.store(queue::LEAST_ROOM, Relaxed);
        let start = now_s() - 1_000_000;
        let mut batches = 0;
        // until the builders were fast enough for a write of several
        while of_tier(&engine).writer_panics == 0 {
            assert!(batches < 4000);
            let broken = Broken::new(&dir, Fault::HangWrite);
            for _ in 0..40 {
                a_batch(&tier, start + batches * 10, 1.0);
                batches += 1;
            }
            assert_eq!(of_tier(&engine).pages_lost, 0);
            // one extent of this test fits
            broken.change(Fault::PanicAbove(16 << 10));
            engine.flush();
        }
        let statistics = of_tier(&engine);
        assert_eq!((statistics.pages_lost, statistics.dirty_bytes), (0, 0));
        drop((engine, tier));
        let (_engine, tier, _) = open(temp.path());
        assert_eq!(values(&tier, 5).len(), batches as usize * 10);
    });
}

fn panics_once() -> Option<u64> {
    static CALLED: AtomicBool = AtomicBool::new(false);
    assert!(CALLED.swap(true, Relaxed), "the first call fails");
    None
}

#[test]
fn a_panic_in_the_maintenance_does_not_end_it() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(EngineConfig {
        available_memory: panics_once,
        ..config(temp.path(), 1)
    })
    .unwrap();
    let tier = engine.tier(0).unwrap();
    let before = engine.statistics().cache.capacity;
    // the cache grows with what is collected
    let mut collectors: Vec<_> = (0..5000).map(|n| collect(&tier, n)).collect();
    let time = now_s();
    for collector in &mut collectors {
        collector.store(sample(time, 1.0));
    }
    wait_until("the cache grows", || {
        engine.statistics().cache.capacity > before
    });
}
