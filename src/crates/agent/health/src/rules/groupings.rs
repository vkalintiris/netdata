// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of time groupings that alerts have of their own, against those of the queries. A name that the queries do
//! not know would become "average" in [`Config`](super::Config) without a word.

use std::collections::BTreeSet;

use nd_query::{Method, TimeGrouping};
use netdata_health_engine::definition::{Item, Lookup, read_file};
use netdata_health_engine::rule::Repeat;
use serde_json::Value;

/// The `lookup` of an alert that names the grouping, if the alert parser takes the name.
fn lookup(name: &str) -> Option<Lookup> {
    let text = format!("alarm: a\n on: c\n lookup: {name} -1m\n every: 1s\n");
    let items = read_file(text.as_bytes(), b"test.conf", Repeat::default());
    if items.iter().any(|item| matches!(item, Item::Problem(_))) {
        return None;
    }
    items.into_iter().find_map(|item| match item {
        Item::Rule(rule) => Some(rule.lookup),
        Item::Problem(_) => None,
    })
}

#[test]
fn alerts_take_every_name_of_a_query() {
    for &(name, grouping) in TimeGrouping::NAMES {
        let lookup = lookup(name).unwrap_or_else(|| panic!("alerts refuse {name}"));
        assert_eq!(
            TimeGrouping::from_name(lookup.group.name()),
            Some(grouping),
            "{name}"
        );
        assert_eq!(
            lookup.group.has_condition(),
            grouping.is_condition(),
            "{name}"
        );
        // a number that the rule leaves out is that of the grouping
        if !grouping.is_condition() && !lookup.operand.is_nan() {
            let (Method::TrimmedMean(n) | Method::Median(n) | Method::Percentile(n)) =
                grouping.traits().method
            else {
                panic!("{name} takes no percentage, alerts give it one");
            };
            assert_eq!(lookup.operand, n, "{name}");
        }
    }
}

/// The list of the alert parser is private, so it is read from its source.
#[test]
fn queries_know_every_name_of_an_alert() {
    let source = include_str!("../../../../health-engine/src/definition/lookup.rs");
    let (_, list) = source
        .split_once("const TIME_GROUPS: &[&[&str]] = &[")
        .unwrap();
    let (list, _) = list.split_once("\n];").unwrap();
    let names: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
    assert!(names.len() >= 40, "{names:?}");
    for name in names {
        assert!(TimeGrouping::from_name(name).is_some(), "{name}");
    }
}

/// The groupings that the configuration page offers, one of each method.
#[test]
fn the_alert_page_offers_every_method() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../../health/schema.d/health%3Aalert%3Aprototype.json"
    ))
    .unwrap();
    let mut lists = Vec::new();
    collect(&schema, &mut lists);
    let offered = lists
        .into_iter()
        .find(|list| list.contains("percentage-of-time"))
        .unwrap();
    let methods: Vec<_> = offered
        .iter()
        .map(|name| {
            let grouping = TimeGrouping::from_name(name).unwrap_or_else(|| panic!("{name}"));
            std::mem::discriminant(&grouping.traits().method)
        })
        .collect();
    for &(name, grouping) in TimeGrouping::NAMES {
        let method = std::mem::discriminant(&grouping.traits().method);
        assert!(methods.contains(&method), "{name} is not offered");
    }
}

/// The values of each `oneOf` list.
fn collect(value: &Value, lists: &mut Vec<BTreeSet<String>>) {
    if let Some(choices) = value.get("oneOf").and_then(Value::as_array) {
        let names = choices.iter().filter_map(|c| c.get("const")?.as_str());
        lists.push(names.map(String::from).collect());
    }
    match value {
        Value::Object(map) => map.values().for_each(|v| collect(v, lists)),
        Value::Array(items) => items.iter().for_each(|v| collect(v, lists)),
        _ => {}
    }
}
