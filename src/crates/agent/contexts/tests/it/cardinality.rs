// SPDX-License-Identifier: GPL-3.0-or-later
//! The protection against too many dead instances.

use crate::support::*;
use nd_contexts::*;
use std::sync::Arc;

use nd_storage::Retention;
use uuid::Uuid;

use crate::run::{HOST, Run, T};

#[test]
fn a_context_keeps_only_a_part_of_many_dead_instances() {
    let world = Arc::new(World::default());
    let settings = Settings {
        cardinality_limit: Some(CardinalityLimit {
            keep_instances: 10,
            min_ephemerality: 50,
        }),
        ..Settings::default()
    };
    let mut run = Run::with(&world, T, settings);
    let live: Vec<_> = (0..5)
        .map(|n| run.start(&format!("l.{n}"), "cx.a", &["one"]))
        .collect();
    let live: Vec<_> = live.iter().collect();
    for n in 0..35 {
        let dead = run.start(&format!("d.{n}"), "cx.a", &["one"]);
        dead.collect(&world, T + 1);
        dead.remove(&run.host);
        let retention = Retention {
            first: T - 1000,
            last: T - 500,
        };
        let stored = Stored {
            retention,
            in_tier0: false,
        };
        world.set(dead.dimensions[0].uuid, Some(stored));
    }
    run.seconds(10, &live);
    assert_eq!(run.metrics("cx.a").len(), 40, "nothing was rotated yet");
    run.all.rotated(None);
    run.seconds(130, &live);
    // As `rrdcontext_post_process_updates()`: 50% of 40 instances are more than 10, so 20 stay, and the first ones go.
    let left = run.metrics("cx.a");
    assert_eq!(left.len(), 25);
    assert!(left[5].starts_with("d.15/"), "{left:?}");
    assert_eq!(world.samples.lock().unwrap().len(), 25);
}

/// The case of C's test: a metric without any data says nothing of where the samples of its instance are.
#[test]
fn a_metric_without_data_does_not_get_an_instance_cleared() {
    let world = Arc::new(World::default());
    let settings = Settings {
        cardinality_limit: Some(CardinalityLimit {
            keep_instances: 1000,
            min_ephemerality: 50,
        }),
        ..Settings::default()
    };
    let mut run = Run::with(&world, T, settings);
    let retention = Retention {
        first: T - 1000,
        last: T - 500,
    };
    let mut uuids = Vec::new();
    // more than the limit, in C's numbers
    for n in 0..1102 {
        let mut dead = run.start(&format!("d.{n}"), "cx.a", &["stored"]);
        // the first two, which are looked at first
        if n < 2 {
            dead.add("empty", Uuid::new_v4(), false);
        }
        dead.collect(&world, T + 1);
        dead.remove(&run.host);
        let stored = Stored {
            retention,
            in_tier0: n == 0,
        };
        world.set(dead.dimensions[0].uuid, Some(stored));
        if n < 2 {
            world.set(dead.dimensions[1].uuid, None);
        }
        uuids.push(dead.dimensions[0].uuid);
    }
    run.seconds(10, &[]);
    run.all.rotated(None);
    run.seconds(130, &[]);
    // 1101 have samples in higher tiers only: the first 101 of those go, not the one before them
    let samples = world.samples.lock().unwrap();
    assert!(samples.contains_key(&uuids[0]) && !samples.contains_key(&uuids[1]));
    drop(samples);
    assert_eq!(run.metrics("cx.a").len(), 1001);
}

/// These looks are no rotations, which would let the protection against cardinality begin.
#[test]
fn looking_at_memory_is_no_rotation() {
    let world = Arc::new(World::default());
    let settings = Settings {
        cardinality_limit: Some(CardinalityLimit {
            keep_instances: 1,
            min_ephemerality: 1,
        }),
        ..Settings::default()
    };
    let all = catalogue(&world, settings, T);
    let host = all.add_host(HOST, identity("box"), false);
    let mut run = Run {
        world: world.clone(),
        all,
        host,
        now: T,
        cloud: Cloud::Unclaimed,
    };
    for n in 0..5 {
        let dead = run.start(&format!("d.{n}"), "cx.a", &["one"]);
        dead.collect(&world, T);
        dead.remove(&run.host);
        let retention = Retention { first: T, last: T };
        let stored = Stored {
            retention,
            in_tier0: false,
        };
        world.set(dead.dimensions[0].uuid, Some(stored));
    }
    run.seconds(400, &[]);
    assert_eq!(run.metrics("cx.a").len(), 5);
    run.all.rotated(None);
    run.seconds(130, &[]);
    assert_eq!(run.metrics("cx.a").len(), 1);
}
