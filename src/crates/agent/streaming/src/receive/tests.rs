// SPDX-License-Identifier: GPL-3.0-or-later
//! Children over real sockets: the one of this crate, and one that sends what a test writes.

mod admission;
mod disconnection;
mod hostile;
mod load;
mod logs;
mod messages;
mod parent;
mod replication;

use std::{sync::Arc, time::Duration};

use nd_base::Seconds;
use nd_model::Chart;
use nd_test::wait_until;

use self::parent::Parent;
use crate::send::tests::child::{Child, collect, stored, wall};

const RAW: &str = "44444444-4444-4444-4444-444444444444";

const CHART: &str = "CHART 'app.x' '' 'Title' 'units' 'fam' 'ctx' line 10 1 '' 'plug' 'mod'\nDIMENSION 'd' '' absolute 1 1\n";

/// Everything the child has is at the parent, and nothing else. The first sample ever is not: a parent asks for what
/// is after the start of the retention.
fn assert_same(parent: &Parent, child: &Child, charts: &[Arc<Chart>]) {
    let guid = &*child.local.machine_guid_text;
    let has_all = || {
        charts.iter().all(|chart| {
            let theirs = parent
                .host(guid)
                .and_then(|host| host.chart_by_id(&chart.id));
            theirs.is_some_and(|theirs| {
                theirs.last_updated() == chart.last_updated() && !theirs.is_replicating()
            })
        })
    };
    wait_until("the parent has the last samples", has_all);
    let host = parent.host(guid).unwrap();
    for chart in charts {
        let theirs = stored(&host.chart_by_id(&chart.id).unwrap());
        for (dimension, mut samples) in stored(chart) {
            let theirs = &theirs[&dimension];
            if theirs.len() + 1 == samples.len() {
                samples.pop_first();
            }
            let missing: Vec<_> = samples
                .iter()
                .filter(|s| theirs.get(s.0) != Some(s.1))
                .collect();
            assert!(
                missing.is_empty() && theirs.len() == samples.len(),
                "{} {dimension}: {} of {} missing, first {:?}, parent has {}",
                &*chart.id,
                missing.len(),
                samples.len(),
                missing.first(),
                theirs.len(),
            );
        }
    }
}

/// So far back that a test can go on with a second in each millisecond, and does not reach the future.
const ROOM: Seconds = 20_000;

fn fill(chart: &Arc<Chart>, seconds: Seconds) {
    let end = wall() - ROOM;
    for at in end - seconds..end {
        assert!(collect(chart, at));
    }
}

fn is_live(parent: &Parent, child: &Child) -> bool {
    let host = parent.host(&child.local.machine_guid_text);
    host.is_some_and(|host| {
        let status = parent.receivers.status(&host);
        let connection = status.and_then(|status| status.connection);
        connection.is_some_and(|c| c.replicating.now == 0 && c.replication_answers > 0)
    })
}

fn run(charts: &[Arc<Chart>], mut until: impl FnMut() -> bool) {
    let mut now = charts
        .iter()
        .map(|chart| chart.last_updated())
        .max()
        .unwrap();
    wait_until("the end of collection", || {
        now += 1;
        assert!(now < wall(), "the parent refuses samples from the future");
        for chart in charts {
            collect(chart, now);
        }
        std::thread::sleep(Duration::from_millis(1));
        until()
    });
}
