// SPDX-License-Identifier: GPL-3.0-or-later
//! A clock that was set back.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use nd_base::{Algorithm, DbMode, Seconds, SnFlags};
use nd_memdb::{MemTier, MemoryMode};
use nd_storage::{Priority, Tier};

use super::{
    START, at, is_gap,
    world::{Shape, World, spec},
};
use crate::{
    collect::{Anomalies, Now, Timing},
    testing::{LOCAL, host_spec, settings},
    *,
};

const HOUR: Seconds = 3600;

/// One value, when our clock and the collector say these seconds. False when the chart waits.
fn send(world: &World, dimension: &Dimension, wall: Seconds, value: i64, timing: Timing) -> bool {
    let mut update = world.chart.begin_update(at(wall)).unwrap();
    update.set(dimension, value).unwrap();
    update.finish(timing)
}

fn of_type(algorithm: Algorithm, groupings: &[u32]) -> (World, Arc<Dimension>) {
    let shape = Shape {
        groupings: groupings.to_vec(),
        ..Shape::default()
    };
    let mut world = World::new(shape, Arc::new(()));
    let dimension = world.add(spec(algorithm));
    (world, dimension)
}

fn told(world: &World) -> i64 {
    world.chart.shared.clock_told.load(Ordering::Relaxed)
}

fn after(elapsed: u64, trusted: bool, at: Option<Seconds>) -> Timing {
    Timing::After {
        elapsed,
        trusted,
        at: at.map(|second| second as u64 * 1_000_000),
    }
}

#[test]
fn up_to_a_minute_the_chart_waits_and_beyond_it_starts_again() {
    for timing in [
        Timing::Now,
        after(1_000_000, false, None),
        after(0, false, None),
    ] {
        for (back, waits) in [(2, true), (60, true), (61, false), (HOUR, false)] {
            let (world, dimension) = of_type(Algorithm::Incremental, &[1]);
            for n in 0..5 {
                send(&world, &dimension, START + n, n * 7, timing);
            }
            world.log.lock().clear();
            // the last point is at START + 4
            let now = START + 4 - back;
            let answers: Vec<_> = (0..3)
                .map(|n| send(&world, &dimension, now + n, 3_600_000 + n * 7, timing))
                .collect();
            let stored = world.stored(0, 0);
            if waits {
                assert!(!answers[0], "{back} {timing:?}");
                assert_eq!(told(&world), 0);
            } else {
                assert_eq!(answers, [true; 3], "{back} {timing:?}");
                assert_eq!(told(&world), 100);
                // as a new chart: nothing of the first one, and no rate counts what grew meanwhile
                assert!(stored.iter().all(|p| is_gap(p) || p.1 <= 7.0), "{stored:?}");
                assert!(stored.iter().any(|p| *p == (now + 2, 7.0)), "{stored:?}");
                assert!(stored.iter().all(|p| p.0 >= now && p.0 <= now + 2));
            }
        }
    }
}

#[test]
fn a_collector_whose_own_time_goes_back_is_not_a_set_clock() {
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    let stamp = |second: Seconds| Timing::At(second as u64 * 1_000_000);
    for n in 0..5 {
        assert!(send(&world, &dimension, START + n, 1, stamp(START + n)));
    }
    // its time goes back an hour, ours goes on
    assert!(!send(&world, &dimension, START + 5, 2, stamp(START - HOUR)));
    assert_eq!(told(&world), 0);

    // It was an hour ahead, and is right now.
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    for n in 0..5 {
        assert!(send(
            &world,
            &dimension,
            START + n,
            1,
            stamp(START + HOUR + n)
        ));
    }
    world.log.lock().clear();
    for n in 5..8 {
        assert!(send(&world, &dimension, START + n, 2, stamp(START + n)));
    }
    assert_eq!(
        world.stored(0, 0),
        [(START + 6, 2.0), (START + 7, 2.0)],
        "the first one begins the chart"
    );
}

#[test]
fn a_trusted_time_is_compared_only_to_find_a_set_clock() {
    let second = 1_000_000;
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    for n in 0..5 {
        let timing = after(second, true, Some(START + n));
        assert!(send(&world, &dimension, START + n, 1, timing));
    }
    // our clock was ahead and is right now, as that of the child
    world.log.lock().clear();
    for n in 0..3 {
        let timing = after(second, true, Some(START - HOUR + n));
        assert!(send(&world, &dimension, START - HOUR + n, 2, timing));
    }
    assert_eq!(world.stored(0, 0)[0], (START - HOUR + 1, 2.0));

    // A child that stays ahead of us is not restarted each time.
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    for n in 0..5 {
        let timing = after(second, true, Some(START + HOUR + n));
        assert!(send(&world, &dimension, START + n, 1, timing));
    }
    assert_eq!(told(&world), 0);
    // the second update only takes the clock of the chart, as ever
    assert_eq!(world.stored(0, 0).len(), 3);
}

#[test]
fn a_time_at_the_first_point_that_stays_ahead_does_not_restart_each_time() {
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    for n in 0..5 {
        let timing = after(1_000_000, false, Some(START + HOUR + n));
        send(&world, &dimension, START + n, 1, timing);
    }
    assert_eq!(told(&world), 0);
}

/// The points of a tier: end, sum and number of values.
fn tier(world: &World, tier: usize) -> Vec<(Seconds, f64, u32)> {
    let points = world.points(0, tier);
    let points = points.lock();
    points
        .iter()
        .map(|p| (p.end_time, p.sum, p.count))
        .collect()
}

fn point(world: &World, dimension: &Dimension, wall: Seconds, end: Seconds, value: f64) {
    let mut points = world
        .chart
        .begin_points(at(wall), 1, end, end, Anomalies::Here)
        .unwrap();
    points
        .store(dimension, (value as i64).into(), value, SnFlags::DEFAULT)
        .unwrap();
    points.finish();
}

fn replicated(world: &World, dimension: &Dimension, wall: Seconds, end: Seconds, value: f64) {
    let mut replication = world.chart.begin_replication(at(wall)).unwrap();
    replication.point(end - 1, end, Some(end)).unwrap();
    replication
        .store(dimension, value, SnFlags::DEFAULT)
        .unwrap();
    replication.finish();
}

#[test]
fn higher_tiers_go_on_after_a_child_was_ahead() {
    let day = 24 * HOUR;
    let start = START - START % 10;
    for send in [point, replicated] {
        let (world, dimension) = of_type(Algorithm::Absolute, &[1, 10]);
        for n in 1..=15 {
            send(&world, &dimension, start + n, start + day + n, 1.0);
        }
        for n in 16..=45 {
            send(&world, &dimension, start + n, start + n, 2.0);
        }
        assert_eq!(tier(&world, 0).len(), 45);
        // the window that was being made keeps its time and what it had; none mixes the two times
        assert_eq!(
            tier(&world, 1),
            [
                (start + day + 10, 10.0, 10),
                (start + day + 20, 5.0, 5),
                (start + 20, 10.0, 5),
                (start + 30, 20.0, 10),
                (start + 40, 20.0, 10),
            ]
        );
        assert_eq!(told(&world), 100);
    }
}

#[test]
fn one_line_for_a_step_and_one_for_the_next() {
    let (world, first) = of_type(Algorithm::Absolute, &[1]);
    let other = world
        .chart
        .host
        .upgrade()
        .unwrap()
        .define_chart(
            &ChartSpec {
                type_id: "test",
                id: "other",
                update_every: 1,
                ..ChartSpec::default()
            },
            1,
        )
        .unwrap();
    let dimension = other
        .define_dimension(
            &DimensionSpec {
                id: "d",
                ..DimensionSpec::default()
            },
            1,
        )
        .unwrap();
    let both = |wall: Seconds, boot: Seconds| {
        for (chart, dimension) in [(&world.chart, &first), (&other, &dimension)] {
            let now = Now {
                since_boot: boot,
                ..at(wall)
            };
            let mut update = chart.begin_update(now).unwrap();
            update.set(dimension, 1).unwrap();
            update.finish(Timing::Now);
        }
    };
    both(START, 100);
    both(START + 1, 101);
    both(START - HOUR, 102);
    assert_eq!(told(&world), 102);
    both(START - HOUR + 1, 103);
    // the same charts, a second step
    both(START - 2 * HOUR, 110);
    assert_eq!(told(&world), 110);
}

#[test]
fn set_back_and_forward_again() {
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    for n in 0..5 {
        assert!(send(&world, &dimension, START + n, 1, Timing::Now));
    }
    for n in 0..5 {
        assert!(send(&world, &dimension, START - HOUR + n, 2, Timing::Now));
    }
    world.log.lock().clear();
    for n in 10..15 {
        assert!(send(&world, &dimension, START + n, 3, Timing::Now));
    }
    let stored = world.stored(0, 0);
    let last: Vec<_> = stored.iter().filter(|p| !is_gap(p)).collect();
    assert_eq!(last.last(), Some(&&(START + 14, 3.0)));
    assert!(stored.windows(2).all(|p| p[0].0 < p[1].0));
}

fn chart_in_memory() -> (Arc<Hosts>, Arc<Chart>) {
    let hosts = Hosts::new(settings(), Arc::new(()));
    let engine: Arc<dyn Tier> = Arc::new(MemTier::new(MemoryMode::Alloc, 100, 1));
    let host = hosts
        .define_localhost(
            &HostSpec {
                mode: DbMode::Alloc,
                history: 100,
                tiers: [HostTier {
                    engine,
                    grouping: 1,
                }]
                .into(),
                ..host_spec(LOCAL, "here", &[])
            },
            START,
        )
        .unwrap();
    let spec = ChartSpec {
        type_id: "a",
        id: "b",
        update_every: 1,
        ..ChartSpec::default()
    };
    let chart = host.define_chart(&spec, START).unwrap();
    (hosts, chart)
}

/// The ring of the modes ram and alloc takes only what is newer than what it has, so it starts again.
#[test]
fn a_ring_in_memory_shows_what_came_after_the_step() {
    let (_hosts, chart) = chart_in_memory();
    let dimension = DimensionSpec {
        id: "d",
        ..DimensionSpec::default()
    };
    let dimension = chart.define_dimension(&dimension, START).unwrap();
    for wall in (START..START + 10).chain(START - HOUR..START - HOUR + 3) {
        let mut update = chart.begin_update(at(wall)).unwrap();
        update.set(&dimension, 5).unwrap();
        assert!(update.finish(Timing::Now));
    }
    let metric = &dimension.metrics[0];
    let has = metric.retention().unwrap();
    assert_eq!(has.last, START - HOUR + 2);
    let mut points = metric.query(has.first, has.last, Priority::Normal);
    let found = std::iter::from_fn(|| points.next()).filter(|p| !p.sum.is_nan());
    assert_eq!(found.count(), 2);
}

/// What a ring has from before the new time does not stand in the way of new samples.
#[test]
fn a_ring_that_ended_before_the_step_is_kept() {
    let (_hosts, chart) = chart_in_memory();
    let define = |id| {
        let spec = DimensionSpec {
            id,
            ..DimensionSpec::default()
        };
        chart.define_dimension(&spec, START).unwrap()
    };
    let (ahead, ended) = (define("ahead"), define("ended"));
    let point = |dimension: &Dimension, wall: Seconds, end: Seconds| {
        let points = chart.begin_points(at(wall), 1, end, end, Anomalies::Here);
        let mut points = points.unwrap();
        points
            .store(dimension, 1.into(), 1.0, SnFlags::DEFAULT)
            .unwrap();
        points.finish();
    };
    for second in START..START + 10 {
        point(&ended, second, second);
    }
    point(&ahead, START + 10, START + HOUR);
    // the clock of the child is right again
    point(&ahead, START + 11, START + 11);
    point(&ended, START + 12, START + 12);
    let values = |dimension: &Dimension| {
        let metric = &dimension.metrics[0];
        let has = metric.retention().unwrap();
        let mut points = metric.query(has.first, has.last, Priority::Normal);
        std::iter::from_fn(|| points.next())
            .filter(|point| !point.sum.is_nan())
            .map(|point| point.end_time - START)
            .collect::<Vec<_>>()
    };
    assert_eq!(values(&ahead), [11]);
    assert_eq!(values(&ended), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12]);
}

#[test]
fn higher_tiers_go_on_after_our_clock_was_set_back() {
    let start = START - START % 10;
    let (world, dimension) = of_type(Algorithm::Absolute, &[1, 10]);
    for n in 0..16 {
        assert!(send(&world, &dimension, start + HOUR + n, 1, Timing::Now));
    }
    for n in 0..32 {
        assert!(send(&world, &dimension, start + n, 2, Timing::Now));
    }
    let tiers = tier(&world, 1);
    type Points = Vec<(Seconds, f64, u32)>;
    let (before, after): (Points, Points) = tiers.iter().partition(|p| p.0 > start + HOUR - 10);
    // the window of before is stored with what it had, and no point has values of both
    assert_eq!(before.iter().map(|p| p.2).sum::<u32>(), 15);
    assert!(before.iter().all(|p| p.1 == f64::from(p.2)), "{tiers:?}");
    assert!(after.len() >= 2, "{tiers:?}");
    assert!(
        after
            .iter()
            .all(|p| p.0 <= start + 40 && p.1 == 2.0 * f64::from(p.2))
    );
}

/// An engine takes one point with the end of a window, so one that both times are in is not stored before it ends.
#[test]
fn a_window_with_both_times_goes_on() {
    let start = START - START % HOUR;
    let (world, dimension) = of_type(Algorithm::Absolute, &[1, 60, 3600]);
    for n in (1..=1200).chain(600..=3700) {
        point(&world, &dimension, start + n, start + n, 1.0);
    }
    assert_eq!(told(&world), 100);
    assert_eq!(tier(&world, 2), [(start + HOUR, 4201.0, 4201)]);
}

/// A child that was far ahead and is still a little ahead: its chart starts again.
#[test]
fn a_child_that_stays_a_little_ahead_after_it_was_far_ahead() {
    let start = START - START % 10;
    let (world, dimension) = of_type(Algorithm::Absolute, &[1, 10]);
    for n in 1..=15 {
        point(&world, &dimension, start + n, start + HOUR + n, 1.0);
    }
    for n in 16..=45 {
        point(&world, &dimension, start + n, start + 90 + n, 2.0);
    }
    assert_eq!(told(&world), 100);
    assert_eq!(tier(&world, 1).last(), Some(&(start + 130, 20.0, 10)));

    // less than a minute back: it waits
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    point(&world, &dimension, start, start + HOUR, 1.0);
    point(&world, &dimension, start + 1, start + HOUR - 59, 1.0);
    assert_eq!(told(&world), 0);
}

/// What keeps the retention of the metrics learns that it changed, as soon as a dimension has a sample of the new times.
#[test]
fn retention_is_read_again_with_the_first_values_after_the_step() {
    let hooks = Arc::new(Told::default());
    let mut world = World::new(Shape::default(), hooks.clone());
    let gauge = world.add(spec(Algorithm::Absolute));
    let late = world.add(spec(Algorithm::Absolute));
    let never = world.add(spec(Algorithm::Absolute));
    let collect = |wall: Seconds, dimensions: &[&Arc<Dimension>]| {
        let mut update = world.chart.begin_update(at(wall)).unwrap();
        for dimension in dimensions {
            update.set(dimension, 1).unwrap();
        }
        assert!(update.finish(Timing::Now));
        hooks.0.load(Ordering::Relaxed)
    };
    for n in 0..5 {
        assert_eq!(collect(START + HOUR + n, &[&gauge, &late, &never]), 0);
    }
    // the first update stores nothing
    assert_eq!(collect(START, &[&gauge]), 0);
    assert_eq!(collect(START + 1, &[&gauge]), 1);
    assert_eq!(collect(START + 2, &[&gauge]), 1);
    let asked: Vec<_> = (3..8)
        .map(|n| collect(START + n, &[&gauge, &late]))
        .collect();
    assert_eq!(asked.last(), Some(&2), "{asked:?}");
    // an obsolete one is not waited for
    let waits = || {
        let collection = world.chart.lock_collection();
        collection.stored_since_restart.is_some()
    };
    assert!(waits());
    world.chart.set_dimension_obsolete(&never);
    assert_eq!(collect(START + 8, &[&gauge, &late]), 2);
    assert!(!waits());
}

/// The child goes back in steps that are each too small to start again. The chart still knows where its storage ends.
#[test]
fn small_steps_add_up() {
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    point(&world, &dimension, START, START + HOUR, 1.0);
    point(&world, &dimension, START, START + HOUR - 40, 2.0);
    assert_eq!(told(&world), 0);
    point(&world, &dimension, START, START + HOUR - 80, 3.0);
    assert_eq!(told(&world), 100);
    assert_eq!(
        world.stored(0, 0),
        [(START + HOUR, 1.0), (START + HOUR - 80, 3.0)]
    );
}

/// Our clock and that of the child are ahead. The child is corrected first, so what it sends again is refused, and then ours.
#[test]
fn history_is_stored_after_some_of_it_was_refused() {
    let (world, dimension) = of_type(Algorithm::Absolute, &[1]);
    let ahead = START + HOUR;
    point(&world, &dimension, ahead, ahead, 1.0);
    replicated(&world, &dimension, ahead, START, 2.0);
    assert_eq!(world.stored(0, 0), [(ahead, 1.0)]);
    replicated(&world, &dimension, START, START + 1, 3.0);
    assert_eq!(told(&world), 100);
    assert_eq!(world.stored(0, 0), [(START + 1, 3.0)]);
}

/// An interval of a minute starts before the clock when the point of the first update is stored too.
#[test]
fn the_first_point_after_the_step_is_stored() {
    let shape = Shape {
        update_every: 60,
        store_first: true,
        ..Shape::default()
    };
    let mut world = World::new(shape, Arc::new(()));
    let dimension = world.add(spec(Algorithm::Absolute));
    let start = START - START % 60;
    for n in 0..3 {
        let wall = start + HOUR + 60 * n + 30;
        assert!(send(&world, &dimension, wall, 1, Timing::Now));
    }
    world.log.lock().clear();
    for n in 0..3 {
        assert!(send(
            &world,
            &dimension,
            start + 60 * n + 30,
            2,
            Timing::Now
        ));
    }
    let ends: Vec<_> = world.stored(0, 0).iter().map(|point| point.0).collect();
    assert_eq!(ends, [start, start + 60, start + 120]);
}

#[derive(Default)]
struct Told(AtomicUsize);

impl Hooks for Told {
    fn chart_replicated(&self, _: &Arc<Chart>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
