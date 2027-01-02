// SPDX-License-Identifier: GPL-3.0-or-later
//! A child with a model and a parent of a few hundred lines, over real sockets.

pub mod child;
mod faults;
mod history;
mod lifetime;
mod messages;
mod parent;
mod storms;
mod tls;

pub use self::parent::info;

use std::{sync::Arc, time::Duration};

use nd_base::Seconds;
use nd_model::Chart;
use nd_test::wait_until;

use self::{
    child::{Child, stored, wall},
    parent::Parent,
};
use crate::send::State;

/// Waits until the parent has the newest samples, then compares everything.
fn assert_same(parent: &Parent, charts: &[Arc<Chart>]) {
    for chart in charts {
        let here = stored(chart);
        let is_there = || {
            let seen = parent.seen.lock();
            let known = seen.charts.get(&*chart.id);
            here.iter().all(|(id, samples)| {
                let last = |samples: &child::Samples| samples.keys().next_back().copied();
                known
                    .and_then(|known| known.dimensions.get(id))
                    .and_then(last)
                    == last(samples)
            })
        };
        wait_until(&format!("all of {} arrives", &*chart.id), is_there);
        let seen = parent.seen.lock();
        for (id, samples) in &here {
            let there = &seen.charts[&*chart.id].dimensions[id];
            // the sample at the first second of retention has its start before it, and parents ask for what comes after
            let missing: Vec<_> = samples
                .iter()
                // the storage does not give small numbers back to the last bit
                .filter(|(time, value)| {
                    let there = there.get(time);
                    there.is_none_or(|there| (there - *value).abs() > 1e-9 * value.abs())
                })
                .map(|(time, value)| (time, value, there.get(time)))
                .collect();
            assert!(
                missing.is_empty(),
                "{} {id}: {} of {} differ, from {:?} to {:?}; the child has {:?}",
                &*chart.id,
                missing.len(),
                samples.len(),
                missing.first(),
                missing.last(),
                samples.first_key_value(),
            );
        }
    }
    assert_eq!(parent.seen.lock().breaches, Vec::<String>::new());
}

fn run_until_live(child: &Child, chart: &Arc<Chart>, collect: fn(&Arc<Chart>, Seconds) -> bool) {
    let mut now = chart.last_updated().max(wall() - 5000);
    wait_until("the chart is live", || {
        now += 1;
        collect(chart, now);
        // not faster than so, or the samples would come from the future
        std::thread::sleep(Duration::from_millis(1));
        child
            .sender
            .status(&child.local)
            .is_some_and(|status| status.state == State::Running)
    });
}
