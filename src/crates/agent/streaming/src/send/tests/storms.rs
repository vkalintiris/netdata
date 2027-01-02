// SPDX-License-Identifier: GPL-3.0-or-later
//! Several threads collect while charts come and go and the connection is cut again and again.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use nd_base::Seconds;
use nd_model::Chart;
use nd_stream_proto::Capabilities;
use nd_test::{SetAtEnd, wait_until};

use super::assert_same;
use crate::send::State;
use crate::send::tests::{
    child::{Child, chart, collect, conf, dimension, point, wall},
    parent::Parent,
};

fn storm(capabilities: Capabilities, collect: fn(&Arc<Chart>, Seconds) -> bool) {
    const THREADS: usize = 6;
    const POINTS: Seconds = 6000;
    let parent = Parent::new();
    *parent.capabilities.lock() = capabilities;
    let child = Child::new(conf(&parent.text()));
    let start = wall() - 10_000;
    let is_done = AtomicBool::new(false);
    let mut charts = Vec::new();
    std::thread::scope(|scope| {
        let _end = SetAtEnd(&is_done);
        let workers: Vec<_> = (0..THREADS)
            .map(|worker| {
                let host = &child.local;
                scope.spawn(move || {
                    let charts: Vec<_> = (0..4)
                        .map(|number| chart(host, &format!("t{worker}c{number}"), 3))
                        .collect();
                    for at in start..start + POINTS {
                        for (number, chart) in charts.iter().enumerate() {
                            collect(chart, at);
                            // a chart that gets a dimension is defined and replicated again
                            if number == 1 && at % 1500 == 0 {
                                let count = chart.dimensions().len();
                                dimension(chart, count);
                            }
                            // an obsolete chart comes back with its next sample
                            if number == 2 && at % 700 == 0 {
                                chart.set_obsolete(at);
                            }
                        }
                        if at % 100 == 0 {
                            // short-lived charts
                            let gone = self::chart(host, &format!("t{worker}gone{at}"), 1);
                            collect(&gone, at);
                            collect(&gone, at + 1);
                            gone.set_obsolete(at);
                            if at % 200 == 0 {
                                gone.remove();
                            }
                            std::thread::sleep(Duration::from_millis(40));
                        }
                    }
                    charts
                })
            })
            .collect();
        scope.spawn(|| {
            let mut size = 1;
            parent.budget.store(0, Ordering::Relaxed);
            while !is_done.load(Ordering::Relaxed) {
                // the last connection used it up, so this is for the next one
                if parent.budget.load(Ordering::Relaxed) <= 0 {
                    parent.budget.store(size, Ordering::Relaxed);
                    size = (size * 7 + 3) % 400_000;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            parent.budget.store(i64::MAX, Ordering::Relaxed);
        });
        for worker in workers {
            charts.extend(worker.join().unwrap());
        }
    });
    let connections = child.sender.status(&child.local).unwrap().connections;
    assert!(connections > 5, "only {connections} connections");
    // one more, so that charts with a cut definition are told again
    for chart in &charts {
        collect(chart, start + POINTS);
    }
    wait_until("a chart waits for its turn", || {
        for chart in &charts {
            collect(chart, chart.last_updated() + 1);
        }
        std::thread::sleep(Duration::from_millis(20));
        let status = child.sender.status(&child.local).unwrap();
        status.state == State::Running
    });
    assert_same(&parent, &charts);
}

#[test]
fn storm_of_collected_samples() {
    storm(Capabilities::ours(Capabilities::empty()), collect);
}

#[test]
fn storm_of_points() {
    storm(Capabilities::ours(Capabilities::empty()), point);
}

#[test]
fn storm_with_an_old_parent() {
    let old = Capabilities::IEEE754 | Capabilities::SLOTS | Capabilities::COMPRESSIONS;
    storm(Capabilities::ours(old), collect);
}
