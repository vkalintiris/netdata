//! What the engine promises apart from the numbers: limits, stopping, threads, and input it cannot trust.

mod common;

use std::{sync::Arc, sync::atomic::AtomicBool, time::Instant};

use common::{BASE, fixture, memory, point};
use nd_query::{
    Aggregation, Control, Dimension, Evaluator, GroupBy, Lookup, MetricInput, Options, Pass,
    Priority, QueryError, Request, Role, Table, Tier, TimeGrouping, ValueFlags, execute,
    execute_observed,
};

const NOW: i64 = 1_800_000_000;

fn request(points: usize) -> Request {
    Request::new(BASE, BASE + 1200, points, NOW)
}

fn grouped(by: GroupBy) -> Request {
    let mut request = request(20);
    request.group_by = Some([
        Pass {
            by,
            ..Pass::default()
        },
        Pass::default(),
    ]);
    request.options = Options::VIRTUAL_POINTS;
    request
}

/// Copies of the fixture, so that there are `count` metrics.
fn many(count: usize) -> Vec<MetricInput> {
    fixture().into_iter().cycle().take(count).collect()
}

fn same(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

fn assert_same(a: &Table, b: &Table) {
    assert_eq!(a.rows, b.rows);
    assert_eq!(a.columns.len(), b.columns.len());
    for column in 0..a.columns.len() {
        assert_eq!(a.columns[column].id, b.columns[column].id);
        assert_eq!(a.columns[column].flags, b.columns[column].flags);
        for row in 0..a.rows {
            assert!(same(a.value(row, column), b.value(row, column)));
            assert!(same(
                a.anomaly_rate(row, column),
                b.anomaly_rate(row, column)
            ));
            assert_eq!(a.flags(row, column), b.flags(row, column));
        }
    }
    assert_eq!(a.points_read, b.points_read);
    assert_eq!(a.db, b.db);
    assert_eq!(a.summary.instances.len(), b.summary.instances.len());
}

#[test]
fn threads_change_nothing() {
    let metrics = many(1500);
    let one = Control {
        threads: 1,
        ..Control::default()
    };
    let four = Control {
        threads: 4,
        ..Control::default()
    };
    for request in [
        request(50),
        grouped(GroupBy::DIMENSION),
        grouped(GroupBy::INSTANCE),
    ] {
        let a = execute(&request, &metrics, &one).unwrap();
        let b = execute(&request, &metrics, &four).unwrap();
        assert_same(&a, &b);
    }
}

#[test]
fn progress_is_told_for_each_metric_on_the_calling_thread() {
    let metrics = many(300);
    let request = request(10);
    let caller = std::thread::current().id();
    for threads in [1, 4] {
        let control = Control {
            threads,
            ..Control::default()
        };
        let mut told = Vec::new();
        let observed = execute_observed(&request, &metrics, &control, |done, all| {
            assert_eq!(std::thread::current().id(), caller);
            told.push((done, all));
        })
        .unwrap();
        let all = told.len() - 1;
        assert!(all > 1 && all <= metrics.len());
        assert_eq!(told, (0..=all).map(|done| (done, all)).collect::<Vec<_>>());
        assert_same(&observed, &execute(&request, &metrics, &control).unwrap());
    }
}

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
        point(BASE, BASE, Some(1.0), false, false),
        point(BASE + 9, BASE + 10, Some(2.0), false, false),
        point(BASE + 3, BASE + 5, Some(f64::INFINITY), false, false),
        point(BASE + 30, BASE + 20, Some(f64::MAX), false, true),
        point(BASE, BASE + 20, None, false, false),
        point(BASE + 20, BASE + 20, Some(3.0), true, false),
        point(BASE + 1000, BASE + 1100, Some(f64::MIN), false, false),
    ];
    for (i, metric) in metrics.iter_mut().enumerate() {
        metric.tiers = vec![
            Some(Tier {
                metric: memory(1, broken.clone()),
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
    let mut metrics: Vec<MetricInput> = fixture();
    for metric in &mut metrics {
        metric.role = Role::Excluded;
        metric.tiers = Vec::new();
    }
    let table = execute(&grouped(GroupBy::NODE), &metrics, &Control::default()).unwrap();
    assert_eq!(table.columns.len(), 0);
    assert_eq!(table.summary.nodes[0].metrics.excluded, 12);
    assert_eq!(Arc::strong_count(&metrics[0].instance), 4);
}

/// Two dimensions of one chart, which answer 0 and 3.
fn zero_and_three() -> Vec<MetricInput> {
    let mut metrics = fixture();
    metrics.truncate(2);
    for (metric, value) in metrics.iter_mut().zip([0.0, 3.0]) {
        let points = (1..=1200)
            .map(|i| point(BASE + i - 1, BASE + i, Some(value), false, false))
            .collect();
        metric.tiers = vec![Some(Tier {
            metric: memory(1, points),
            update_every: 1,
        })];
    }
    metrics
}

#[test]
fn nonzero_is_as_in_c() {
    let mut metrics = zero_and_three();
    let mut request = request(1);
    request.options = Options::NONZERO | Options::DIMS_MIN;
    let answer = |metrics: &[MetricInput], request: &Request| {
        let table = execute(request, metrics, &Control::default()).unwrap();
        let value = table.reduce(0, table.options).value;
        (value, table.exposed().count())
    };
    // v1 ignores it
    assert_eq!(answer(&metrics, &request), (0.0, 2));

    // v2 hides what is zero
    let mut v2 = grouped(GroupBy::DIMENSION);
    v2.options |= Options::NONZERO;
    let table = execute(&v2, &metrics, &Control::default()).unwrap();
    assert_eq!(table.exposed().count(), 1);

    // and so does the value of alerts
    let dimensions: Vec<Dimension> = metrics
        .iter()
        .map(|m| Dimension {
            metric: &m.tiers[0].as_ref().unwrap().metric,
            stored_as_rate: false,
            role: Role::Selected,
            last_value: None,
        })
        .collect();
    let lookup = Lookup {
        after: -600,
        before: BASE + 1200,
        now: NOW,
        grouping: TimeGrouping::Average,
        grouping_options: "",
        options: request.options,
        priority: Priority::Synchronous,
    };
    let value = Evaluator::default()
        .lookup(&lookup, 1, &dimensions)
        .unwrap()
        .value;
    assert_eq!(value, 3.0);

    // which has no value when everything is zero, though data answers then show everything
    let zeroes = [dimensions[0], dimensions[0]];
    for (options, empty_value) in [
        (request.options, f64::NAN),
        (request.options | Options::NULL2ZERO, 0.0),
    ] {
        let answer = Evaluator::default()
            .lookup(&Lookup { options, ..lookup }, 1, &zeroes)
            .unwrap();
        assert!(answer.empty);
        assert!(same(answer.value, empty_value), "{}", answer.value);
    }

    // naming a dimension keeps the option, and the dimension
    for metric in &mut metrics {
        metric.role = Role::Named;
    }
    assert_eq!(answer(&metrics, &request), (0.0, 2));
}

/// `selected` leaves no second pass, so there is no percentage and the values keep their units.
#[test]
fn units_agree_with_the_values() {
    let mut metrics = fixture();
    for metric in &mut metrics {
        if &*metric.id != "d1" {
            metric.role = Role::Hidden;
        }
    }
    let plain = execute(&grouped(GroupBy::SELECTED), &metrics, &Control::default()).unwrap();
    let mut request = grouped(GroupBy::SELECTED);
    if let Some(passes) = &mut request.group_by {
        passes[1].by = GroupBy::PERCENTAGE_OF_INSTANCE;
    }
    for options in [Options::empty(), Options::PERCENTAGE] {
        request.options = Options::VIRTUAL_POINTS | options;
        let table = execute(&request, &metrics, &Control::default()).unwrap();
        assert_eq!(table.columns[0].units, plain.columns[0].units);
        assert_ne!(table.columns[0].units, "%");
        assert_same(&table, &plain);
    }
}

/// Lookups per second, as alerts make them: 600 seconds of three dimensions.
#[test]
#[ignore = "a measurement"]
fn measure_lookups() {
    let metrics = many(3);
    let dimensions: Vec<Dimension> = metrics
        .iter()
        .filter_map(|m| {
            Some(Dimension {
                metric: &m.tiers.first()?.as_ref()?.metric,
                stored_as_rate: m.stored_as_rate,
                role: m.role,
                last_value: m.last_value,
            })
        })
        .collect();
    let lookup = Lookup {
        after: -600,
        before: BASE + 1200,
        now: NOW,
        grouping: TimeGrouping::Average,
        grouping_options: "",
        options: Options::UNALIGNED,
        priority: Priority::Synchronous,
    };
    let mut evaluator = Evaluator::default();
    let repeat = 100_000;
    let started = Instant::now();
    for _ in 0..repeat {
        evaluator.lookup(&lookup, 1, &dimensions).unwrap();
    }
    println!(
        "lookup: {:.1} thousand per second on one thread",
        f64::from(repeat) / started.elapsed().as_secs_f64() / 1e3
    );
}

/// Points per second over one and over 10,000 metrics:
/// `cargo test --release -p nd-query --test engine -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn measure() {
    let cases = [
        ("1 metric, 1200 points, natural", 1, 0, Some(0), 2000),
        ("1 metric, 1200 points to 60 rows", 1, 60, Some(0), 2000),
        ("10000 metrics, tier 0, 60 rows", 10_000, 60, Some(0), 3),
        ("10000 metrics, tier by plan, 60 rows", 10_000, 60, None, 20),
    ];
    for (name, count, points, tier, repeat) in cases {
        let metrics = many(count);
        for threads in [1, Control::default().threads] {
            let control = Control {
                threads,
                ..Control::default()
            };
            for (shape, mut request) in
                [("v1", request(points)), ("v2", grouped(GroupBy::DIMENSION))]
            {
                request.points = points;
                request.tier = tier;
                let started = Instant::now();
                let mut read = 0;
                for _ in 0..repeat {
                    read += execute(&request, &metrics, &control).unwrap().points_read;
                }
                let seconds = started.elapsed().as_secs_f64();
                println!(
                    "{name} {shape}, {threads} threads: {:.1} M points/s, {:.3} ms per query",
                    read as f64 / seconds / 1e6,
                    seconds * 1000.0 / f64::from(repeat)
                );
            }
        }
    }
}

/// The average of a percentage of an instance is the share of one of its selected dimensions, as C answers where
/// some are left out. Where none is, C gives the raw values; ours continues the rule.
#[test]
fn a_percentage_of_an_instance_is_averaged_over_its_dimensions() {
    let of = |metrics: &[MetricInput], aggregation| {
        let mut request = grouped(GroupBy::PERCENTAGE_OF_INSTANCE);
        if let Some([first, _]) = &mut request.group_by {
            first.aggregation = aggregation;
        }
        execute(&request, metrics, &Control::default()).unwrap()
    };
    let check = |metrics: &[MetricInput], selected: u32| {
        let average = of(metrics, Aggregation::Average);
        let sum = of(metrics, Aggregation::Sum);
        let mut whole = 0;
        for row in 0..sum.rows {
            for column in 0..sum.columns.len() {
                // dimensions with a gap are not part of the average
                if sum.count(row, column) == selected {
                    let (average, sum) = (average.value(row, column), sum.value(row, column));
                    assert!(same(average, sum / f64::from(selected)), "{average} {sum}");
                    whole += 1;
                }
            }
        }
        assert!(whole > 0);
        sum
    };

    // all three dimensions of an instance are all of it
    let all = check(&fixture(), 3);
    assert_eq!(all.max, 100.0);

    let mut some = fixture();
    for metric in some.iter_mut().filter(|m| &*m.id == "d3") {
        metric.role = Role::Hidden;
    }
    let part = check(&some, 2);
    assert!(part.min < 100.0 && part.max <= 100.0);
}

#[test]
fn a_second_pass_gives_the_anomaly_rates_of_the_metrics_whatever_the_first_did() {
    let of = |first: (GroupBy, Aggregation), second: Option<(GroupBy, Aggregation)>| {
        let pass = |(by, aggregation)| Pass {
            by,
            aggregation,
            ..Pass::default()
        };
        let mut request = grouped(first.0);
        request.group_by = Some([pass(first), second.map(pass).unwrap_or_default()]);
        execute(&request, &fixture(), &Control::default()).unwrap()
    };
    let by = GroupBy::DIMENSION;
    let one = of((by, Aggregation::Average), None);
    for aggregation in [Aggregation::Sum, Aggregation::Min, Aggregation::Max] {
        let two = of(
            (by | GroupBy::NODE, Aggregation::Average),
            Some((by, aggregation)),
        );
        let mut anomalous = 0;
        for row in 0..two.rows {
            for column in 0..two.columns.len() {
                let (two, one) = (two.anomaly_rate(row, column), one.anomaly_rate(row, column));
                assert!((two - one).abs() < 1e-9, "{aggregation:?} {two} {one}");
                anomalous += u32::from(two > 0.0);
            }
        }
        assert!(anomalous > 0);
    }
}

#[test]
fn the_first_sample_after_a_gap_that_nothing_stores_is_in_its_row() {
    let samples = (1..=300)
        .map(|at| (at, 10.0))
        .chain([(901, 100.0)])
        .chain((902..=1200).map(|at| (at, 40.0)));
    let points = samples
        .map(|(at, value)| point(BASE + at - 1, BASE + at, Some(value), false, false))
        .collect();
    let mut metric = fixture().swap_remove(0);
    metric.tiers = vec![Some(Tier {
        metric: memory(1, points),
        update_every: 1,
    })];
    let table = execute(&request(2), &[metric], &Control::default()).unwrap();
    assert_eq!(table.value(0, 0), 10.0);
    assert_eq!(table.value(1, 0), (100.0 + 299.0 * 40.0) / 300.0);
}
