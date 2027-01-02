// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::testing::test_storage::FixtureProvider;
use std::{thread, time::Instant};

const NOW: QueryTime = QueryTime::Instant(Timestamp {
    unix_seconds: 4,
    nanoseconds: 0,
});

fn compile(source: &str) -> CompiledQuery {
    CompiledQuery::new(source, EngineOptions::default()).unwrap()
}

/// `counter_total`, with the samples 1 to 4 at the seconds of the same number.
fn data(series: usize) -> FixtureProvider {
    FixtureProvider::new(4, 4, series)
}

#[test]
fn each_reason_to_fail_has_its_kind() {
    let zero = EngineOptions {
        lookback: Duration::ZERO,
        ..EngineOptions::default()
    };
    assert_eq!(
        CompiledQuery::new("1", zero).unwrap_err().kind(),
        ErrorKind::Options
    );

    let start = Timestamp::from_unix_parts(1, 0);
    let end = Timestamp::from_unix_parts(4, 0);
    let range = |start, end, step| QueryTime::Range { start, end, step };
    let second = Duration::from_secs(1);
    let mut unreadable = data(1);
    unreadable.series[0].source.fail_page = Some(0);
    let mut unsorted = data(1);
    unsorted.series[0].labels.reverse();
    let (cancelled, late) = (Control::default(), Control::default());
    cancelled.cancellation.cancel();
    let late = Control {
        deadline: Some(Instant::now()),
        ..late
    };
    let (fine, none) = (data(2), Control::default());
    for (source, data, time, control, kind) in [
        (
            "counter_total",
            &fine,
            range(end, start, second),
            &none,
            ErrorKind::Request,
        ),
        (
            "counter_total",
            &fine,
            range(start, end, Duration::ZERO),
            &none,
            ErrorKind::Request,
        ),
        (
            "counter_total[2s]",
            &fine,
            range(start, end, second),
            &none,
            ErrorKind::Request,
        ),
        (
            r#"label_replace(counter_total, "instance", "", "", "")"#,
            &fine,
            NOW,
            &none,
            ErrorKind::Evaluation,
        ),
        ("counter_total", &unreadable, NOW, &none, ErrorKind::Read),
        ("counter_total", &unsorted, NOW, &none, ErrorKind::Contract),
        (
            "counter_total",
            &fine,
            NOW,
            &cancelled,
            ErrorKind::Cancelled,
        ),
        ("counter_total", &fine, NOW, &late, ErrorKind::TimedOut),
    ] {
        let error = compile(source).evaluate(data, time, control).unwrap_err();
        assert_eq!(error.kind(), kind, "{source}: {error}");
        assert_eq!(error.position(), None);
    }
}

#[test]
fn a_wrong_expression_has_a_place() {
    for (source, place, message) in [
        (
            "1++",
            Some((1, 4)),
            "1:4: parse error: unexpected end of input",
        ),
        (
            "sum(\n  a b)",
            Some((2, 5)),
            "2:5: parse error: unexpected identifier \"b\" in aggregation",
        ),
        (
            "",
            None,
            "unknown position: parse error: no expression found in input",
        ),
    ] {
        let error = CompiledQuery::new(source, EngineOptions::default()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Expression);
        let found = error.position().map(|place| (place.line, place.column));
        assert_eq!((found, &*error.to_string()), (place, message));
    }
}

#[test]
fn threads_share_a_compiled_query() {
    let query = compile("sum(counter_total)");
    let answers = thread::scope(|scope| {
        [2, 3]
            .map(|series| {
                let query = &query;
                scope.spawn(move || query.evaluate(&data(series), NOW, &Control::default()))
            })
            .map(|thread| thread.join().unwrap().unwrap())
    });
    let sum = |value| AnswerSeries {
        labels: Labels::default(),
        floats: vec![Point {
            time_ms: 4000,
            value,
        }],
        histograms: Vec::new(),
    };
    let expected = [8.0, 12.0].map(|value| Value::Vector(vec![sum(value)]));
    assert_eq!(answers.map(|answer| answer.value), expected);
}

#[test]
fn a_matrix_has_the_order_of_its_labels() {
    let mut data = data(3);
    data.series.reverse();
    let time = QueryTime::Range {
        start: Timestamp::from_unix_parts(1, 0),
        end: Timestamp::from_unix_parts(2, 0),
        step: Duration::from_secs(1),
    };
    let query = compile("counter_total");
    let answer = query.evaluate(&data, time, &Control::default()).unwrap();
    let Value::Matrix(series) = answer.value else {
        panic!("no matrix");
    };
    let instances: Vec<_> = series
        .iter()
        .map(|series| series.labels.get("instance").unwrap())
        .collect();
    assert_eq!(instances, [b"0", b"1", b"2"]);
    assert_eq!(series[0].labels.get("nosuch"), None);
    assert_eq!(
        series[0].labels.to_string(),
        r#"{__name__="counter_total", instance="0", job="worker"}"#
    );
}

#[test]
fn a_query_gives_the_selectors_of_its_text() {
    let query = compile(
        r#"max_over_time(sum by (a) (rate(up{a="1", b!="2"}[1m]))[5m:1m])
           and on () ({c=~"3.*", d!~"4"} * 0 or time_total) or vector(1)"#,
    );
    let selectors = query.selectors().map(|matchers| {
        let texts = matchers.map(|matcher| {
            let text = |bytes| std::str::from_utf8(bytes).unwrap();
            (text(matcher.name()), matcher.kind(), text(matcher.value()))
        });
        texts.collect::<Vec<_>>()
    });
    use crate::storage::MatchType::*;
    let expected = [
        vec![
            ("a", Equal, "1"),
            ("b", NotEqual, "2"),
            ("__name__", Equal, "up"),
        ],
        vec![("c", Regex, "3.*"), ("d", NotRegex, "4")],
        vec![("__name__", Equal, "time_total")],
    ];
    assert_eq!(selectors.collect::<Vec<_>>(), expected);
    assert_eq!(compile("1 + time()").selectors().count(), 0);
}

#[test]
fn a_query_knows_its_outermost_comparison() {
    // A `~` marks the place right after the operator.
    for marked in [
        "x >~ 5",
        "x>=~5",
        "(a / b) >=~ on (h) c",
        "((x ==~ 1))",
        "a > b !=~ c",
        "x # 1 > 0\n <~ 5",
        r#"x{a="1 > 0"} <=~ 5"#,
        r#"x{a="λ > 日本"} >~ 5"#,
        "(a > 1) >~ (b > 2)",
        "x >~ bool 5",
        "1 <~ bool on () x",
    ] {
        let place = marked.find('~').unwrap();
        let expected = Comparison {
            after_operator: place,
            returns_bool: marked.contains("bool"),
        };
        let text = marked.replace('~', "");
        assert_eq!(
            compile(&text).outermost_comparison(),
            Some(expected),
            "{text}"
        );
        if !expected.returns_bool {
            let changed = compile(&marked.replace('~', " bool ")).outermost_comparison();
            assert!(changed.unwrap().returns_bool, "{text}");
        }
    }
    for other in [
        "rate(x[5m])",
        "a > 1 and b > 2",
        "sum(x > 5)",
        "-(x > 5)",
        "x",
        "1",
    ] {
        assert_eq!(compile(other).outermost_comparison(), None, "{other}");
    }
}

#[test]
fn a_query_knows_whether_its_rows_come_and_go() {
    let options = EngineOptions {
        parser: ParserOptions {
            experimental_functions: true,
            ..ParserOptions::default()
        },
        ..EngineOptions::default()
    };
    let drops_rows = |text: &str| CompiledQuery::new(text, options).unwrap().drops_rows();
    for text in [
        "x > 90",
        "x > 90 and p",
        "count(up == 0)",
        "x / (y > 0)",
        "avg_over_time((x > 5)[10m:1m])",
        "a unless b",
        "sum(a and b)",
        "(x > 5) > bool 1",
        "topk(3, x)",
        "sum(bottomk by (a) (3, x))",
        "limitk(3, x)",
        "limit_ratio(0.5, x)",
        r#"count_values("v", x)"#,
        "absent(up)",
        "1 - absent_over_time(up[5m])",
    ] {
        assert!(drops_rows(text), "{text}");
    }
    for text in [
        "x > bool 5",
        "sum(up == bool 0)",
        "a or b",
        r#"x{a!="b"}"#,
        "1 > bool 2",
        "rate(x[5m]) / y",
        "sum by (a) (x)",
        "count(x)",
        "absent",
    ] {
        assert!(!drops_rows(text), "{text}");
    }
}

#[test]
fn a_selector_visits_the_series_that_it_matches() {
    let selector = |text| Selector::new(text, ParserOptions::default()).unwrap();
    let bounds = TimeBounds {
        start_ms: 0,
        end_ms: 4000,
    };
    let count = |selectors: &[Selector]| {
        let mut count = 0;
        let visit = |_: LabelsRef<'_>| {
            count += 1;
            ControlFlow::Continue(())
        };
        visit_series(&data(3), selectors, bounds, &Control::default(), visit).unwrap();
        count
    };
    let (one, two) = (
        selector(r#"{instance="0"}"#),
        selector(r#"{instance!="0"}"#),
    );
    assert!(!one.matches(&[]) && two.matches(&[]));
    assert_eq!(count(&[]), 3);
    assert_eq!(count(std::slice::from_ref(&one)), 1);
    assert_eq!(count(&[one.clone(), one, two]), 4);
}

struct Away;

impl Provider for Away {
    type Query<'a> = <FixtureProvider as Provider>::Query<'a>;

    fn open(&self, _: TimeBounds, _: &Control) -> Result<Self::Query<'_>, StorageError> {
        Err(StorageError::Provider(b"away".to_vec()))
    }
}

#[test]
fn a_search_fails_like_a_query() {
    let bounds = TimeBounds {
        start_ms: 0,
        end_ms: 4000,
    };
    let control = Control::default();
    let away = |_: LabelsRef<'_>| ControlFlow::Continue(());
    let error = visit_series(&Away, &[], bounds, &control, away).unwrap_err();
    let printed = r#"Error { kind: Select, message: "away", position: None }"#;
    assert_eq!(format!("{error:?}"), printed);
    assert_eq!(
        (error.kind(), error.message()),
        (ErrorKind::Select, &b"away"[..])
    );

    let panics = |_: LabelsRef<'_>| panic!("the visitor");
    let error = visit_series(&data(1), &[], bounds, &control, panics).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Internal);
}

#[test]
fn a_time_in_milliseconds_is_exact() {
    for time_ms in [0, 1, 1999, -1, -2001, i64::MAX, i64::MIN] {
        let time = Timestamp::from_unix_milliseconds(time_ms);
        assert!(time.nanoseconds < 1_000_000_000);
        assert_eq!(time.unix_milliseconds(), time_ms);
    }
}

#[test]
fn a_duration_has_the_units_of_promql() {
    for (text, seconds) in [
        ("1h30m", Some(5400)),
        ("0", Some(0)),
        ("1.5h", None),
        ("", None),
    ] {
        assert_eq!(
            parse_duration(text.as_bytes()),
            seconds.map(Duration::from_secs)
        );
    }
}
