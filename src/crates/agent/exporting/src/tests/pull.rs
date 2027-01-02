// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers of `/api/v1/allmetrics`.

use std::collections::BTreeMap;
use std::sync::Arc;

use nd_text::pattern::SimplePattern;

use super::*;

/// The samples of a Prometheus answer, and its comment lines.
fn exposition(text: &str) -> (Vec<String>, BTreeMap<String, (String, i64)>) {
    let mut comments = Vec::new();
    let mut samples = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('#') {
            comments.push(line.to_string());
            continue;
        }
        let (metric, rest) = match line.rsplit_once('}') {
            Some((metric, rest)) => (format!("{metric}}}"), rest.trim_start()),
            None => {
                let (metric, rest) = line.split_once(' ').unwrap();
                (metric.to_string(), rest)
            }
        };
        let (value, at) = match rest.split_once(' ') {
            Some((value, at)) => (value, at.parse().unwrap()),
            None => (rest, 0),
        };
        // C does not keep the labels of a host in one order
        let metric = match metric.split_once('{') {
            Some((name, labels)) => {
                let mut labels: Vec<&str> = labels
                    .trim_end_matches('}')
                    .trim_end_matches('"')
                    .split("\",")
                    .collect();
                labels.sort();
                format!("{name}{{{}\"}}", labels.join("\","))
            }
            None => metric,
        };
        assert!(
            samples.insert(metric, (value.to_string(), at)).is_none(),
            "{line}"
        );
    }
    comments.sort();
    (comments, samples)
}

fn config() -> Config {
    let sections = [
        section("exporting:global", &[("update every", "2")]),
        section("prometheus:exporter", &[("send charts matching", "test.*")]),
    ];
    Config::from_sections(&sections, "test box")
}

fn ask(pull: &AllMetrics, mock: &Mock, query: &[(&str, &str)], now_us: u64) -> Response {
    let request = PullRequest {
        params: query,
        client_ip: "127.0.0.1",
        now_us,
    };
    pull.answer(mock, &mock.0, request)
}

/// The number that ends the line of `samples` for the dimension, and its time.
fn sample_of(samples: &BTreeMap<String, (String, i64)>, id: &str) -> (f64, i64) {
    let chart = match id {
        "d1" | "d-2" => "gauge",
        "r1" | "r2" => "rate",
        _ => "hetero",
    };
    let names: &[&str] = match id {
        "d1" => &["dim one", "d1"],
        "d-2" => &["d.two", "d-2"],
        "inc" => &["in c", "inc", "in_c"],
        "r1" => &["r1"],
        "r2" => &["r2"],
        "abs" => &["abs"],
        "scaled" => &["scaled"],
        _ => &["flt"],
    };
    let (_, (value, at)) = samples
        .iter()
        .find(|(metric, _)| {
            metric.contains(chart)
                && names.iter().any(|n| {
                    metric.contains(&format!("dimension=\"{n}\""))
                        || metric.contains(&format!("_{n}{{"))
                        || metric.contains(&format!("_{n}_total{{"))
                })
        })
        .unwrap();
    (value.parse().unwrap(), *at)
}

#[test]
fn prometheus_answers_are_those_of_c() {
    type Query = &'static [(&'static str, &'static str)];
    let cases: [(&str, Query); 5] = [
        (
            include_str!("../../tests/fixtures/pull_prometheus.txt"),
            &[("format", "prometheus")],
        ),
        (
            include_str!("../../tests/fixtures/pull_prometheus_raw.txt"),
            &[("format", "prometheus"), ("data", "as-collected")],
        ),
        (
            include_str!("../../tests/fixtures/pull_prometheus_all_hosts.txt"),
            &[("format", "prometheus_all_hosts"), ("variables", "yes")],
        ),
        (
            include_str!("../../tests/fixtures/pull_prometheus_sum.txt"),
            &[
                ("format", "prometheus"),
                ("data", "sum"),
                ("names", "no"),
                ("timestamps", "no"),
                ("hideunits", "yes"),
            ],
        ),
        (
            include_str!("../../tests/fixtures/pull_prometheus_oldunits.txt"),
            &[
                ("format", "prometheus"),
                ("oldunits", "yes"),
                ("prefix", "pp"),
            ],
        ),
    ];
    for (fixture, query) in cases {
        let expected = exposition(fixture);
        let now_ms = expected
            .1
            .iter()
            .find(|(metric, _)| metric.starts_with("netdata_info"))
            .map(|(_, (_, at))| *at)
            .unwrap();
        // without timestamps any time will do
        let now_us = if now_ms == 0 {
            1_000_000_000
        } else {
            now_ms as u64 * 1000
        };
        let collected = query.contains(&("data", "as-collected"));
        let mut mock = source(|id| {
            let (value, at) = sample_of(&expected.1, id);
            if collected {
                // C sends the scaled value of floats only
                let value = if id == "flt" { value * 10.0 } else { value };
                (value, at as u64 * 1000, f64::NAN)
            } else {
                (0.0, now_us, value)
            }
        });
        // C takes `data=` for the name only and answers the configured average under `_sum`; a sum is computed here, and
        // it covers the two seconds of the first scrape
        if query.contains(&("data", "sum")) {
            for chart in &mut mock.0.charts {
                for d in &mut chart.dimensions {
                    d.metric = Arc::new(Constant(d.stored / 2.0));
                }
            }
        }
        let pull = AllMetrics::new(config().prometheus, "/nonexistent");
        let answer = ask(&pull, &mock, query, now_us);
        assert_eq!(answer.status, 200);
        assert_eq!(answer.content_type, ContentType::Prometheus);
        let got = exposition(std::str::from_utf8(&answer.body).unwrap());
        assert_eq!(got, expected, "{query:?}");
    }
}

#[test]
fn a_filter_takes_the_place_of_the_configured_charts() {
    let mock = source(|_| (1.0, 1_000_000_000, 1.0));
    let mut config = config().prometheus;
    config.charts = SimplePattern::words("none");
    let pull = AllMetrics::new(config, "/nonexistent");
    let lines = |query: &[(&str, &str)]| {
        let answer = ask(&pull, &mock, query, 1_000_000_000);
        let text = String::from_utf8(answer.body).unwrap();
        text.lines()
            .filter(|l| l.starts_with("netdata_") && !l.starts_with("netdata_info"))
            .count()
    };
    assert_eq!(lines(&[("format", "prometheus")]), 0);
    assert!(lines(&[("format", "prometheus"), ("filter", "test.*")]) > 0);
}

#[test]
fn shell_and_json_answers_are_those_of_c() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pull_json.txt")).unwrap();
    let stored = |id: &str| {
        let charts = expected.as_object().unwrap().values();
        charts
            .filter_map(|c| c["dimensions"][id]["value"].as_f64())
            .next()
            .unwrap()
    };
    let mock = source(|id| (1.0, 1_798_570_785_000_000, stored(id)));
    let pull = AllMetrics::new(config().prometheus, "/nonexistent");

    let shell = ask(&pull, &mock, &[("filter", "test.*")], 0);
    assert_eq!(shell.content_type, ContentType::Text);
    let got = String::from_utf8(shell.body).unwrap();
    assert_eq!(got, include_str!("../../tests/fixtures/pull_shell.txt"));

    let answer = ask(&pull, &mock, &[("format", "json"), ("filter", "test.*")], 0);
    assert_eq!(answer.content_type, ContentType::Json);
    let mut got: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    for chart in got.as_object_mut().unwrap().values_mut() {
        // the mock has no real retention
        chart["last_updated"] = expected["test.gauge"]["last_updated"].clone();
    }
    assert_eq!(got, expected);
}

#[test]
fn an_unknown_format_is_refused() {
    let mock = source(|_| (1.0, 1_000_000_000, 1.0));
    let pull = AllMetrics::new(config().prometheus, "/nonexistent");
    let unknown = ask(&pull, &mock, &[("format", "xml")], 0);
    assert_eq!(unknown.status, 400);
}
