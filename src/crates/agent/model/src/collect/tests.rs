// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::Arc;

use nd_base::{Algorithm, DbMode, Microseconds, Seconds, SnFlags};
use nd_memdb::{MemTier, MemoryMode};
use parking_lot::Mutex;

use super::*;
use crate::{
    Collected, DimensionFlags, DimensionSpec, Host, HostSpec, HostTier, Hosts,
    testing::{LOCAL, host_spec, settings},
};
use world::{Event, Shape, World, spec};

mod chart_life;
mod clock;
mod cost;
mod script;
mod world;

const START: Seconds = 1_700_000_000;

fn at(second: Seconds) -> Now {
    Now {
        wall: microseconds(second),
        since_boot: 100,
    }
}
fn world(algorithm: Algorithm) -> (World, Arc<Dimension>) {
    let mut world = World::new(Shape::default(), Arc::new(()));
    let dimension = world.add(spec(algorithm));
    (world, dimension)
}
/// One sample at the start of a second.
fn sample(chart: &Arc<Chart>, dimension: &Dimension, second: Seconds, value: impl Into<Collected>) {
    let mut update = chart.begin_update(at(second)).unwrap();
    update.set(dimension, value).unwrap();
    assert!(update.finish(Timing::Now));
}
/// A host whose samples are only in memory, 100 of each dimension.
fn host_in_memory() -> (Arc<Hosts>, Arc<Host>, Arc<MemTier>) {
    let hosts = Hosts::new(settings(), Arc::new(()));
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 100, 1));
    let spec = HostSpec {
        mode: DbMode::Alloc,
        history: 100,
        tiers: [HostTier {
            engine: engine.clone(),
            grouping: 1,
        }]
        .into(),
        ..host_spec(LOCAL, "here", &[])
    };
    let host = hosts.define_localhost(&spec, START).unwrap();
    (hosts, host, engine)
}
fn is_gap(point: &(Seconds, f64)) -> bool {
    point.1.is_nan()
}

/// Writes down the calls, and whether the chart was locked.
#[derive(Default)]
struct Recorder {
    calls: Arc<Mutex<Vec<(&'static str, bool)>>>,
}
impl Recorder {
    fn call(&self, name: &'static str, chart: &Chart) {
        let locked = chart.collection.is_locked();
        self.calls.lock().push((name, locked));
    }
}
struct RecordedStream(Arc<Mutex<Vec<(&'static str, bool)>>>);
impl UpdateStream for RecordedStream {
    fn collected(&mut self, chart: &Chart, _: &ChartCollection, _: bool) {
        let locked = chart.collection.is_locked();
        self.0.lock().push(("collected", locked));
    }
    fn stored(
        &mut self,
        chart: &Chart,
        _: &DimensionCollection,
        _: Microseconds,
        _: f64,
        _: SnFlags,
    ) {
        self.0.lock().push(("stored", chart.collection.is_locked()));
    }
    fn finish(self: Box<Self>, chart: &Chart) {
        self.0.lock().push(("finish", chart.collection.is_locked()));
    }
}
impl Hooks for Recorder {
    fn chart_changed(&self, chart: &Arc<Chart>) {
        self.call("chart_changed", chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, _: &Arc<Dimension>) {
        self.call("dimension_changed", chart);
    }
    fn update_stream(&self, chart: &Arc<Chart>, _: Microseconds) -> Option<Box<dyn UpdateStream>> {
        self.call("update_stream", chart);
        Some(Box::new(RecordedStream(self.calls.clone())))
    }
    fn collect_point_begin(&self, chart: &Chart) {
        self.call("begin", chart);
    }
    fn collect_is_anomalous(
        &self,
        dimension: &Dimension,
        _: Seconds,
        _: f64,
        _: bool,
    ) -> Option<bool> {
        self.call("predict", &dimension.chart.upgrade().unwrap());
        Some(true)
    }
    fn collect_received_anomaly(&self, dimension: &Dimension, _: bool) {
        self.call("received", &dimension.chart.upgrade().unwrap());
    }
    fn collect_stored(&self, chart: &Chart, dimensions: &mut dyn Iterator<Item = &Dimension>) {
        assert!(dimensions.count() > 0);
        self.call("told", chart);
    }
    fn collect_point_end(&self, chart: &Chart) {
        self.call("end", chart);
    }
    fn chart_replicated(&self, chart: &Arc<Chart>) {
        self.call("chart_replicated", chart);
    }
}
fn recorded() -> (World, Arc<Dimension>, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let mut world = World::new(Shape::default(), recorder.clone());
    let dimension = world.add(spec(Algorithm::Absolute));
    calls(&recorder);
    (world, dimension, recorder)
}
fn calls(recorder: &Recorder) -> Vec<(&'static str, bool)> {
    std::mem::take(&mut *recorder.calls.lock())
}

/// Of each sample that the engine got, whether it says that it is not anomalous.
fn stored_as_ordinary(world: &World) -> Vec<bool> {
    let log = world.log.lock();
    let flags = log.iter().map(|(_, _, event)| match event {
        Event::Stored(sample) => sample.flags.contains(SnFlags::NOT_ANOMALOUS),
        other => panic!("{other:?}"),
    });
    flags.collect()
}

#[test]
fn hooks_of_samples_run_in_order_and_only_some_under_the_lock() {
    let (world, dimension, recorder) = recorded();
    sample(&world.chart, &dimension, START, 1);
    calls(&recorder);
    world.chart.set_flags(ChartFlags::OBSOLETE);
    dimension.set_flags(DimensionFlags::OBSOLETE);
    sample(&world.chart, &dimension, START + 1, 2);
    assert_eq!(
        calls(&recorder),
        [
            ("update_stream", false),
            ("collected", true),
            ("begin", true),
            ("predict", true),
            ("stored", true),
            ("told", true),
            ("end", true),
            ("finish", false),
            ("chart_changed", false),
            ("dimension_changed", false),
        ]
    );
    assert!(!world.chart.flags().contains(ChartFlags::OBSOLETE));
    assert!(!dimension.flags().contains(DimensionFlags::OBSOLETE));
}

#[test]
fn hooks_of_points_run_in_order_and_only_some_under_the_lock() {
    let (world, dimension, recorder) = recorded();
    for (who, hook) in [(Anomalies::Child, "received"), (Anomalies::Here, "predict")] {
        let second = START + who as Seconds;
        let begin = world.chart.begin_points(at(second), 1, second, second, who);
        let mut points = begin.unwrap();
        let stored = points.store(&dimension, 1.into(), 1.0, SnFlags::NOT_ANOMALOUS);
        stored.unwrap();
        points.finish();
        assert_eq!(
            calls(&recorder),
            [
                ("update_stream", false),
                ("begin", true),
                (hook, true),
                ("stored", true),
                ("collected", true),
                ("told", true),
                ("end", true),
                ("finish", false),
            ]
        );
    }
    // the child said that it is not anomalous, and our hook that it is
    assert_eq!(stored_as_ordinary(&world), [true, false]);
}

#[test]
fn what_a_sender_judged_stays_when_nothing_judges_here() {
    let (world, dimension) = world(Algorithm::Absolute);
    // a sender without machine learning, or one whose values are anomalous
    let sent = [SnFlags::NONE, SnFlags::NOT_ANOMALOUS];
    for (second, flags) in (START..).zip(sent) {
        let begin = world
            .chart
            .begin_points(at(second), 1, second, second, Anomalies::Here);
        let mut points = begin.unwrap();
        points.store(&dimension, 1.into(), 1.0, flags).unwrap();
        points.finish();
    }
    assert_eq!(stored_as_ordinary(&world), [false, true]);
}

#[test]
fn replicated_points_do_not_go_to_a_parent() {
    let (world, dimension, recorder) = recorded();
    world
        .chart
        .set_flags(ChartFlags::OBSOLETE | ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS);
    let mut replication = world.chart.begin_replication(at(START)).unwrap();
    for end in START - 5..START {
        replication.point(end - 1, end, Some(START)).unwrap();
        replication
            .store(&dimension, 1.0, SnFlags::DEFAULT)
            .unwrap();
    }
    replication.finish_and_go_live(1, 1);
    assert_eq!(calls(&recorder), [("chart_replicated", false)]);
    assert_eq!(world.stored(0, 0).len(), 5);
    assert!(world.chart.flags().contains(ChartFlags::OBSOLETE));
    assert_eq!(world.chart.last_arrival(), 99);
    let flags = world.chart.flags();
    assert!(!world.chart.is_replicating() && !flags.contains(ChartFlags::SYNC_CLOCK));
}

/// A point of the past can start the chart again, when the clock was set back. It is no sample of now all the same.
#[test]
fn replication_tells_nobody_that_the_chart_is_collected() {
    let (world, dimension, recorder) = recorded();
    sample(&world.chart, &dimension, START + 3600, 1);
    sample(&world.chart, &dimension, START + 3601, 2);
    assert!(calls(&recorder).contains(&("told", true)));
    let mut replication = world.chart.begin_replication(at(START)).unwrap();
    replication.point(START - 1, START, Some(START)).unwrap();
    replication
        .store(&dimension, 1.0, SnFlags::DEFAULT)
        .unwrap();
    replication.finish();
    assert_eq!(world.chart.shared.clock_told.load(Ordering::Relaxed), 100);
    let calls = calls(&recorder);
    assert!(calls.contains(&("begin", true)), "it did not start again");
    assert!(!calls.contains(&("told", true)));
}

#[test]
fn a_dropped_update_leaves_no_trace() {
    let (world, dimension) = world(Algorithm::Incremental);
    sample(&world.chart, &dimension, START, 100);
    sample(&world.chart, &dimension, START + 1, 100);
    world.log.lock().clear();
    let mut update = world.chart.begin_update(at(START + 2)).unwrap();
    update.set(&dimension, 5_000).unwrap();
    drop(update);
    sample(&world.chart, &dimension, START + 2, 110);
    assert_eq!(world.stored(0, 0), [(START + 2, 10.0)]);
}

#[test]
fn an_update_that_is_not_newer_is_ignored() {
    let (world, dimension) = world(Algorithm::Absolute);
    sample(&world.chart, &dimension, START, 1);
    sample(&world.chart, &dimension, START + 1, 2);
    world.log.lock().clear();
    let mut update = world.chart.begin_update(at(START + 1)).unwrap();
    update.set(&dimension, 9).unwrap();
    assert!(!update.finish(Timing::Now));
    assert_eq!(world.stored(0, 0), []);
    sample(&world.chart, &dimension, START + 2, 3);
    assert_eq!(world.stored(0, 0), [(START + 2, 3.0)]);
}

#[test]
fn counters_start_again_when_the_clock_stepped_back() {
    let (world, dimension) = world(Algorithm::Incremental);
    for step in 0..3 {
        sample(&world.chart, &dimension, START + step, step);
    }
    let mut update = world.chart.begin_update(at(START - 10)).unwrap();
    update.set(&dimension, 3).unwrap();
    assert!(!update.finish(Timing::Now));
    world.log.lock().clear();
    // one hour of increase would show as a peak
    sample(&world.chart, &dimension, START + 3, 3_600_000);
    sample(&world.chart, &dimension, START + 4, 3_600_007);
    let stored = world.stored(0, 0);
    assert!(is_gap(&stored[0]));
    assert_eq!(stored[1], (START + 4, 7.0));
}

#[test]
fn a_measured_time_does_not_hide_that_the_clock_stepped_back() {
    // seconds that the clock steps back, and a collector that did not measure
    // no more than a minute: beyond that the chart starts again at the clock
    for (step, elapsed) in [(60, SECOND), (2, SECOND), (60, 0)] {
        let (world, dimension) = world(Algorithm::Incremental);
        let send = |second: Seconds, value: i64, trusted| {
            let mut update = world.chart.begin_update(at(second)).unwrap();
            update.set(&dimension, value).unwrap();
            update.finish(Timing::After {
                elapsed,
                trusted,
                at: None,
            })
        };
        // it collects 7 each second
        for n in 0..5 {
            assert!(send(START + n, n * 7, false));
        }
        for n in 5..5 + step {
            assert!(!send(START + n - step, n * 7, false), "{step} {n}");
        }
        for n in 5 + step..15 + step {
            send(START + n - step, n * 7, false);
        }
        let stored = world.stored(0, 0);
        let values: Vec<_> = stored.iter().filter(|p| !is_gap(p)).collect();
        assert!(
            values.len() > 8 && values.iter().all(|p| p.1 == 7.0),
            "{stored:?}"
        );
        assert!(stored.iter().any(is_gap));
    }

    let (world, dimension) = world(Algorithm::Incremental);
    let send = |wall, value: i64, elapsed, trusted| {
        let now = Now {
            wall,
            since_boot: 1,
        };
        let mut update = world.chart.begin_update(now).unwrap();
        update.set(&dimension, value).unwrap();
        let at = None;
        update.finish(Timing::After {
            elapsed,
            trusted,
            at,
        })
    };
    // the chart is ahead by its alignment when a late collector catches up: nothing is lost
    let start = microseconds(START);
    assert!(send(start + 100_000, 0, 0, false));
    assert!(send(start + 1_900_000, 18, 1_800_000, false));
    assert!(send(start + 2_000_000, 20, 100_000, false));
    assert!(send(start + 3_000_000, 30, SECOND, false));
    // and a time that is trusted needs no clock
    assert!(send(start - 50 * SECOND, 40, SECOND, true));
    assert!(!world.stored(0, 0).iter().skip(1).any(is_gap));
}

#[test]
fn a_counter_that_goes_back_was_reset_or_has_32_bits() {
    let run = |ignore_resets, before: i64, after: i64| {
        let mut world = World::new(Shape::default(), Arc::new(()));
        let dimension = world.add(DimensionSpec {
            ignore_resets,
            ..spec(Algorithm::Incremental)
        });
        for (step, value) in [before - 10, before, after].into_iter().enumerate() {
            sample(&world.chart, &dimension, START + step as Seconds, value);
        }
        let log = world.log.lock();
        let Some((_, _, Event::Stored(sample))) = log.last() else {
            panic!("nothing stored");
        };
        (sample.sum, sample.flags.contains(SnFlags::RESET))
    };
    let max32 = i64::from(u32::MAX);
    assert_eq!(run(false, 1000, 5), (0.0, true));
    assert_eq!(run(false, max32, 9), (10.0, true));
    // the option is only about the flag
    assert_eq!(run(true, max32, 9), (10.0, false));
}

#[test]
fn a_missed_reading_is_a_gap() {
    let (world, dimension) = world(Algorithm::Absolute);
    sample(&world.chart, &dimension, START, 1.0);
    sample(&world.chart, &dimension, START + 1, 1.0);
    sample(&world.chart, &dimension, START + 2, f64::NAN);
    sample(&world.chart, &dimension, START + 3, f64::INFINITY);
    sample(&world.chart, &dimension, START + 4, 1.0);
    let stored = world.stored(0, 0);
    let gaps: Vec<_> = stored.iter().map(is_gap).collect();
    assert_eq!(gaps, [false, true, true, false]);
}

#[test]
fn a_value_set_twice_counts_once() {
    let (world, dimension) = world(Algorithm::Incremental);
    let mut update = world.chart.begin_update(at(START)).unwrap();
    update.set(&dimension, 1).unwrap();
    update.set(&dimension, 1_000_000).unwrap();
    update.finish(Timing::Now);
    assert_eq!(world.chart.lock_collection().dimensions()[0].counter, 1);
    sample(&world.chart, &dimension, START + 1, 1_000_003);
    assert_eq!(world.stored(0, 0), [(START + 1, 3.0)]);
}

#[test]
fn what_is_gone_is_refused() {
    let (mut world, dimension) = world(Algorithm::Absolute);
    let second = world.add(spec(Algorithm::Absolute));
    assert!(world.chart.remove_dimension(&dimension));
    let mut update = world.chart.begin_update(at(START)).unwrap();
    assert_eq!(update.set(&dimension, 1), Err(UnknownDimension));
    assert_eq!(update.set(&second, 1), Ok(()));
    update.finish(Timing::Now);

    let refusals = |chart: &Arc<Chart>| {
        let points = chart.begin_points(at(START), 1, START, START, Anomalies::Here);
        [
            chart.begin_update(at(START)).err(),
            points.err(),
            chart.begin_replication(at(START)).err(),
        ]
    };
    sample(&world.chart, &second, START + 1, 1);
    world.chart.end_collection();
    assert_eq!(refusals(&world.chart), [Some(Refused::Ended); 3]);
    assert_eq!(world.chart.backfill(START), 0);
    assert!(world.chart.remove());
    assert_eq!(refusals(&world.chart), [Some(Refused::Removed); 3]);
}

#[test]
fn collectors_start_again_for_a_dimension_that_was_obsolete() {
    let (world, dimension) = world(Algorithm::Absolute);
    sample(&world.chart, &dimension, START, 1);
    sample(&world.chart, &dimension, START + 1, 1);
    let had_retention =
        world.chart.lock_collection().dimensions[0].finish_collectors(nd_base::DbMode::DbEngine);
    assert!(had_retention);
    dimension.set_flags(DimensionFlags::OBSOLETE);
    world.log.lock().clear();
    sample(&world.chart, &dimension, START + 2, 1);
    assert_eq!(world.stored(0, 0), [(START + 2, 1.0)]);
}

#[test]
fn backfill_gives_the_higher_tier_what_it_lacks() {
    let mut world = World::new(
        Shape {
            backfill: crate::Backfill::Full,
            groupings: vec![1, 10],
            ..Shape::default()
        },
        Arc::new(()),
    );
    world.add(spec(Algorithm::Absolute));
    let first = START - START % 10;
    world
        .points(0, 0)
        .lock()
        .extend((1..=25).map(|n| nd_base::StoragePoint {
            min: 2.0,
            max: 2.0,
            sum: 2.0,
            start_time: first + n - 1,
            end_time: first + n,
            count: 1,
            flags: SnFlags::DEFAULT,
            ..nd_base::StoragePoint::UNSET
        }));
    assert_eq!(world.chart.backfill(first + 25), 1);
    let stored = world.stored(0, 1);
    assert_eq!(stored, [(first + 10, 20.0), (first + 20, 20.0)]);
    assert_eq!(world.chart.backfill(first + 25), 0);
}

#[test]
fn nothing_from_a_child_makes_it_panic() {
    let times = [
        i64::MIN,
        -1,
        0,
        1,
        START,
        i64::MAX / 1_000_000,
        i64::MAX / 1_000_000 + 1,
        i64::MAX,
    ];
    let values = [0.0, -0.0, f64::MAX, f64::MIN, f64::NAN, f64::INFINITY];
    let integers = [i64::MIN, -1, 0, i64::MAX];
    let mut world = World::new(
        Shape {
            groupings: vec![1, 60, 3600],
            ..Shape::default()
        },
        Arc::new(()),
    );
    for algorithm in [
        Algorithm::Absolute,
        Algorithm::Incremental,
        Algorithm::PercentOfAbsoluteRow,
        Algorithm::PercentOfIncrementalRow,
    ] {
        for float in [false, true] {
            world.add(DimensionSpec {
                multiplier: i32::MIN,
                divisor: -1,
                float,
                ..spec(algorithm)
            });
        }
    }
    let chart = world.chart.clone();
    for (n, &time) in times.iter().cycle().take(400).enumerate() {
        let other = times[(n * 5 + n / 8) % times.len()];
        let every = [0, 1, 7, u32::MAX, i32::MAX as u32][n % 5];
        let value = values[n % values.len()];
        let integer = integers[n / 3 % integers.len()];
        if let Ok(mut points) = chart.begin_points(at(START), every, time, other, Anomalies::Child)
        {
            for dimension in &world.dimensions {
                let stored = points.store(dimension, integer.into(), value, SnFlags(u32::MAX));
                stored.unwrap();
            }
            points.finish();
        }
        let mut update = chart.begin_update(at(START + n as Seconds)).unwrap();
        for (k, dimension) in world.dimensions.iter().enumerate() {
            let value: Collected = if k % 2 == 0 {
                integer.into()
            } else {
                value.into()
            };
            update.set(dimension, value).unwrap();
        }
        let elapsed = other.cast_unsigned();
        update.finish(match n % 3 {
            0 => Timing::Now,
            1 => Timing::At(time.cast_unsigned()),
            _ => Timing::After {
                elapsed,
                trusted: n % 2 == 0,
                at: (n % 4 == 0).then_some(time.cast_unsigned()),
            },
        });
        let mut replication = chart.begin_replication(at(START)).unwrap();
        for child_now in [None, Some(other), Some(i64::MAX)] {
            let _ = replication.point(other, time, child_now);
            for dimension in &world.dimensions {
                replication.store(dimension, value, SnFlags::NONE).unwrap();
                let state = ReplicatedState {
                    last_collected_time: elapsed,
                    last_collected: integer.into(),
                    last_calculated: value,
                    last_stored: value,
                };
                replication.restore_dimension(dimension, state).unwrap();
            }
            replication.restore_chart(elapsed, time.cast_unsigned());
        }
        replication.finish_and_go_live(other, time);
    }
}

#[test]
fn a_new_type_goes_on_from_the_same_value_and_a_new_algorithm_starts_again() {
    let (world, dimension) = world(Algorithm::Incremental);
    let id = dimension.id.to_string();
    let define = |algorithm, float| {
        let again = DimensionSpec {
            id: &id,
            float,
            ..spec(algorithm)
        };
        world.chart.define_dimension(&again, START).unwrap();
    };
    sample(&world.chart, &dimension, START, 1000);
    sample(&world.chart, &dimension, START + 1, 1010);
    define(Algorithm::Incremental, true);
    sample(&world.chart, &dimension, START + 2, 1012.5);
    define(Algorithm::Incremental, false);
    sample(&world.chart, &dimension, START + 3, 1020);
    assert_eq!(
        world.stored(0, 0),
        [(START + 1, 10.0), (START + 2, 2.5), (START + 3, 8.0)]
    );
    define(Algorithm::Absolute, false);
    sample(&world.chart, &dimension, START + 4, 7);
    sample(&world.chart, &dimension, START + 5, 7);
    define(Algorithm::Incremental, false);
    sample(&world.chart, &dimension, START + 6, 7000);
    sample(&world.chart, &dimension, START + 7, 7001);
    let stored = world.stored(0, 0);
    let gaps: Vec<_> = stored.iter().map(is_gap).collect();
    assert_eq!(gaps, [true, false, true, false]);
    assert_eq!((stored[1].1, stored[3].1), (7.0, 1.0));
}

/// The storage keeps counters in pages of their own, and goes by this.
#[test]
fn samples_say_whether_they_are_of_a_counter_also_after_a_new_algorithm() {
    let (world, dimension) = world(Algorithm::Absolute);
    for (n, algorithm) in [
        Algorithm::Absolute,
        Algorithm::Incremental,
        Algorithm::Absolute,
    ]
    .into_iter()
    .enumerate()
    {
        let again = DimensionSpec {
            id: &dimension.id,
            ..spec(algorithm)
        };
        world.chart.define_dimension(&again, START).unwrap();
        let start = START + 10 * n as Seconds;
        for second in start..start + 3 {
            sample(&world.chart, &dimension, second, second);
        }
        let log = std::mem::take(&mut *world.log.lock());
        let mut samples = 0;
        for (_, _, event) in log {
            if let Event::Stored(sample) = event {
                let is_counter = sample.flags.contains(SnFlags::COUNTER_SOURCE);
                assert_eq!(is_counter, algorithm == Algorithm::Incremental);
                assert_ne!(is_counter, sample.flags.contains(SnFlags::ORDINARY_SOURCE));
                samples += 1;
            }
        }
        assert!(samples >= 2, "{samples}");
    }
}

#[test]
fn stored_points_are_counted_for_each_tier() {
    let shape = Shape {
        groupings: vec![1, 5],
        ..Shape::default()
    };
    let mut world = World::new(shape, Arc::new(()));
    let dimension = world.add(spec(Algorithm::Absolute));
    for step in 0..40 {
        sample(&world.chart, &dimension, START + step, step);
    }
    let mut stored = [0; nd_base::STORAGE_TIERS];
    for (_, tier, event) in &*world.log.lock() {
        stored[*tier] += u64::from(matches!(event, Event::Stored(_)));
    }
    assert!(stored[0] == 39 && stored[1] > 5, "{stored:?}");
    assert_eq!(world.hosts.stored_points(), stored);
}

#[test]
fn the_host_knows_its_shortest_interval() {
    let shape = Shape {
        update_every: 10,
        ..Shape::default()
    };
    let world = World::new(shape, Arc::new(()));
    let host = world.hosts.localhost().unwrap();
    assert_eq!(host.shortest_interval(), Some(10));
    world.chart.set_update_every(0);
    world.chart.set_update_every(20);
    assert_eq!(host.shortest_interval(), Some(10));
    world.chart.set_obsolete(1);
    world.chart.set_update_every(2);
    assert_eq!(host.shortest_interval(), Some(10));
    // the point revives the chart
    let points = world
        .chart
        .begin_points(at(START), 5, START, START, Anomalies::Here);
    points.unwrap().finish();
    assert_eq!(host.shortest_interval(), Some(5));
}
