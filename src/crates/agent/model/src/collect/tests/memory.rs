// SPDX-License-Identifier: GPL-3.0-or-later
//! The whole life of a chart over the engine that keeps samples in memory.

use std::sync::Arc;

use nd_base::{Algorithm, DbMode, Seconds};
use nd_memdb::{MemTier, MemoryMode};
use nd_storage::{Priority, Tier};

use super::{START, at, sample};
use crate::{
    collect::{Anomalies, Refused, UnknownDimension},
    testing::{LOCAL, host_spec, settings},
    *,
};

/// What a query returns: the end of each point, and None for a gap.
fn query(dimension: &Dimension) -> Vec<(Seconds, Option<f64>)> {
    let metric = &dimension.metrics[0];
    let Some(has) = metric.retention() else {
        return Vec::new();
    };
    // that is where the first point starts, not a point
    let first = has.first + Seconds::from(metric.update_every());
    let mut points = metric.query(first, has.last, Priority::Normal);
    std::iter::from_fn(|| points.next())
        .map(|point| (point.end_time, (!point.sum.is_nan()).then_some(point.sum)))
        .collect()
}
fn has_points(dimension: &Dimension, wanted: &[(Seconds, Option<f64>)]) {
    assert_eq!(query(dimension), wanted);
}

#[test]
fn what_is_sent_is_what_is_read() {
    let hosts = Hosts::new(settings(), Arc::new(()));
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 100, 1));
    let host = hosts
        .define_localhost(
            &HostSpec {
                mode: DbMode::Alloc,
                history: 100,
                tiers: [HostTier {
                    engine: engine.clone(),
                    grouping: 1,
                }]
                .into(),
                ..host_spec(LOCAL, "here", &[])
            },
            START,
        )
        .unwrap();
    let world = |now| {
        let spec = ChartSpec {
            type_id: "a",
            id: "b",
            update_every: 1,
            ..ChartSpec::default()
        };
        let chart = host.define_chart(&spec, now).unwrap();
        let dimension = |id| {
            let algorithm = if id == "rate" {
                Algorithm::Incremental
            } else {
                Algorithm::Absolute
            };
            let spec = DimensionSpec {
                id,
                algorithm,
                ..DimensionSpec::default()
            };
            chart.define_dimension(&spec, now).unwrap()
        };
        (chart.clone(), dimension("value"), dimension("rate"))
    };
    let send = |chart: &Arc<Chart>, now: Seconds, values: &[(&Dimension, i64)]| {
        let mut update = chart.begin_update(at(now)).unwrap();
        for (dimension, value) in values {
            update.set(dimension, *value).unwrap();
        }
        assert!(update.finish(collect::Timing::Now));
    };

    // Samples, a missed one, and a hole that is too long to fill.
    let (chart, value, rate) = world(START);
    send(&chart, START, &[(&value, 1), (&rate, 100)]);
    send(&chart, START + 1, &[(&value, 1), (&rate, 110)]);
    send(&chart, START + 2, &[(&rate, 130)]);
    send(&chart, START + 3, &[(&value, 1), (&rate, 160)]);
    send(&chart, START + 6, &[(&value, 1), (&rate, 160)]);
    has_points(
        &value,
        &[
            (START + 1, Some(1.0)),
            (START + 2, None),
            (START + 3, Some(1.0)),
            (START + 4, None),
            (START + 5, None),
            (START + 6, Some(1.0)),
        ],
    );
    let rates: Vec<_> = query(&rate)
        .into_iter()
        .map(|(end, rate)| (end - START, rate.map(f64::round)))
        .collect();
    assert_eq!(
        rates[..3],
        [(1, Some(10.0)), (2, Some(20.0)), (3, Some(30.0))]
    );

    // This engine forgets what it has when the interval changes.
    let end = START + 10 - START % 5;
    for step in 0..3 {
        let end = end + step * 5;
        let mut points = chart
            .begin_points(at(end), 5, end, end, Anomalies::Here)
            .unwrap();
        let number = if step == 1 { f64::NAN } else { 7.0 };
        points
            .store(&value, 7.into(), number, nd_base::SnFlags::DEFAULT)
            .unwrap();
        points.finish();
    }
    has_points(
        &value,
        &[(end, Some(7.0)), (end + 5, None), (end + 10, Some(7.0))],
    );
    assert_eq!(value.metrics[0].update_every(), 5);

    // Obsolete, and back with its samples.
    let end = end + 10;
    chart.set_dimension_obsolete(&value);
    chart.set_obsolete(end);
    assert!(host.find_chart("a.b", end).is_none());
    let mut points = chart
        .begin_points(at(end + 5), 5, end + 5, end + 5, Anomalies::Here)
        .unwrap();
    points
        .store(&value, 8.into(), 8.0, nd_base::SnFlags::DEFAULT)
        .unwrap();
    points.finish();
    assert!(host.find_chart("a.b", end).is_some());
    assert_eq!(query(&value).len(), 4);
    assert_eq!(query(&value).last(), Some(&(end + 5, Some(8.0))));

    // Obsolete for so long that the cleanup removes it.
    chart.set_dimension_obsolete(&value);
    let later = end + 5 + settings().cleanup_obsolete_charts_after + 1;
    assert_eq!(hosts.clean_up(later).dimensions, 1);
    let mut update = chart.begin_update(at(later)).unwrap();
    assert_eq!(update.set(&value, 1), Err(UnknownDimension));
    drop(update);
    // who holds it can still read it
    assert_eq!(query(&value).len(), 4);
    assert!(chart.remove());
    assert_eq!(chart.begin_update(at(later)).err(), Some(Refused::Removed));

    // The next one with this id starts empty.
    let (again, value_again, _) = world(later);
    assert!(!Arc::ptr_eq(&again, &chart));
    has_points(&value_again, &[]);
    sample_twice(&again, &value_again, later);
    has_points(&value_again, &[(later + 1, Some(3.0))]);
    let ids = [value.uuid, rate.uuid, value_again.uuid];
    drop((chart, value, rate, again, value_again));
    assert_eq!(
        ids.map(|id| engine.metric(&id).is_some()),
        [false, false, true]
    );
}

fn sample_twice(chart: &Arc<Chart>, dimension: &Dimension, now: Seconds) {
    sample(chart, dimension, now, 3);
    sample(chart, dimension, now + 1, 3);
}
