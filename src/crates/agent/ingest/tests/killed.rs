// SPDX-License-Identifier: GPL-3.0-or-later
//! The history that is asked for after the daemon was killed: its engine kept the samples of each dimension up to another
//! time.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nd_base::{DbMode, SnFlags};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Backfill, Chart, Hooks, Host, HostTier};
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Sample, Tier, TierStatistics,
};
use support::{Daemon, dimension_points};
use uuid::Uuid;

const NOW: i64 = 1_700_000_000;

/// Its samples outlive the daemon.
struct Disk {
    memory: MemTier,
    metrics: Mutex<HashMap<Uuid, Arc<dyn Metric>>>,
    /// The end of each sample that arrived, and of how many it is made. The engine does not keep that.
    counts: Counts,
}

type Counts = Arc<Mutex<Vec<(Uuid, i64, u32)>>>;

struct Counted {
    metric: Arc<dyn Metric>,
    counts: Counts,
}

struct CountedCollector {
    id: Uuid,
    collector: Box<dyn Collector>,
    counts: Counts,
}

impl Metric for Counted {
    fn id(&self) -> Uuid {
        self.metric.id()
    }
    fn retention(&self) -> Option<Retention> {
        self.metric.retention()
    }
    fn update_every(&self) -> u32 {
        self.metric.update_every()
    }
    fn collect(&self, update_every: u32, group: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        Box::new(CountedCollector {
            id: self.id(),
            collector: self.metric.collect(update_every, group),
            counts: self.counts.clone(),
        })
    }
    fn query(&self, after: i64, before: i64, priority: Priority) -> Box<dyn Cursor> {
        self.metric.query(after, before, priority)
    }
    fn page_time_to_close(&self) -> Option<i64> {
        None
    }
}

impl Collector for CountedCollector {
    fn store(&mut self, sample: Sample) {
        let end = (sample.end_time / 1_000_000) as i64;
        self.counts
            .lock()
            .unwrap()
            .push((self.id, end, sample.count));
        self.collector.store(sample);
    }
    fn restart_at(&mut self, time: i64) {
        self.collector.restart_at(time);
    }
    fn flush(&mut self) {
        self.collector.flush();
    }
    fn set_update_every(&mut self, update_every: u32) {
        self.collector.set_update_every(update_every);
    }
    fn finish(self: Box<Self>) -> bool {
        self.collector.finish()
    }
}

impl Disk {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            memory: MemTier::new(MemoryMode::Alloc, 10_000, 1),
            metrics: Mutex::default(),
            counts: Counts::default(),
        })
    }
    /// A sample of 1 for each second.
    fn store(&self, id: &str, first: i64, last: i64) {
        let metric = self.metric_or_create(&uuid_of(id), 1, 10_000);
        let mut collector = metric.collect(1, &self.group(0));
        for time in first..=last {
            collector.store(Sample {
                end_time: time as u64 * 1_000_000,
                sum: 1.0,
                min: 1.0,
                max: 1.0,
                count: 1,
                anomaly_count: 0,
                flags: SnFlags::ORDINARY_SOURCE.with(SnFlags::NOT_ANOMALOUS),
            });
        }
    }
}

impl Tier for Disk {
    fn mode(&self) -> DbMode {
        self.memory.mode()
    }
    fn metric(&self, id: &Uuid) -> Option<Arc<dyn Metric>> {
        self.metrics.lock().unwrap().get(id).cloned()
    }
    fn metric_or_create(&self, id: &Uuid, update_every: u32, entries: u32) -> Arc<dyn Metric> {
        let mut metrics = self.metrics.lock().unwrap();
        let new = || {
            Arc::new(Counted {
                metric: self.memory.metric_or_create(id, update_every, entries),
                counts: self.counts.clone(),
            }) as Arc<dyn Metric>
        };
        metrics.entry(*id).or_insert_with(new).clone()
    }
    fn retention(&self, id: &Uuid) -> Option<Retention> {
        self.memory.retention(id)
    }
    fn delete_retention(&self, id: &Uuid) {
        self.memory.delete_retention(id);
    }
    fn group(&self, seed: u64) -> Arc<dyn MetricGroup> {
        self.memory.group(seed)
    }
    fn statistics(&self) -> TierStatistics {
        self.memory.statistics()
    }
}

/// The metadata outlives the daemon too.
struct Known;

fn uuid_of(id: &str) -> Uuid {
    let mut bytes = [7; 16];
    bytes[..id.len()].copy_from_slice(id.as_bytes());
    Uuid::from_bytes(bytes)
}

impl Hooks for Known {
    fn known_chart(&self, _: &Host, id: &str, _: &str) -> Option<Uuid> {
        Some(uuid_of(id))
    }
    fn known_dimension(&self, _: &Chart, id: &str) -> Option<Uuid> {
        Some(uuid_of(id))
    }
}

fn after_a_kill(disks: &[Arc<Disk>; 2]) -> (Daemon, Arc<Host>) {
    let daemon = Daemon::with(Backfill::Full, Arc::new(Known));
    let tiers = [1, 60].into_iter().zip(disks);
    let tiers = tiers.map(|(grouping, disk)| HostTier {
        engine: disk.clone(),
        grouping,
    });
    let host = daemon.child_host_with(tiers.collect());
    (daemon, host)
}

fn feed(session: &mut nd_ingest::Session<support::Noted>, lines: &str) -> String {
    let mut reply = Vec::new();
    for line in lines.split_inclusive('\n') {
        session.feed(line.as_bytes(), &mut reply).unwrap();
    }
    String::from_utf8(reply).unwrap()
}

fn definition(dimensions: &str) -> String {
    let dimensions: String = dimensions
        .split(' ')
        .map(|id| format!("DIMENSION {id}\n"))
        .collect();
    format!(
        "CHART t.c '' T u f ctx line 1 1\n{dimensions}CHART_DEFINITION_END {} {NOW} {NOW}\n",
        NOW - 5000
    )
}

#[test]
fn each_dimension_gets_what_it_lacks_and_nothing_twice() {
    let disks = [Disk::new(), Disk::new()];
    disks[0].store("most", NOW - 4000, NOW - 10);
    disks[0].store("less", NOW - 4000, NOW - 300);
    // not collected any more when the daemon was killed
    disks[0].store("stopped", NOW - 4000, NOW - 3000);
    let (daemon, host) = after_a_kill(&disks);
    let mut session = daemon.child(host.clone(), false);
    let asked = feed(&mut session, &definition("most less stopped never"));
    let from = NOW - 300;
    assert_eq!(
        asked,
        format!("REPLAY_CHART \"t.c\" \"true\" {from} {NOW}\n")
    );

    let mut answer = String::from("RBEGIN t.c\n");
    for time in from + 1..=NOW {
        answer += &format!(
            "RBEGIN '' {} {time} {NOW}\nRSET most 2 A\nRSET less 2 A\n",
            time - 1
        );
    }
    answer += &format!("REND 1 {from} {NOW} true {from} {NOW} {NOW}\n");
    assert_eq!(feed(&mut session, &answer), "");
    // what came twice would be in the minute that is not over, so it goes on until that is stored
    for time in NOW + 1..=NOW + 180 {
        daemon.set_time(time as u64 * 1_000_000);
        let live = format!("BEGIN2 t.c 1 {time} #\nSET2 most 2 # A\nSET2 less 2 # A\nEND2\n");
        feed(&mut session, &live);
    }

    let chart = host.chart_by_id("t.c").unwrap();
    for (id, own) in [("most", NOW - 10), ("less", NOW - 300)] {
        let dimension = chart.dimension(id).unwrap();
        let expected: Vec<_> = (NOW - 4000..=NOW + 180)
            .map(|time| (time, if time <= own { 1.0 } else { 2.0 }))
            .collect();
        assert_eq!(dimension_points(&dimension), expected, "{id}");
        let counts = disks[1].counts.lock().unwrap();
        let minutes: Vec<_> = counts.iter().filter(|c| c.0 == uuid_of(id)).collect();
        assert!(minutes.len() > 60);
        // the first one is not whole
        for (_, end, count) in &minutes[1..] {
            assert_eq!(*count, 60, "{id} {end}");
        }
    }
    session.close();
}

/// Its samples were all in memory.
#[test]
fn a_dimension_of_a_new_chart_may_have_lost_everything() {
    let disks = [Disk::new(), Disk::new()];
    disks[0].store("most", NOW - 500, NOW - 10);
    let (daemon, host) = after_a_kill(&disks);
    let mut session = daemon.child(host, false);
    let asked = feed(&mut session, &definition("most lost"));
    let from = NOW - 502;
    assert_eq!(
        asked,
        format!("REPLAY_CHART \"t.c\" \"true\" {from} {NOW}\n")
    );
    session.close();
}

/// The clock of the child is a minute ahead, so what it asks for includes what the parent takes for the future.
#[test]
fn a_child_that_is_ahead_gets_nothing_stored_twice() {
    const CHILD: i64 = NOW + 60;
    for (stored_until, clock, last) in [
        // still ahead
        (CHILD - 10, CHILD, CHILD),
        // it was ahead, and is right now: what is stored is of the future
        (NOW + 3600, NOW, NOW),
    ] {
        let disks = [Disk::new(), Disk::new()];
        disks[0].store("a", NOW - 500, NOW - 100);
        disks[0].store("a", stored_until - 5, stored_until);
        let before = disks[0].counts.lock().unwrap().len();
        let (daemon, host) = after_a_kill(&disks);
        let mut session = daemon.child(host, false);
        let define = format!(
            "CHART t.c '' T u f ctx line 1 1\nDIMENSION a\nCHART_DEFINITION_END {} {last} {clock}\n",
            NOW - 5000
        );
        assert!(feed(&mut session, &define).starts_with("REPLAY_CHART"));
        let from = NOW - 20;
        let mut answer = String::from("RBEGIN t.c\n");
        for time in from + 1..=last {
            answer += &format!("RBEGIN '' {} {time} {clock}\nRSET a 2 A\n", time - 1);
        }
        answer += &format!("REND 1 {} {last} true {from} {last} {clock}\n", NOW - 5000);
        feed(&mut session, &answer);
        session.close();

        let counts = disks[0].counts.lock().unwrap();
        let new: Vec<i64> = counts[before..].iter().map(|c| c.1).collect();
        let first = if clock == CHILD { stored_until } else { from } + 1;
        assert_eq!(new, (first..=last).collect::<Vec<_>>(), "clock {clock}");
    }
}
