// SPDX-License-Identifier: GPL-3.0-or-later
//! What stops a query, what it may cost, and requests and storage that make no sense.

use std::{sync::atomic::AtomicBool, time::Instant};

use nd_base::{SnFlags, StoragePoint};
use nd_model_test::{point, stored};
use nd_query::{
    Aggregation, Control, GroupBy, Options, QueryError, Request, Role, Table, Tier, TimeGrouping,
    ValueFlags, execute,
};

use crate::{
    NOW,
    fixture::{BASE, fixture, many},
    grouped, request,
};

#[test]
fn stops_when_asked() {
    let metrics = many(300);
    let cancelled = AtomicBool::new(true);
    for threads in [1, 4] {
        let control = Control {
            cancelled: Some(&cancelled),
            threads,
            ..Control::default()
        };
        assert_eq!(
            execute(&request(10), &metrics, &control).unwrap_err(),
            QueryError::Cancelled
        );
        let control = Control {
            deadline: Some(Instant::now()),
            threads,
            ..Control::default()
        };
        assert_eq!(
            execute(&request(10), &metrics, &control).unwrap_err(),
            QueryError::Timeout
        );
    }
}

#[test]
fn memory_is_bounded() {
    let metrics = fixture();
    let control = Control {
        max_cells: 100,
        ..Control::default()
    };
    for request in [request(20), grouped(GroupBy::INSTANCE | GroupBy::DIMENSION)] {
        assert_eq!(
            execute(&request, &metrics, &control).unwrap_err(),
            QueryError::TooLarge
        );
    }
}

#[test]
fn bad_conditions_are_refused() {
    let mut request = request(10);
    request.grouping = TimeGrouping::PercentageOfTime;
    request.grouping_options = ">>>".to_string();
    assert_eq!(
        execute(&request, &fixture(), &Control::default()).unwrap_err(),
        QueryError::InvalidCondition
    );
}

#[test]
fn a_cardinality_limit_keeps_the_totals() {
    let metrics = fixture();
    let mut request = grouped(GroupBy::INSTANCE | GroupBy::DIMENSION);
    if let Some(passes) = &mut request.group_by {
        passes[0].aggregation = Aggregation::Sum;
    }
    let all = execute(&request, &metrics, &Control::default()).unwrap();
    request.cardinality_limit = 4;
    let limited = execute(&request, &metrics, &Control::default()).unwrap();
    assert_eq!(limited.columns.len(), 4);
    let cardinality = limited.cardinality.unwrap();
    assert_eq!(cardinality.folded, all.columns.len() - 3);
    let total = |table: &Table, row: usize| -> f64 {
        (0..table.columns.len())
            .filter(|&c| !table.flags(row, c).contains(ValueFlags::EMPTY))
            .map(|c| table.value(row, c))
            .sum()
    };
    for row in 0..all.rows {
        assert!((total(&all, row) - total(&limited, row)).abs() < 1e-6);
    }
    for metric in &limited.metrics {
        assert!(metric.column.is_some_and(|c| c < 4));
    }
}

/// Times and numbers from a request, and points from a storage, that make no sense: an answer or an error, never a
/// panic.
#[test]
fn nonsense_does_not_panic() {
    let extremes = [
        i64::MIN,
        i64::MIN / 2,
        -1,
        0,
        1,
        BASE,
        NOW,
        i64::MAX / 2,
        i64::MAX,
    ];
    let mut metrics = fixture();
    metrics.truncate(3);
    // points that do not advance, run backwards, overlap or have no width
    let broken = vec![
        point(BASE, BASE, Some(1.0)),
        point(BASE + 9, BASE + 10, Some(2.0)),
        point(BASE + 3, BASE + 5, Some(f64::INFINITY)),
        StoragePoint {
            flags: SnFlags::RESET,
            ..point(BASE + 30, BASE + 20, Some(f64::MAX))
        },
        point(BASE, BASE + 20, None),
        StoragePoint {
            anomaly_count: 1,
            ..point(BASE + 20, BASE + 20, Some(3.0))
        },
        point(BASE + 1000, BASE + 1100, Some(f64::MIN)),
    ];
    for (i, metric) in metrics.iter_mut().enumerate() {
        metric.tiers = vec![
            Some(Tier {
                metric: stored(1, broken.clone()),
                update_every: [0, 1, u32::MAX][i],
            }),
            None,
        ];
    }
    let groupings = [
        TimeGrouping::Average,
        TimeGrouping::Sum,
        TimeGrouping::Latest,
        TimeGrouping::PercentageOfTime,
    ];
    for after in extremes {
        for before in extremes {
            for points in [0, 1, usize::MAX] {
                for grouping in groupings {
                    let mut request = Request::new(after, before, points, NOW);
                    request.grouping = grouping;
                    request.resampling = before;
                    request.tier = Some(usize::MAX);
                    let _ = execute(&request, &metrics, &Control::default());
                    request.group_by = Some(Default::default());
                    request.options = Options::PERCENTAGE | Options::UNALIGNED;
                    request.cardinality_limit = 1;
                    let _ = execute(&request, &metrics, &Control::default());
                }
            }
        }
    }
}

#[test]
fn nothing_selected_is_an_empty_table() {
    let table = execute(&request(10), &[], &Control::default()).unwrap();
    assert_eq!(table.columns.len(), 0);
    let mut metrics = fixture();
    for metric in &mut metrics {
        metric.role = Role::Excluded;
        metric.tiers = Vec::new();
    }
    let table = execute(&grouped(GroupBy::NODE), &metrics, &Control::default()).unwrap();
    assert_eq!(table.columns.len(), 0);
    assert_eq!(table.summary.nodes[0].metrics.excluded, 12);
}
