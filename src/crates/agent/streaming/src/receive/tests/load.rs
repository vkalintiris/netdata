// SPDX-License-Identifier: GPL-3.0-or-later
//! Many children at once.

use nd_test::{wait_for, wait_until};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::parent::{Options, Parent, RawChild, query};
use super::{CHART, RAW};
use crate::send::tests::child::wall;

/// Many that connected before it say nothing, and it is read all the same. Would each of them have a turn of a second, a few
/// at a time, it took longer than this waits.
#[test]
fn no_child_waits_for_another() {
    const SILENT: usize = 60;
    let parent = Parent::new(Options::default());
    let started = Instant::now();
    let _silent: Vec<_> = (0..SILENT as u128)
        .map(|n| RawChild::accepted(&parent, &Uuid::from_u128(0x3000 + n).to_string()))
        .collect();
    let mut child = RawChild::accepted(&parent, RAW);
    let now = wall();
    child.send(CHART);
    child.send(&format!("CHART_DEFINITION_END {} {now} {now}\n", now - 50));
    child.expect("REPLAY_CHART");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert_eq!(parent.receivers.connected(), SILENT + 1);
}

/// They come and go at the same time.
#[test]
fn many_children() {
    let parent = Parent::new(Options::default());
    std::thread::scope(|scope| {
        for number in 0..40u128 {
            let parent = &parent;
            scope.spawn(move || {
                let guid = Uuid::from_u128(0x1000 + number).to_string();
                for _ in 0..5 {
                    // busy for as long as the end of the last connection is not done with
                    let mut child = wait_for("it is taken again", || {
                        let child = RawChild::new(parent, &query(&guid));
                        child.is_accepted().then_some(child)
                    });
                    let now = wall();
                    child.send(CHART);
                    child.send(&format!("CHART_DEFINITION_END {} {now} {now}\n", now - 50));
                    child.expect("REPLAY_CHART");
                    drop(child);
                    let host = parent.host(&guid).unwrap();
                    wait_until("it is gone", || !host.is_online());
                    wait_until("nobody holds it", || {
                        parent.receivers.status(&host).unwrap().connection.is_none()
                    });
                }
            });
        }
    });
    wait_until("all are gone", || parent.receivers.connected() == 0);
    assert_eq!(parent.endings().len(), 200);
}
