// SPDX-License-Identifier: GPL-3.0-or-later
//! How the work of a run grows with the alerts.

use std::time::Duration;

use nd_test::processor_time;

use crate::sim::{Sim, usage};

/// The processor time of the tick after the files are read with `alerts` new alerts, and one when all their series are silent.
fn ticks(alerts: usize) -> [Duration; 2] {
    let text = usage().replace("interval: 10s", "interval: 1s");
    let mut sim = Sim::new(&text);
    sim.many_charts(alerts, 85.0);
    let first = processor_time(|| {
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
        processor_time(|| {
            sim.run(1, &[]);
        }),
    ]
}

#[test]
fn the_time_of_a_run_grows_with_the_alerts_not_with_their_square() {
    // the memory that others use at the same time makes some of them longer, and none shorter
    let least = |alerts| {
        let times = [ticks(alerts), ticks(alerts), ticks(alerts)];
        [0, 1].map(|what| times.iter().map(|time| time[what]).min().unwrap())
    };
    let (small, large) = (least(250), least(2000));
    for (what, (small, large)) in ["new alerts", "silent series"]
        .into_iter()
        .zip(small.into_iter().zip(large))
    {
        // 8 times as many: about 8 times as long, and 64 times when it grows with the square
        assert!(large < 24 * small, "{what}: {small:?} -> {large:?}");
    }
}
