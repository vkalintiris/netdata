// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts of the daemon on this engine while a clock is set back. The model decides whether they start again, and the engine
//! follows it in all tiers. This is here because the clock of the engine can be set only in this crate.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

use nd_base::{DbMode, Seconds, SnFlags, StoragePoint};
use nd_model::collect::{Anomalies, Now, Timing};
use nd_model::{
    Backfill, Chart, ChartSpec, Dimension, DimensionSpec, Hooks, Host, HostSpec, HostTier, Hosts,
    Settings,
};
use nd_storage::Priority;
use nd_system_info::SystemInfo;
use tempfile::TempDir;
use uuid::Uuid;

use super::{Engine, EngineConfig, TierConfig};

/// A day starts here, so that windows of all tiers do.
pub const START: Seconds = 20_833 * 86_400;
/// So many intervals of a chart are in a point of each tier.
pub const GROUPINGS: [u32; 3] = [1, 60, 240];
const BEFORE: f64 = 1.0;
const AFTER: f64 = 2.0;

/// How the samples come.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    /// From a collector here: our clock is ahead, and is set back.
    Own,
    /// From a child whose clock is ahead, and is set back. Ours is right.
    Points,
    /// The same, as history that the child sends.
    History,
}

/// The same after a restart of the daemon.
fn identity(id: &str) -> Option<Uuid> {
    let mut bytes = [7; 16];
    bytes
        .iter_mut()
        .zip(id.bytes())
        .for_each(|(to, from)| *to = from);
    Some(Uuid::from_bytes(bytes))
}

struct Known;

impl Hooks for Known {
    fn known_chart(&self, _: &Host, id: &str, _: &str) -> Option<Uuid> {
        identity(id)
    }
    fn known_dimension(&self, _: &Chart, id: &str) -> Option<Uuid> {
        identity(id)
    }
}

/// A daemon with one chart, which can start again with what it stored.
pub struct World {
    pub chart: Arc<Chart>,
    /// The second one is not always collected.
    pub dimensions: [Arc<Dimension>; 2],
    every: u32,
    host: Arc<Host>,
    _hosts: Arc<Hosts>,
    _engine: Engine,
    /// Our clock.
    pub clock: Arc<AtomicI64>,
    dir: Arc<TempDir>,
}

impl World {
    pub fn new(every: u32) -> Self {
        let dir = Arc::new(tempfile::tempdir().unwrap());
        Self::start(every, dir, Arc::new(AtomicI64::new(START)))
    }

    pub fn restart(self) -> Self {
        let (every, dir, clock) = (self.every, self.dir.clone(), self.clock.clone());
        // the engine ends before another one takes its files
        drop(self);
        Self::start(every, dir, clock)
    }

    fn start(every: u32, dir: Arc<TempDir>, clock: Arc<AtomicI64>) -> Self {
        let engine = Engine::open(EngineConfig {
            direct_io: false,
            available_memory: || None,
            reader_threads: 1,
            clock: Arc::clone(&clock),
            ..EngineConfig::new(dir.path(), vec![TierConfig::default(); GROUPINGS.len()])
        })
        .unwrap();
        let settings = Settings {
            gap_when_lost: 3,
            backfill: Backfill::New,
            cleanup_obsolete_charts_after: 3600,
            cleanup_orphan_hosts_after: 3600,
            cleanup_ephemeral_hosts_after: 3600,
        };
        let hosts = Hosts::new(settings, Arc::new(Known));
        let tier = |(tier, grouping)| HostTier {
            engine: engine.tier(tier).unwrap(),
            grouping,
        };
        let spec = HostSpec {
            machine_guid: "11111111-1111-1111-1111-111111111111",
            hostname: "here",
            registry_hostname: "",
            os: "linux",
            timezone: "UTC",
            abbreviated_timezone: "UTC",
            utc_offset: 0,
            program_name: "netdata",
            program_version: "v2",
            update_every: 1,
            ephemeral: false,
            system: Arc::new(SystemInfo::default()),
            mode: DbMode::DbEngine,
            history: 3600,
            tiers: (0..).zip(GROUPINGS).map(tier).collect(),
        };
        let host = hosts.define_localhost(&spec, clock.load(Relaxed)).unwrap();
        let (chart, dimensions) = define(&host, every, clock.load(Relaxed));
        Self {
            chart,
            dimensions,
            every,
            host,
            _hosts: hosts,
            _engine: engine,
            clock,
            dir,
        }
    }

    /// The chart is removed and comes again, with the same identity.
    pub fn define_again(&mut self) {
        self.chart.remove();
        let now = self.clock.load(Relaxed);
        (self.chart, self.dimensions) = define(&self.host, self.every, now);
    }

    /// Collects a value at `time`, by the clock of whoever collects. `ours` is our clock.
    /// False when an own chart waits for the clock.
    pub fn collect(
        &self,
        source: Source,
        ours: Seconds,
        time: Seconds,
        value: f64,
        both: bool,
    ) -> bool {
        self.clock.store(ours, Relaxed);
        let now = Now {
            wall: ours as u64 * 1_000_000,
            since_boot: 1000,
        };
        let every = self.chart.update_every();
        let dimensions = &self.dimensions[..1 + usize::from(both)];
        match source {
            Source::Own => {
                let mut update = self.chart.begin_update(now).unwrap();
                for dimension in dimensions {
                    update.set(dimension, value).unwrap();
                }
                return update.finish(Timing::Now);
            }
            Source::Points => {
                let mut points = self
                    .chart
                    .begin_points(now, every, time, time, Anomalies::Child)
                    .unwrap();
                for dimension in dimensions {
                    points
                        .store(dimension, value.into(), value, SnFlags::NOT_ANOMALOUS)
                        .unwrap();
                }
                points.finish();
            }
            Source::History => {
                let mut history = self.chart.begin_replication(now).unwrap();
                let start = time - Seconds::from(every);
                history.point(start, time, Some(time)).unwrap();
                for dimension in dimensions {
                    history
                        .store(dimension, value, SnFlags::NOT_ANOMALOUS)
                        .unwrap();
                }
                history.finish();
            }
        }
        true
    }

    /// The points that end from `first` to `last`, without gaps.
    pub fn points(
        &self,
        dimension: usize,
        tier: usize,
        first: Seconds,
        last: Seconds,
    ) -> Vec<StoragePoint> {
        let metric = &self.dimensions[dimension].metrics[tier];
        let mut cursor = metric.query(first, last, Priority::Normal);
        std::iter::from_fn(|| cursor.next())
            .filter(|point| !point.sum.is_nan() && (first..=last).contains(&point.end_time))
            .collect()
    }
}

fn define(host: &Arc<Host>, every: u32, now: Seconds) -> (Arc<Chart>, [Arc<Dimension>; 2]) {
    let spec = ChartSpec {
        type_id: "a",
        id: "b",
        update_every: every,
        ..ChartSpec::default()
    };
    let chart = host.define_chart(&spec, now).unwrap();
    let dimensions = ["always", "sometimes"].map(|id| {
        let spec = DimensionSpec {
            id,
            ..DimensionSpec::default()
        };
        chart.define_dimension(&spec, now).unwrap()
    });
    (chart, dimensions)
}

/// Collects up to a step back of `back` seconds, which comes `phase` intervals into a window of tier 1, and then until all
/// that was ahead is replaced. All times are ends of intervals.
fn check(source: Source, every: u32, back: Seconds, phase: Seconds) {
    let what = format!("{source:?} every {every} s, {back} s back, phase {phase}");
    let world = World::new(every);
    let every = Seconds::from(every);
    let ahead_until = START + (300 + phase) * every;
    // the clock that is wrong is ahead by `back`
    for time in (START + every..=ahead_until).step_by(every as usize) {
        let ours = match source {
            Source::Own => time,
            _ => time - back,
        };
        let both = time <= ahead_until - 5 * every;
        world.collect(source, ours, time, BEFORE, both);
    }

    // the next interval that ends by the right clock
    let right = ahead_until + every - back;
    let first = right + (every - right.rem_euclid(every)) % every;
    let restarts = ahead_until > first + 60;
    let last = first.max(ahead_until) + 600 * every;
    for time in (first..=last).step_by(every as usize) {
        world.collect(source, time, time, AFTER, true);
    }

    // an own chart begins with its first update, and stores from the second one on
    let begins = first + if source == Source::Own { every } else { 0 };
    for dimension in 0..world.dimensions.len() {
        // while the chart waits, a child can still send what only one dimension lacks
        let lacks = match (dimension, source) {
            (0, _) | (_, Source::Own) => 0,
            _ => 5,
        };
        let goes_on = match restarts {
            true => begins,
            false => first.max(ahead_until - lacks * every + every),
        };
        let expected: Vec<_> = (goes_on..=last).step_by(every as usize).collect();
        let points = world.points(dimension, 0, 1, last);
        assert!(
            points
                .windows(2)
                .all(|pair| pair[0].end_time < pair[1].end_time),
            "{what}"
        );
        let after = points.iter().filter(|point| point.sum == AFTER);
        let after: Vec<_> = after.map(|point| point.end_time).collect();
        assert!(
            after == expected,
            "{what}, {dimension}: {goes_on}, {after:?}"
        );

        for (tier, grouping) in (0..).zip(GROUPINGS).skip(1) {
            let window = every * Seconds::from(grouping);
            // The one that had the step. As in C, a new window that begins with the end of another one has that too.
            let with_step = match restarts {
                true => goes_on.div_euclid(window) * window + window,
                false => (ahead_until + window - 1).div_euclid(window) * window,
            };
            let points = world.points(dimension, tier, 1, last);
            let after: Vec<_> = points
                .iter()
                .filter(|point| point.end_time > with_step)
                .map(|point| (point.end_time, point.count, point.sum))
                .collect();
            let complete = |n: Seconds| {
                let end = with_step + n * window;
                (end, grouping, AFTER * f64::from(grouping))
            };
            let expected: Vec<_> = (1..=after.len() as Seconds).map(complete).collect();
            assert_eq!(after, expected, "{what}, {dimension}, tier {tier}");
            // the last one or two wait for their turn
            let end = with_step + after.len() as Seconds * window;
            assert!(end + 2 * window >= last, "{what}, tier {tier}: {end}");
            // it is stored too
            assert!(
                points.iter().any(|point| point.end_time == with_step),
                "{what}, {dimension}, tier {tier}"
            );
        }
    }
}

#[test]
fn a_clock_that_is_set_back() {
    for every in [1, 10, 60] {
        for source in [Source::Own, Source::Points, Source::History] {
            for back in [30, 60, 61, 62, 65, 90, 300, 3600] {
                for phase in [0, 1, 2, 30, 59] {
                    check(source, every, back, phase);
                }
            }
        }
    }
}
