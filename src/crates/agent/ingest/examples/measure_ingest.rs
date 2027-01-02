// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines per second on one core, over a storage engine that keeps nothing.
//!
//! `cargo run --release -p nd-ingest --example measure_ingest`

#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use nd_base::{DbMode, Seconds};
use nd_functions::{Definition, Reply, Uuid};
use nd_ingest::{Child, Outward, Replication, Session};
use nd_model::collect::Now;
use nd_model::{Backfill, Host, HostSpec, HostTier, Hosts, Settings};
use nd_plugin_proto::command::Config;
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Sample, Tier, TierStatistics,
};
use nd_system_info::SystemInfo;

struct Null;
struct Group;
impl MetricGroup for Group {}
impl Collector for Null {
    fn store(&mut self, sample: Sample) {
        std::hint::black_box(sample);
    }
    fn restart_at(&mut self, _: Seconds) {}
    fn flush(&mut self) {}
    fn set_update_every(&mut self, _: u32) {}
    fn finish(self: Box<Self>) -> bool {
        false
    }
}
struct NullMetric(Uuid);
impl Metric for NullMetric {
    fn id(&self) -> Uuid {
        self.0
    }
    fn retention(&self) -> Option<Retention> {
        None
    }
    fn update_every(&self) -> u32 {
        1
    }
    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        Box::new(Null)
    }
    fn query(&self, _: Seconds, _: Seconds, _: Priority) -> Box<dyn Cursor> {
        unreachable!("nothing reads")
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}
impl Tier for Null {
    fn mode(&self) -> DbMode {
        DbMode::DbEngine
    }
    fn metric(&self, _: &Uuid) -> Option<Arc<dyn Metric>> {
        None
    }
    fn metric_or_create(&self, id: &Uuid, _: u32, _: u32) -> Arc<dyn Metric> {
        Arc::new(NullMetric(*id))
    }
    fn retention(&self, _: &Uuid) -> Option<Retention> {
        None
    }
    fn delete_retention(&self, _: &Uuid) {}
    fn group(&self, _: u64) -> Arc<dyn MetricGroup> {
        Arc::new(Group)
    }
    fn statistics(&self) -> TierStatistics {
        TierStatistics::default()
    }
}

struct Silent;
impl Outward for Silent {
    fn function_add(&mut self, _: &Arc<Host>, _: Definition<'_>) {}
    fn function_del(&mut self, _: &Arc<Host>, _: bool, _: &[u8]) {}
    fn function_result(&mut self, _: Uuid, _: Reply) {}
    fn function_progress(&mut self, _: Uuid, _: u64, _: u64) {}
    fn config(&mut self, _: &Config<'_>) -> bool {
        true
    }
    fn stream_path(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn ml_model(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn claimed_id(&mut self, _: &Arc<Host>, _: Option<Uuid>) {}
}

fn spec(guid: &str) -> HostSpec<'_> {
    HostSpec {
        machine_guid: guid,
        hostname: "measured",
        registry_hostname: "measured",
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "test",
        update_every: 1,
        ephemeral: false,
        system: Arc::new(SystemInfo::default()),
        mode: DbMode::DbEngine,
        history: 3600,
        tiers: Box::new([HostTier {
            engine: Arc::new(Null),
            grouping: 1,
        }]),
    }
}

const START: u64 = 1_700_000_000;
const LINES: usize = 2_000_000;

fn measure(interpolated: bool, dimensions: usize) {
    let settings = Settings {
        gap_when_lost: 3,
        backfill: Backfill::None,
        cleanup_obsolete_charts_after: 3600,
        cleanup_orphan_hosts_after: 3600,
        cleanup_ephemeral_hosts_after: 0,
    };
    let hosts = Hosts::new(settings, Arc::new(()));
    let localhost = hosts
        .define_localhost(&spec("11111111-1111-1111-1111-111111111111"), 1)
        .unwrap();
    let clock = Arc::new(AtomicU64::new(START * 1_000_000));
    let mut session = if interpolated {
        let child = Child {
            update_every: 1,
            float_baseline: true,
            ml_models: true,
            replication: Replication::default(),
        };
        Session::child(hosts.clone(), localhost, child, Silent)
    } else {
        Session::plugin(hosts.clone(), localhost, "measure.plugin", 1, Silent)
    };
    let shared = clock.clone();
    session.set_clock(Arc::new(move || Now {
        wall: shared.load(Ordering::Relaxed),
        since_boot: 1000,
    }));

    let mut reply = Vec::new();
    let mut feed = |session: &mut Session<Silent>, line: &str| {
        session.feed(line.as_bytes(), &mut reply).unwrap();
    };
    feed(&mut session, "CHART m.chart '' t u f c line 1 1\n");
    for d in 0..dimensions {
        feed(&mut session, &format!("DIMENSION dim{d} '' absolute 1 1\n"));
    }

    let per_round = dimensions + 2;
    let rounds = LINES / per_round;
    let mut text = String::new();
    for round in 0..rounds {
        let end = START + round as u64 + 1;
        if interpolated {
            writeln!(text, "BEGIN2 'm.chart' 1 {end} #").unwrap();
            for d in 0..dimensions {
                writeln!(text, "SET2 'dim{d}' {} # A", round + d).unwrap();
            }
            text.push_str("END2\n");
        } else {
            text.push_str("BEGIN m.chart 1000000\n");
            for d in 0..dimensions {
                writeln!(text, "SET dim{d} = {}", round + d).unwrap();
            }
            text.push_str("END\n");
        }
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();

    let started = Instant::now();
    for (round, group) in lines.chunks(per_round).enumerate() {
        clock.store((START + round as u64 + 1) * 1_000_000, Ordering::Relaxed);
        for line in group {
            feed(&mut session, line);
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    println!(
        "{:<18} {dimensions:>3} dimensions: {:>5.1} million lines/s, {:>5.1} million values/s",
        if interpolated {
            "BEGIN2/SET2/END2"
        } else {
            "BEGIN/SET/END"
        },
        lines.len() as f64 / seconds / 1e6,
        (rounds * dimensions) as f64 / seconds / 1e6,
    );
}

fn main() {
    for interpolated in [false, true] {
        for dimensions in [1, 10, 100] {
            measure(interpolated, dimensions);
        }
    }
}
