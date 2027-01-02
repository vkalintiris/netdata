// SPDX-License-Identifier: GPL-3.0-or-later
//! What collection allocates, and measurements of its speed and memory. All unit tests of the crate run with the allocator
//! that counts here.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::Arc,
};

use nd_base::{Algorithm, Seconds};

use super::{
    START, at,
    world::{Shape, World, spec},
};
use crate::{DimensionSpec, collect::Timing};

/// Counts for each thread.
struct Counting;
thread_local!(static ALLOCATIONS: Cell<u64> = const { Cell::new(0) });
thread_local!(static BYTES: Cell<usize> = const { Cell::new(0) });
// SAFETY: it only counts, and leaves the work to the allocator of the system.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        BYTES.set(BYTES.get().wrapping_add(layout.size()));
        // SAFETY: the caller keeps the contract of this function, which is the same.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        BYTES.set(BYTES.get().wrapping_sub(layout.size()));
        // SAFETY: as above
        unsafe { System.dealloc(pointer, layout) }
    }
}
#[global_allocator]
static COUNTING: Counting = Counting;

/// Charts of one host with three tiers and an engine that does nothing, each fed by its own thread. Returns samples per
/// second of all together.
fn run_without_allocating(
    algorithm: Algorithm,
    threads: usize,
    dimensions: usize,
    rounds: Seconds,
) -> f64 {
    let shape = Shape {
        groupings: vec![1, 60, 3600],
        ..Shape::default()
    };
    let world = World::with_engine(shape, Arc::new(()), false);
    let host = world.hosts.localhost().unwrap();
    let ready = std::sync::Barrier::new(threads + 1);
    let feed = |thread: usize| {
        let id = thread.to_string();
        let define = crate::ChartSpec {
            type_id: "t",
            id: &id,
            ..Default::default()
        };
        let chart = host.define_chart(&define, 1).unwrap();
        let dimensions: Vec<_> = (0..dimensions)
            .map(|n| {
                let id = n.to_string();
                let define = DimensionSpec {
                    id: &id,
                    ..spec(algorithm)
                };
                chart.define_dimension(&define, 1).unwrap()
            })
            .collect();
        let round = |n: Seconds| {
            let mut update = chart.begin_update(at(START + n)).unwrap();
            for (k, dimension) in dimensions.iter().enumerate() {
                update.set(dimension, n * 3 + k as i64).unwrap();
            }
            assert!(update.finish(Timing::Now));
        };
        (0..100).for_each(round);
        ready.wait();
        let before = ALLOCATIONS.get();
        (100..100 + rounds).for_each(round);
        assert_eq!(ALLOCATIONS.get(), before);
        ready.wait();
    };
    std::thread::scope(|scope| {
        for thread in 0..threads {
            scope.spawn(move || feed(thread));
        }
        ready.wait();
        let start = std::time::Instant::now();
        ready.wait();
        (rounds as usize * dimensions * threads) as f64 / start.elapsed().as_secs_f64()
    })
}

#[test]
fn samples_do_not_allocate() {
    run_without_allocating(Algorithm::Incremental, 1, 1000, 200);
}

#[test]
#[ignore = "a measurement: run it in release"]
fn samples_per_second() {
    let millions = |algorithm, threads, dimensions, rounds| {
        run_without_allocating(algorithm, threads, dimensions, rounds) / 1e6
    };
    for algorithm in [
        Algorithm::Absolute,
        Algorithm::Incremental,
        Algorithm::PercentOfAbsoluteRow,
        Algorithm::PercentOfIncrementalRow,
    ] {
        let rate = millions(algorithm, 1, 1000, 20_000);
        println!("{algorithm:?}: {rate:.1} million samples per second");
    }
    for dimensions in [1000, 10, 1] {
        for threads in [1, 4, 8] {
            let rounds = 10_000_000 / dimensions as Seconds;
            let rate = millions(Algorithm::Incremental, threads, dimensions, rounds);
            println!(
                "{threads} threads, charts of {dimensions}: {rate:.1} million samples per second"
            );
        }
    }
}

#[test]
#[ignore = "a measurement"]
fn memory_of_a_chart() {
    for groupings in [vec![1], vec![1, 60, 3600]] {
        let tiers = groupings.len();
        let shape = Shape {
            groupings,
            ..Shape::default()
        };
        let world = World::with_engine(shape, Arc::new(()), false);
        let host = world.hosts.localhost().unwrap();
        const CHARTS: usize = 1000;
        let ids: Vec<_> = (0..CHARTS).map(|n| n.to_string()).collect();
        let define = |dimensions: usize| {
            let before = BYTES.get();
            for id in &ids {
                let define = crate::ChartSpec {
                    type_id: if dimensions == 1 { "one" } else { "more" },
                    id,
                    title: "A title that all charts share",
                    context: "shared.context",
                    ..Default::default()
                };
                let chart = host.define_chart(&define, 1).unwrap();
                for n in ids.iter().take(dimensions) {
                    let define = DimensionSpec {
                        id: n,
                        ..spec(Algorithm::Absolute)
                    };
                    chart.define_dimension(&define, 1).unwrap();
                }
            }
            (BYTES.get() - before) / CHARTS
        };
        let one = define(1);
        let more = define(65);
        println!(
            "{tiers} tiers: a chart with one dimension {one} bytes, one more dimension {} bytes",
            (more - one) / 64
        );
    }
}
