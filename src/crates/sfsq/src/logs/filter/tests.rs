//! The query model's validation and the level table. The evaluation is
//! proven against a plain scan in `tests/logs_filter_plan.rs`.

use super::*;

fn filter(conditions: Vec<Condition>) -> LogsFilter {
    LogsFilter {
        after: 100,
        before: 200,
        conditions,
        text: None,
    }
}

fn condition(key: &str, operator: Operator) -> Condition {
    Condition {
        key: key.to_string(),
        operator,
    }
}

fn values(values: &[Option<&str>]) -> Vec<Option<String>> {
    values.iter().map(|v| v.map(str::to_string)).collect()
}

#[test]
fn a_valid_query_plans() {
    let query = LogsFilter {
        after: 100,
        before: 200,
        conditions: vec![
            condition(
                "resource.attributes.service.name",
                Operator::In(values(&[Some("a"), None])),
            ),
            condition("attributes.code", Operator::Gte("500".into())),
            condition("attributes.code", Operator::Lt("6e2".into())),
            condition("attributes.code", Operator::NotIn(values(&[Some("503")]))),
            condition("body", Operator::Contains("Time".into())),
            condition("body.user.name", Operator::Regex("a.*".into())),
            condition("level", Operator::Gte("warn".into())),
            condition("level", Operator::NotIn(values(&[Some("unknown"), None]))),
            condition(
                "trace_id",
                Operator::In(values(&[Some("0123456789abcdefABCDEF0123456789")])),
            ),
            condition("span_id", Operator::In(values(&[Some("0123456789abcdef")]))),
            condition("scope.name", Operator::In(values(&[Some("")]))),
            condition("severity_number", Operator::Gt("1.5".into())),
        ],
        text: Some(Text {
            value: "timeout".into(),
            matching: TextMatch::Contains,
            scope: TextScope::Body,
        }),
    };
    let plan = query.plan().unwrap();
    assert_eq!(plan.window_ns(), 100_000_000_000..200_000_000_000);
    let keys: Vec<&str> = plan.keys().collect();
    let expected: Vec<&str> = query.conditions.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(keys, expected);
}

#[test]
fn errors_name_the_offending_part() {
    let text = |value: &str| Text {
        value: value.into(),
        matching: TextMatch::Equals,
        scope: TextScope::All,
    };
    let cases: Vec<(&str, LogsFilter, At, FilterErrorCode)> = vec![
        (
            "empty window",
            LogsFilter {
                after: 200,
                before: 200,
                conditions: Vec::new(),
                text: None,
            },
            At::Window,
            FilterErrorCode::InvalidWindow,
        ),
        (
            "window out of range",
            LogsFilter {
                after: 0,
                before: i64::MAX,
                conditions: Vec::new(),
                text: None,
            },
            At::Window,
            FilterErrorCode::InvalidWindow,
        ),
        (
            "unknown key",
            filter(vec![
                condition("body", Operator::Contains("x".into())),
                condition("service.name", Operator::In(values(&[Some("a")]))),
            ]),
            At::Condition(1),
            FilterErrorCode::UnknownKey,
        ),
        (
            "bare prefix",
            filter(vec![condition(
                "attributes.",
                Operator::In(values(&[Some("a")])),
            )]),
            At::Condition(0),
            FilterErrorCode::UnknownKey,
        ),
        (
            "repeated membership",
            filter(vec![
                condition("attributes.a", Operator::In(values(&[Some("a")]))),
                condition("attributes.a", Operator::NotIn(values(&[Some("b")]))),
            ]),
            At::Condition(1),
            FilterErrorCode::RepeatedCondition,
        ),
        (
            "repeated lower bound",
            filter(vec![
                condition("attributes.a", Operator::Gt("1".into())),
                condition("attributes.a", Operator::Gte("2".into())),
            ]),
            At::Condition(1),
            FilterErrorCode::RepeatedCondition,
        ),
        (
            "no values",
            filter(vec![condition("attributes.a", Operator::In(Vec::new()))]),
            At::Condition(0),
            FilterErrorCode::NoValues,
        ),
        (
            "not a number",
            filter(vec![condition("attributes.a", Operator::Gt("abc".into()))]),
            At::Condition(0),
            FilterErrorCode::InvalidNumber,
        ),
        (
            "not finite",
            filter(vec![condition(
                "attributes.a",
                Operator::Lt("1e400".into()),
            )]),
            At::Condition(0),
            FilterErrorCode::InvalidNumber,
        ),
        (
            "bad regex",
            filter(vec![condition("attributes.a", Operator::Regex("(".into()))]),
            At::Condition(0),
            FilterErrorCode::InvalidRegex,
        ),
        (
            "empty contains",
            filter(vec![condition("body", Operator::Contains(String::new()))]),
            At::Condition(0),
            FilterErrorCode::EmptyTerm,
        ),
        (
            "trace id operator",
            filter(vec![condition(
                "trace_id",
                Operator::NotIn(values(&[Some("0123456789abcdef0123456789abcdef")])),
            )]),
            At::Condition(0),
            FilterErrorCode::OperatorNotAllowed,
        ),
        (
            "trace id length",
            filter(vec![condition(
                "trace_id",
                Operator::In(values(&[Some("0123456789abcdef")])),
            )]),
            At::Condition(0),
            FilterErrorCode::InvalidId,
        ),
        (
            "span id sign",
            filter(vec![condition(
                "span_id",
                Operator::In(values(&[Some("+123456789abcdef")])),
            )]),
            At::Condition(0),
            FilterErrorCode::InvalidId,
        ),
        (
            "span id null",
            filter(vec![condition("span_id", Operator::In(values(&[None])))]),
            At::Condition(0),
            FilterErrorCode::InvalidId,
        ),
        (
            "level name",
            filter(vec![condition(
                "level",
                Operator::In(values(&[Some("WARN")])),
            )]),
            At::Condition(0),
            FilterErrorCode::UnknownLevel,
        ),
        (
            "level bound unknown",
            filter(vec![condition("level", Operator::Gte("unknown".into()))]),
            At::Condition(0),
            FilterErrorCode::UnknownLevel,
        ),
        (
            "level contains",
            filter(vec![condition("level", Operator::Contains("w".into()))]),
            At::Condition(0),
            FilterErrorCode::OperatorNotAllowed,
        ),
        (
            "empty text",
            LogsFilter {
                text: Some(text("")),
                ..filter(Vec::new())
            },
            At::Text,
            FilterErrorCode::EmptyTerm,
        ),
    ];
    for (name, query, at, code) in cases {
        let error = query.plan().expect_err(name);
        assert_eq!((error.at, error.code), (at, code), "{name}: {error}");
    }
}

#[test]
fn levels_follow_the_number_then_the_text() {
    let numbers: Vec<(&str, Option<Level>)> = vec![
        ("0", None),
        ("1", Some(Level::Trace)),
        ("4", Some(Level::Trace)),
        ("5", Some(Level::Debug)),
        ("8", Some(Level::Debug)),
        ("9", Some(Level::Info)),
        ("12", Some(Level::Info)),
        ("13", Some(Level::Warn)),
        ("16", Some(Level::Warn)),
        ("17", Some(Level::Error)),
        ("20", Some(Level::Error)),
        ("21", Some(Level::Fatal)),
        ("24", Some(Level::Fatal)),
        ("25", None),
        ("-3", None),
        ("9.0", None),
        ("x", None),
    ];
    for (value, level) in numbers {
        assert_eq!(level_of_number(value), level, "number {value}");
    }

    let texts: Vec<(&str, Option<Level>)> = vec![
        ("trace", Some(Level::Trace)),
        ("VERBOSE", Some(Level::Trace)),
        ("dbg", Some(Level::Debug)),
        ("Debug", Some(Level::Debug)),
        ("notice", Some(Level::Info)),
        ("INFO", Some(Level::Info)),
        ("information", Some(Level::Info)),
        ("Informational", Some(Level::Info)),
        ("warn", Some(Level::Warn)),
        ("WARNING", Some(Level::Warn)),
        ("err", Some(Level::Error)),
        ("Error", Some(Level::Error)),
        ("crit", Some(Level::Fatal)),
        ("critical", Some(Level::Fatal)),
        ("ALERT", Some(Level::Fatal)),
        ("emerg", Some(Level::Fatal)),
        ("fatal", Some(Level::Fatal)),
        ("panic", Some(Level::Fatal)),
        ("severe", None),
        ("warn ", None),
        ("", None),
    ];
    for (value, level) in texts {
        assert_eq!(level_of_text(value), level, "text {value:?}");
    }
}

// The patterns and `contains` terms of a filter share the size one may have:
// each is compiled for every file read.
#[test]
fn many_patterns_take_no_more_than_one_may() {
    let many = |n: usize, operator: &dyn Fn() -> Operator| {
        let mut conditions = Vec::new();
        for i in 0..n {
            conditions.push(condition(&format!("attributes.a{i}"), operator()));
        }
        filter(conditions).plan().map(|_| ()).map_err(|e| e.code)
    };
    let large = || Operator::Regex(r"\w{200}".into());
    let small = || Operator::Regex("time.*out|refused".into());
    let long = || Operator::Contains("e".repeat(20_000));
    assert_eq!(many(1, &large), Ok(()));
    assert_eq!(many(64, &large), Err(FilterErrorCode::InvalidRegex));
    assert_eq!(many(64, &small), Ok(()));
    assert_eq!(many(1, &long), Ok(()));
    assert_eq!(many(64, &long), Err(FilterErrorCode::EmptyTerm));
}
