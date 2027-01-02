// SPDX-License-Identifier: GPL-3.0-or-later
//! Rules for values that the answers of C do not show.

use nd_model_test::{point, stored};
use nd_query::{
    Aggregation, Control, Dimension, Evaluator, GroupBy, Lookup, MetricInput, Options, Pass,
    Priority, Role, TimeGrouping, execute,
};

use crate::{
    NOW, assert_same,
    fixture::{BASE, as_input, fixture},
    grouped, request, same,
};

/// Two dimensions of one chart, which answer 0 and 3.
fn zero_and_three() -> Vec<MetricInput> {
    let mut metrics = fixture();
    metrics.truncate(2);
    for (metric, value) in metrics.iter_mut().zip([0.0, 3.0]) {
        let points = (1..=1200)
            .map(|i| point(BASE + i - 1, BASE + i, Some(value)))
            .collect();
        metric.tiers = vec![as_input(stored(1, points))];
    }
    metrics
}

/// What `/api/v1/data` does, also when dimensions are named.
#[test]
fn a_query_without_groups_ignores_nonzero() {
    let mut metrics = zero_and_three();
    let mut request = request(1);
    request.options = Options::NONZERO | Options::DIMS_MIN;
    for role in [Role::Selected, Role::Named] {
        metrics.iter_mut().for_each(|metric| metric.role = role);
        let table = execute(&request, &metrics, &Control::default()).unwrap();
        assert_eq!(table.exposed().count(), 2, "{role:?}");
        assert_eq!(table.reduce(0, table.options).value, 0.0, "{role:?}");
    }
}

#[test]
fn nonzero_hides_groups_that_are_zero() {
    let mut request = grouped(GroupBy::DIMENSION);
    request.options |= Options::NONZERO;
    let table = execute(&request, &zero_and_three(), &Control::default()).unwrap();
    assert_eq!(table.exposed().count(), 1);
}

/// Though an answer for a chart then shows everything.
#[test]
fn a_lookup_with_nonzero_leaves_out_zeroes_and_has_no_value_without_others() {
    let metrics = zero_and_three();
    let [zero, three] = [0, 1].map(|i| Dimension {
        metric: &metrics[i].tiers[0].as_ref().unwrap().metric,
        stored_as_rate: false,
        role: Role::Selected,
    });
    let lookup = |options, dimensions: &[Dimension]| {
        let lookup = Lookup {
            after: -600,
            before: BASE + 1200,
            now: NOW,
            grouping: TimeGrouping::Average,
            grouping_options: "",
            options: Options::NONZERO | Options::DIMS_MIN | options,
            priority: Priority::Synchronous,
        };
        let answer = Evaluator::default().lookup(&lookup, 1, dimensions).unwrap();
        (answer.value, answer.empty)
    };
    assert_eq!(lookup(Options::empty(), &[zero, three]), (3.0, false));
    let (value, is_empty) = lookup(Options::empty(), &[zero, zero]);
    assert!(value.is_nan() && is_empty, "{value}");
    assert_eq!(lookup(Options::NULL2ZERO, &[zero, zero]), (0.0, true));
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
        .map(|(at, value)| point(BASE + at - 1, BASE + at, Some(value)))
        .collect();
    let mut metric = fixture().swap_remove(0);
    metric.tiers = vec![as_input(stored(1, points))];
    let table = execute(&request(2), &[metric], &Control::default()).unwrap();
    assert_eq!(table.value(0, 0), 10.0);
    assert_eq!(table.value(1, 0), (100.0 + 299.0 * 40.0) / 300.0);
}
