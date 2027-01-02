// SPDX-License-Identifier: GPL-3.0-or-later
// The methods of time grouping and their conditions, against C.
//
// Expected values were printed by a C program linked against `query-group-over-time.c` and `statistical.c`,
// which fed the registry the same input through `time_grouping_add()`, `time_grouping_add_point()` and
// `time_grouping_flush()`, and parsed the same texts with `tg_expression_parse()`.

use nd_timegroup::{
    Aggregator, Comparison, Condition, Operand, Point, PointMode, RowShape, Smoothing, TierFetch,
    TimeGrouping, Unit,
};

const ROWS: [&[f64]; 4] = [
    &[3.0, -1.0, 10.0, 2.0, 2.0, -7.5, 0.0, 4.0],
    &[5.0, 9.0, 6.0],
    &[],
    &[1.0, 1.0],
];

fn window(points: usize, group: usize) -> RowShape {
    RowShape {
        points,
        group,
        ..RowShape::default()
    }
}

fn aggregator(name: &str, options: &str, window: &RowShape) -> Aggregator {
    let grouping = TimeGrouping::from_name(name).unwrap();
    Aggregator::new(grouping, options, window, &Smoothing::default())
}

fn check(table: &[(&str, &str, [Option<f64>; 4])]) {
    for &(name, options, expected) in table {
        let mut a = aggregator(name, options, &window(3, 8));
        for (row, expected) in ROWS.iter().zip(expected) {
            row.iter().for_each(|&v| a.add(v));
            assert_eq!(a.flush(), expected, "{name}({options}) over {row:?}");
        }
    }
}

#[test]
fn every_method_answers_as_c_does() {
    check(&[
        (
            "average",
            "",
            [Some(1.5625), Some(6.666666666666667), None, Some(1.0)],
        ),
        (
            "trimmed-mean1",
            "",
            [
                Some(1.6925000000000001),
                Some(6.6066666666666665),
                None,
                Some(1.0),
            ],
        ),
        (
            "trimmed-mean2",
            "",
            [
                Some(1.8225000000000002),
                Some(6.546666666666667),
                None,
                Some(1.0),
            ],
        ),
        (
            "trimmed-mean3",
            "",
            [
                Some(1.9525000000000001),
                Some(6.486666666666667),
                None,
                Some(1.0),
            ],
        ),
        (
            "trimmed-mean5",
            "",
            [Some(2.2125), Some(6.366666666666667), None, Some(1.0)],
        ),
        (
            "trimmed-mean10",
            "",
            [
                Some(0.9142857142857139),
                Some(6.066666666666666),
                None,
                Some(1.0),
            ],
        ),
        (
            "trimmed-mean15",
            "",
            [
                Some(1.7333333333333334),
                Some(5.766666666666667),
                None,
                Some(1.0),
            ],
        ),
        (
            "trimmed-mean20",
            "",
            [Some(1.24), Some(7.199999999999999), None, Some(1.0)],
        ),
        (
            "trimmed-mean25",
            "",
            [Some(1.75), Some(6.75), None, Some(1.0)],
        ),
        (
            "incremental_sum",
            "",
            [Some(1.0), Some(2.0), None, Some(-5.0)],
        ),
        ("median", "", [Some(2.0), Some(6.0), None, Some(1.0)]),
        (
            "trimmed-median1",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median2",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median3",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median5",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median10",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median15",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median20",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median25",
            "",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        ("percentile25", "", [Some(7.0), Some(5.0), None, Some(1.0)]),
        (
            "percentile50",
            "",
            [Some(4.75), Some(5.25), None, Some(1.0)],
        ),
        (
            "percentile75",
            "",
            [Some(3.5), Some(5.916666666666667), None, Some(1.0)],
        ),
        (
            "percentile80",
            "",
            [
                Some(2.942857142857143),
                Some(6.066666666666666),
                None,
                Some(1.0),
            ],
        ),
        (
            "percentile90",
            "",
            [Some(2.2125), Some(6.366666666666667), None, Some(1.0)],
        ),
        (
            "percentile95",
            "",
            [
                Some(1.8875000000000004),
                Some(6.516666666666667),
                None,
                Some(1.0),
            ],
        ),
        (
            "percentile97",
            "",
            [Some(1.7575), Some(6.576666666666665), None, Some(1.0)],
        ),
        (
            "percentile98",
            "",
            [
                Some(1.6925000000000001),
                Some(6.6066666666666665),
                None,
                Some(1.0),
            ],
        ),
        (
            "percentile99",
            "",
            [
                Some(1.6275000000000002),
                Some(6.636666666666667),
                None,
                Some(1.0),
            ],
        ),
        ("min", "", [Some(0.0), Some(5.0), None, Some(1.0)]),
        ("max", "", [Some(10.0), Some(9.0), None, Some(1.0)]),
        ("sum", "", [Some(12.5), Some(20.0), None, Some(2.0)]),
        (
            "stddev",
            "",
            [
                Some(4.938460575639221),
                Some(2.081665999466133),
                None,
                Some(0.0),
            ],
        ),
        (
            "cv",
            "",
            [
                Some(316.0614768409101),
                Some(31.224989991991993),
                None,
                Some(0.0),
            ],
        ),
        (
            "ses",
            "",
            [
                Some(1.3522763789604324),
                Some(4.197298762665883),
                Some(4.197298762665883),
                Some(2.9341683872917077),
            ],
        ),
        (
            "des",
            "",
            [
                Some(-5.999203693658634),
                Some(0.3519621205630694),
                Some(0.3519621205630694),
                Some(1.560401061442807),
            ],
        ),
        (
            "percentage-of-samples",
            "",
            [Some(12.5), Some(0.0), None, Some(0.0)],
        ),
        (
            "percentage-of-time",
            "",
            [Some(12.5), Some(0.0), None, Some(0.0)],
        ),
        (
            "number-of-flaps",
            "",
            [Some(1.0), Some(0.0), None, Some(0.0)],
        ),
        (
            "number-of-times",
            "",
            [Some(1.0), Some(0.0), None, Some(0.0)],
        ),
        ("extremes", "", [Some(10.0), Some(9.0), None, Some(1.0)]),
        ("latest", "", [Some(4.0), Some(6.0), None, Some(1.0)]),
    ]);
}

#[test]
fn options_change_what_a_method_answers() {
    check(&[
        ("median", "10", [Some(2.0), Some(6.0), None, Some(1.0)]),
        ("median", "150", [Some(2.0), Some(9.0), None, Some(1.0)]),
        (
            "trimmed-median25",
            "0",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "trimmed-median",
            "abc",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "percentile",
            "50",
            [Some(4.75), Some(5.25), None, Some(1.0)],
        ),
        (
            "percentile",
            "100",
            [Some(1.5625), Some(6.666666666666667), None, Some(1.0)],
        ),
        (
            "percentile25",
            "-3",
            [Some(10.0), Some(5.0), None, Some(1.0)],
        ),
        (
            "trimmed-mean",
            "0",
            [Some(1.5625), Some(6.666666666666667), None, Some(1.0)],
        ),
        (
            "trimmed-mean1",
            "40",
            [Some(2.0), Some(6.0), None, Some(1.0)],
        ),
        (
            "percentage-of-samples",
            ">2",
            [Some(37.5), Some(100.0), None, Some(0.0)],
        ),
        (
            "number-of-times",
            "<previous",
            [Some(3.0), Some(1.0), None, Some(1.0)],
        ),
        (
            "number-of-flaps",
            ">=2",
            [Some(2.0), Some(0.0), None, Some(0.0)],
        ),
        (
            "percentage-of-time",
            "!=2",
            [Some(75.0), Some(100.0), None, Some(100.0)],
        ),
    ]);
}

#[test]
fn conditions_are_read_as_c_reads_them() {
    use Comparison::*;
    use Operand::*;
    let table: &[(&str, Option<(Comparison, Operand)>)] = &[
        ("", Some((Equal, Number(0.0)))),
        ("  ", Some((Equal, Number(0.0)))),
        ("5", Some((Equal, Number(5.0)))),
        (">", Some((Greater, Number(0.0)))),
        (">5", Some((Greater, Number(5.0)))),
        (">= 5", Some((GreaterOrEqual, Number(5.0)))),
        (">:5", Some((GreaterOrEqual, Number(5.0)))),
        ("<:-2.5", Some((LessOrEqual, Number(-2.5)))),
        ("<>1", Some((NotEqual, Number(1.0)))),
        ("!", Some((NotEqual, Number(0.0)))),
        ("!=+.5", Some((NotEqual, Number(0.5)))),
        ("!:1", Some((NotEqual, Number(1.0)))),
        ("==1e1", Some((Equal, Number(10.0)))),
        ("=gap", Some((Equal, Gap))),
        (":NaN", Some((Equal, Gap))),
        (" < previous ", Some((Less, Previous))),
        ("last", Some((Equal, Previous))),
        ("Empty", Some((Equal, Gap))),
        ("null", Some((Equal, Gap))),
        (">=gap junk", None),
        ("gap x", None),
        ("lasting", None),
        ("> .", None),
        (".", None),
        ("-", None),
        ("+-1", None),
        ("1.2.3", None),
        ("5x", None),
        ("0x10", None),
        ("1e400", None),
        ("0e999", None),
        ("1e 5", None),
        ("1. 5", None),
        ("=:1", None),
        (">>1", None),
        ("nan1", None),
        ("inf", None),
        ("- 1", None),
        (
            "123456789.123456789",
            Some((Equal, Number(123456789.12345679))),
        ),
        ("\x0b>\x0b1\x0b", Some((Greater, Number(1.0)))),
    ];
    for &(text, expected) in table {
        let parsed = Condition::parse(text)
            .ok()
            .map(|c| (c.comparison, c.operand));
        assert_eq!(parsed, expected, "{text:?}");
    }
    assert_eq!(Condition::parse(""), Ok(Condition::default()));
    assert_eq!(Condition::parse(">5\0junk"), Condition::parse(">5"));
}

fn sample(value: f64, duration: i64, first: bool) -> Point {
    Point {
        duration,
        first,
        ..Point::sample(value)
    }
}

/// A higher tier point of `count` samples that covers 60 seconds.
fn tier(value: f64, min: f64, max: f64, sum: f64, count: usize, first: bool) -> Point {
    Point {
        value,
        sum,
        min,
        max,
        count,
        duration: 60,
        samples: 1,
        is_gap: false,
        first,
    }
}

/// Rows mixing higher tier points, their repeats, samples and gaps.
fn points() -> [Vec<Point>; 6] {
    [
        vec![
            tier(0.25, 0.0, 1.0, 15.0, 60, true),
            Point::gap(30, 3, true),
            tier(150.0, 100.0, 200.0, 9000.0, 60, true),
        ],
        vec![
            tier(160.0, 100.0, 200.0, 9000.0, 60, false),
            sample(150.0, 1, true),
        ],
        vec![
            tier(40.0, 5.0, 300.0, 2400.0, 60, true),
            sample(2.0, 1, true),
            sample(2.0, 1, true),
        ],
        vec![tier(7.0, 7.0, 7.0, 420.0, 60, true), sample(1.0, 0, true)],
        vec![],
        vec![Point::gap(60, 6, false)],
    ]
}

#[test]
fn condition_methods_count_as_c_does() {
    #[rustfmt::skip]
    let table: &[(&str, &str, bool, [Option<f64>; 6])] = &[
        ("percentage-of-samples", "", false, [Some(0.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("percentage-of-samples", ">0", false, [Some(40.0), Some(100.0), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-samples", "<=150", false, [Some(40.0), Some(50.0), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-samples", "!=200", false, [Some(40.0), Some(100.0), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-samples", "gap", true, [Some(60.0), Some(0.0), Some(0.0), Some(0.0), None, Some(100.0)]),
        ("percentage-of-samples", "!=gap", true, [Some(40.0), Some(100.0), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-samples", "<previous", false, [Some(0.0), Some(50.0), Some(66.66666666666667), Some(50.0), None, Some(0.0)]),
        ("percentage-of-samples", "==previous", false, [Some(0.0), Some(0.0), Some(33.333333333333336), Some(0.0), None, Some(0.0)]),
        ("percentage-of-samples", ">previous", false, [Some(20.0), Some(50.0), Some(0.0), Some(50.0), None, Some(0.0)]),
        ("percentage-of-samples", "1", false, [Some(0.0), Some(0.0), Some(0.0), Some(50.0), None, Some(0.0)]),
        ("percentage-of-samples", ">=7", false, [Some(20.0), Some(100.0), Some(33.333333333333336), Some(50.0), None, Some(0.0)]),
        ("percentage-of-time", "", true, [Some(30.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("percentage-of-time", ">0", true, [Some(50.0), Some(100.0), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-time", "<=150", true, [Some(60.0), Some(50.81967213114754), Some(88.51831601968289), Some(100.0), None, Some(0.0)]),
        ("percentage-of-time", "!=200", true, [Some(60.0), Some(50.81967213114754), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-time", "gap", true, [Some(20.0), Some(0.0), Some(0.0), Some(0.0), None, Some(100.0)]),
        ("percentage-of-time", "!=gap", true, [Some(80.0), Some(100.0), Some(100.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-time", "<previous", true, [Some(0.0), Some(1.639344262295082), Some(98.38709677419355), Some(0.0), None, Some(100.0)]),
        ("percentage-of-time", "==previous", true, [Some(0.0), Some(1.639344262295082), Some(1.6129032258064515), Some(0.0), None, Some(0.0)]),
        ("percentage-of-time", ">previous", true, [Some(40.0), Some(98.36065573770492), Some(0.0), Some(100.0), None, Some(0.0)]),
        ("percentage-of-time", "1", true, [Some(10.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("percentage-of-time", ">=7", true, [Some(40.0), Some(100.0), Some(11.481683980317113), Some(100.0), None, Some(0.0)]),
        ("number-of-flaps", "", false, [Some(1.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", ">0", false, [Some(2.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", "<=150", false, [Some(1.0), Some(0.0), Some(1.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", "!=200", false, [Some(1.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", "gap", true, [Some(1.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", "!=gap", true, [Some(1.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", "<previous", false, [Some(0.0), Some(1.0), Some(0.0), Some(1.0), None, Some(0.0)]),
        ("number-of-flaps", "==previous", false, [Some(0.0), Some(1.0), Some(1.0), Some(0.0), None, Some(0.0)]),
        ("number-of-flaps", ">previous", false, [Some(1.0), Some(0.0), Some(0.0), Some(1.0), None, Some(0.0)]),
        ("number-of-flaps", "1", false, [Some(1.0), Some(0.0), Some(0.0), Some(1.0), None, Some(0.0)]),
        ("number-of-flaps", ">=7", false, [Some(1.0), Some(0.0), Some(1.0), Some(1.0), None, Some(0.0)]),
        ("number-of-times", "", false, [Some(1.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-times", ">0", false, [Some(2.0), Some(1.0), Some(3.0), Some(2.0), None, Some(0.0)]),
        ("number-of-times", "<=150", false, [Some(2.0), Some(1.0), Some(3.0), Some(2.0), None, Some(0.0)]),
        ("number-of-times", "!=200", false, [Some(2.0), Some(1.0), Some(3.0), Some(2.0), None, Some(0.0)]),
        ("number-of-times", "gap", true, [Some(3.0), Some(0.0), Some(0.0), Some(0.0), None, Some(0.0)]),
        ("number-of-times", "!=gap", true, [Some(2.0), Some(1.0), Some(3.0), Some(2.0), None, Some(0.0)]),
        ("number-of-times", "<previous", false, [Some(0.0), Some(1.0), Some(2.0), Some(1.0), None, Some(0.0)]),
        ("number-of-times", "==previous", false, [Some(0.0), Some(1.0), Some(1.0), Some(0.0), None, Some(0.0)]),
        ("number-of-times", ">previous", false, [Some(1.0), Some(0.0), Some(0.0), Some(1.0), None, Some(0.0)]),
        ("number-of-times", "1", false, [Some(1.0), Some(0.0), Some(0.0), Some(1.0), None, Some(0.0)]),
        ("number-of-times", ">=7", false, [Some(1.0), Some(1.0), Some(1.0), Some(1.0), None, Some(0.0)]),
    ];
    for &(name, options, wants_gaps, expected) in table {
        let mut a = aggregator(name, options, &window(3, 8));
        assert_eq!(a.wants_gaps(), wants_gaps, "{name}({options})");
        // twice, as a reset has to forget the first metric
        for _ in 0..2 {
            for (i, (row, expected)) in points().iter().zip(expected).enumerate() {
                row.iter().for_each(|p| a.add_point(p));
                assert_eq!(a.flush(), expected, "{name}({options}) row {i}");
            }
            a.reset();
        }
    }
}

#[test]
fn resampling_and_smoothing_follow_the_window() {
    let values = [1.0, 5.0, 2.0, 8.0];
    let resampled = RowShape {
        points: 3,
        group: 8,
        resampling_group: 2,
        resampling_divisor: 4.0,
    };
    let default = Smoothing::default();
    let wider = Smoothing {
        des_max_window: 40,
        ..default
    };
    let invalid = Smoothing {
        ses_max_window: 1,
        ..default
    };
    use TimeGrouping::{Average, Des, Ses};
    let table = [
        (Average, resampled, default, [0.25, 1.25, 0.5, 2.0]),
        (
            Ses,
            window(2, 1),
            default,
            [
                1.0,
                3.6666666666666665,
                2.5555555555555554,
                6.185185185185185,
            ],
        ),
        (
            Des,
            window(600, 1),
            default,
            [1.0, 8.5, 11.1328125, 14.0438232421875],
        ),
        (
            Des,
            window(600, 40),
            wider,
            [
                1.0,
                8.804878048780488,
                12.26875698263229,
                15.831914262405343,
            ],
        ),
        (Ses, window(600, 40), invalid, [1.0, 1.5, 1.5625, 2.3671875]),
    ];
    for (grouping, window, smoothing, expected) in table {
        let mut a = Aggregator::new(grouping, "", &window, &smoothing);
        for (value, expected) in values.into_iter().zip(expected) {
            a.add(value);
            assert_eq!(a.flush(), Some(expected), "{grouping:?} {window:?}");
        }
    }
}

#[test]
fn reset_forgets_the_metric() {
    for &(name, grouping) in TimeGrouping::NAMES {
        let fresh = aggregator(name, "", &window(3, 8));
        let mut used = fresh.clone();
        ROWS[0].iter().for_each(|&v| used.add(v));
        used.reset();
        let mut fresh = fresh;
        for row in ROWS {
            row.iter().for_each(|&v| {
                fresh.add(v);
                used.add(v);
            });
            assert_eq!(used.flush(), fresh.flush(), "{grouping:?}");
        }
    }
}

/// The case of `query_plan_unittest()` for series that outgrow their first allocation.
#[test]
fn a_series_grows_past_its_first_room() {
    for (name, options) in [
        ("median", "0"),
        ("percentile", "100"),
        ("trimmed-mean", "0"),
    ] {
        let mut a = aggregator(name, options, &window(1, 1 << 16));
        (1..=5001).rev().for_each(|v| a.add(f64::from(v)));
        assert_eq!(a.flush(), Some(2501.0), "{name}");
    }
}

/// An infinite range leaves the upper bound of the trim not a number, which keeps the lowest value only.
#[test]
fn trimmed_median_of_an_infinite_range() {
    let mut a = aggregator("trimmed-median", "50", &window(1, 1));
    [3.0, f64::NEG_INFINITY, 1.0]
        .into_iter()
        .for_each(|v| a.add(v));
    assert_eq!(a.flush(), Some(1.0));
}

#[test]
fn names_find_methods_and_each_method_has_its_traits() {
    use TimeGrouping as G;
    assert_eq!(G::default(), G::Average);
    assert_eq!(G::from_name("Average"), None);
    assert_eq!(
        G::from_name("countif").map(G::name),
        Some("percentage-of-samples")
    );
    assert_eq!(
        G::from_name("trimmed-median").map(G::name),
        Some("trimmed-median5")
    );
    assert_eq!(
        G::from_name("percentile").map(G::name),
        Some("percentile95")
    );
    assert_eq!(G::from_name("coefficient-of-variation"), Some(G::Cv));
    for &(name, grouping) in G::NAMES {
        assert_eq!(G::from_name(name), Some(grouping));
        assert_eq!(G::from_name(grouping.name()), Some(grouping));
        let fetch = match grouping {
            G::Min => TierFetch::Min,
            G::Max => TierFetch::Max,
            G::Sum => TierFetch::Sum,
            _ => TierFetch::Average,
        };
        let mode = match grouping {
            G::Sum => PointMode::Total,
            G::NumberOfFlaps | G::NumberOfTimes => PointMode::Hold,
            _ => PointMode::Linear,
        };
        let unit = match grouping {
            G::Sum => Unit::Volume,
            G::Cv | G::PercentageOfSamples | G::PercentageOfTime => Unit::Percent,
            G::NumberOfFlaps => Unit::Flaps,
            G::NumberOfTimes => Unit::Events,
            _ => Unit::Same,
        };
        let joins_tiers = matches!(
            grouping,
            G::Sum
                | G::PercentageOfTime
                | G::NumberOfFlaps
                | G::Min
                | G::Max
                | G::Extremes
                | G::Latest
                | G::IncrementalSum
        );
        let traits = grouping.traits();
        assert_eq!(
            (traits.fetch, traits.mode, traits.unit, traits.joins_tiers),
            (fetch, mode, unit, joins_tiers),
            "{grouping:?}"
        );
        assert_eq!(
            grouping.check_options("junk").is_err(),
            grouping.is_condition()
        );
    }
}

/// The rule of `tg_ses_init()` and `tg_des_init()`, read from the source.
#[test]
fn unusable_smoothing_windows_become_the_default() {
    for (configured, used) in [(i64::MIN, 15), (0, 15), (1, 15), (2, 2), (40, 40)] {
        let smoothing = Smoothing {
            ses_max_window: configured,
            des_max_window: configured,
        };
        let expected = Smoothing {
            ses_max_window: used,
            des_max_window: used,
        };
        assert_eq!(smoothing.normalized(), expected, "{configured}");
    }
}
