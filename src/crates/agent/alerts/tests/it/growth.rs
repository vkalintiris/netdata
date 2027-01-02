// SPDX-License-Identifier: GPL-3.0-or-later
//! How the work of a run grows with the alerts. In processor time, which a busy machine does not stretch.

use crate::sim::{Sim, usage};

/// The processor time of this thread for `work`, in microseconds.
fn time_of(work: impl FnOnce()) -> u64 {
    let used = || {
        let (user, system) = nd_sys::thread_processor_time().unwrap();
        user + system
    };
    let start = used();
    work();
    used() - start
}

/// The tick after the files are read with `alerts` new alerts, and one when all their series are silent.
fn ticks(alerts: usize) -> [u64; 2] {
    let text = usage().replace("interval: 10s", "interval: 1s");
    let mut sim = Sim::new(&text);
    sim.many_charts(alerts, 85.0);
    let first = time_of(|| {
        sim.load();
    });
    assert_eq!(
        sim.log().iter().filter(|one| one.to == "Warning").count(),
        alerts
    );
    // long after the last sample, and long enough after the start of the node
    let mut state = sim.state.borrow_mut();
    state.now += 600;
    state.uptime += 600;
    drop(state);
    sim.run(1, &[]);
    [
        first,
        time_of(|| {
            sim.run(1, &[]);
        }),
    ]
}

#[test]
fn the_time_of_a_run_grows_with_the_alerts_not_with_their_square() {
    let (small, large) = (ticks(250), ticks(2000));
    for (what, (small, large)) in ["new alerts", "silent series"]
        .into_iter()
        .zip(small.into_iter().zip(large))
    {
        // 8 times as many: about 8 times as long, and 64 times when it grows with the square
        assert!(large < 24 * small, "{what}: {small} us -> {large} us");
    }
}
