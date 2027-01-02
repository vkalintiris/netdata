// SPDX-License-Identifier: GPL-3.0-or-later
//! Many messages at once: the scripts that run and those that wait.

use std::sync::mpsc;
use std::sync::mpsc::RecvTimeoutError;

use crate::sim::{Sim, usage};

#[test]
fn the_next_script_starts_when_one_ends() {
    let mut sim = Sim::new(&usage());
    sim.many_charts(40, 95.0);
    sim.load();
    assert_eq!(sim.messages().len(), 8);
    // the clock does not move
    for _ in 0..10 {
        sim.alerts.send_more();
    }
    assert_eq!(sim.messages().len(), 40);
}

#[test]
fn the_thread_of_the_rules_starts_them_between_its_runs() {
    let mut sim = Sim::new(&usage());
    sim.many_charts(40, 95.0);
    sim.alerts.load();
    sim.alerts.replay_ended();
    let stopper = sim.alerts.stopper();
    sim.state.borrow_mut().stop_at_scripts = Some((40, stopper.clone()));
    // without the watchdog the run would never end when it fails
    let (ended, has_ended) = mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        let is_stuck = has_ended.recv_timeout(nd_test::LIMIT) == Err(RecvTimeoutError::Timeout);
        if is_stuck {
            stopper.interrupt();
        }
        is_stuck
    });
    sim.alerts.run();
    assert_eq!(sim.messages().len(), 40);
    drop(ended);
    assert!(!watchdog.join().unwrap(), "only the watchdog ended the run");
}
