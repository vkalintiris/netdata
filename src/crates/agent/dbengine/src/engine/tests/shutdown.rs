// SPDX-License-Identifier: GPL-3.0-or-later
//! How long an end takes, and what it costs.

use nd_base::now_s;

use super::*;
use crate::format::files::faults::{self, Broken, Fault};

/// Longer than any test waits.
const HOUR: Duration = Duration::from_secs(3600);

#[test]
fn a_shutdown_with_a_limit_does_not_wait_for_a_disk_that_hangs() {
    in_time("the shutdown", move || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 10_000;
        let broken = Broken::new(&dir, Fault::HangWrite);
        a_batch(&tier, start, 1.0);
        a_batch(&tier, start + 10, 1.0);
        let mut collector = collect(&tier, 500);
        collector.store(sample(start, 1.0));
        let given_up = engine.shutdown_while_writing(Duration::from_millis(200), HOUR);
        assert_eq!(u128::from(given_up), 2 * METRICS + 1);
        // others hear the same, and none waits for what was given up
        assert_eq!(
            engine.shutdown_while_writing(HOUR, Duration::ZERO),
            given_up
        );
        engine.flush();
        drop(engine);
        // the writer that is left behind could still write
        let again = Engine::open(config(temp.path(), 1));
        assert!(matches!(again, Err(OpenError::Locked { tier: 0, .. })));
        drop(broken);
        wait_until("the lock is free", || {
            Engine::open(config(temp.path(), 1)).is_ok()
        });
    });
}

#[test]
fn a_second_shutdown_has_its_own_limit() {
    in_time("the shutdown", move || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 10_000;
        let broken = Broken::new(&dir, Fault::HangWrite);
        a_batch(&tier, start, 1.0);
        a_batch(&tier, start + 10, 1.0);
        let mut collector = collect(&tier, 500);
        collector.store(sample(start, 1.0));
        let pages = 2 * METRICS as u64 + 1;
        let millis = Duration::from_millis;
        thread::scope(|scope| {
            let first = scope.spawn(|| engine.shutdown_while_writing(HOUR, HOUR));
            wait_until("the first one is at it", || lock(&engine.threads).is_none());
            assert_eq!(engine.shutdown_while_writing(HOUR, millis(200)), pages);
            assert_eq!(engine.shutdown_while_writing(millis(200), HOUR), pages);
            let third = scope.spawn(|| engine.shutdown_while_writing(HOUR, HOUR));
            drop(broken);
            assert_eq!(first.join().unwrap(), 0);
            assert_eq!(third.join().unwrap(), 0);
        });
        assert_eq!(engine.shutdown_while_writing(HOUR, Duration::ZERO), 0);
    });
}

#[test]
fn a_shutdown_ends_when_the_disk_has_errors() {
    in_time("the shutdown", move || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier, dir) = open(temp.path());
        let start = now_s() - 10_000;
        let _broken = Broken::new(&dir, Fault::Write(faults::DISK_BROKEN));
        for batch in 0..20 {
            a_batch(&tier, start + batch * 10, 1.0);
        }
        engine.shutdown();
        assert_eq!(u128::from(of_tier(&engine).pages_lost), 20 * METRICS);
    });
}

#[test]
fn a_shutdown_with_time_left_stores_everything() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, _) = open(temp.path());
    let start = now_s() - 10_000;
    a_batch(&tier, start, 1.0);
    assert_eq!(engine.shutdown_while_writing(HOUR, HOUR), 0);
    drop((engine, tier));
    let (_engine, tier, _) = open(temp.path());
    assert_eq!(values(&tier, 3).len(), 10);
}

#[test]
fn a_shutdown_takes_its_time_while_the_disk_gets_on() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let start = now_s() - 100_000;
    drop(many_open_pages(&tier, 5000, start));
    let _open = many_open_pages(&tier, 5000, start + 1000);
    let broken = Broken::new(&dir, Fault::SlowWrite(1 << 20));
    let began = Instant::now();
    let patience = Duration::from_secs(2);
    let lost = engine.shutdown_while_writing(patience, HOUR);
    assert_eq!(lost, 0);
    assert!(began.elapsed() > patience, "{began:?}");
    drop(broken);
    assert_eq!(engine.statistics().dirty_bytes, 0);
    drop((engine, tier));
    let (_engine, tier, _) = open(temp.path());
    for metric in (1000..6000).step_by(97) {
        assert_eq!(values(&tier, metric).len(), 200, "metric {metric}");
    }
}

#[test]
fn a_very_slow_disk_gets_on_too() {
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier, dir) = open(temp.path());
    let _open = many_open_pages(&tier, 1500, now_s() - 100_000);
    let _broken = Broken::new(&dir, Fault::SlowWrite(150 << 10));
    let began = Instant::now();
    let patience = Duration::from_millis(2500);
    let lost = engine.shutdown_while_writing(patience, HOUR);
    assert_eq!(lost, 0);
    // the first write alone takes longer
    assert!(began.elapsed() > patience, "{began:?}");
}

#[test]
fn a_shutdown_gives_up_a_disk_that_hangs_or_takes_too_long() {
    for (fault, patience, limit) in [
        (Fault::HangWrite, Duration::from_millis(300), HOUR),
        (Fault::SlowWrite(512 << 10), HOUR, Duration::from_secs(3)),
    ] {
        in_time("the shutdown", move || {
            let temp = tempfile::tempdir().unwrap();
            let (engine, tier, dir) = open(temp.path());
            let _open = many_open_pages(&tier, 10_000, now_s() - 100_000);
            let _broken = Broken::new(&dir, fault);
            let lost = engine.shutdown_while_writing(patience, limit);
            // each page is stored or told as lost, but those that the writer has can still be stored
            let stored = of_tier(&engine).extents_written * 109;
            assert!(lost + stored >= 10_000, "{lost} and {stored}");
            assert_eq!(lost == 10_000, fault == Fault::HangWrite, "{lost}");
        });
    }
}
