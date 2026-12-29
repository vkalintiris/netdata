// SPDX-License-Identifier: GPL-3.0-or-later
//! How long a series that stops is still answered, compared with the C daemon.
//!
//! `fixtures/stops.json` was recorded from the C daemon of revision 5e09cda807 in real time. Three children, whose
//! samples the parent kept with the engine and in memory (`ram`, `alloc`), each sent ten charts (`BEGIN2`, `SET2`,
//! `END2`), at intervals of 1 and 10 seconds: one that stays, one that stops after second 30, two with a gap of 10 and
//! of 60 seconds from there, and one that says it is obsolete and stops. The value of a sample is its second. Each second
//! an instant query at that second was made, and range queries after the seconds 45, 85 and 140.
//!
//! The daemon takes a silence of 32 seconds (of 50 at intervals of 10) as the end of a chart, and only then answers
//! nothing after the last sample. So this depends on the time that passed since a sample arrived.

mod common;

use std::{collections::BTreeMap, sync::Arc};

use common::{ChartData, Daemon, DimensionData, Meta, define, feed};
use nd_base::{Algorithm, DbMode, Seconds};
use nd_model::collect::Now;
use nd_promql::{Api, Data, Endpoint, Method, Request, Settings};
use netdata_promql_engine::{
    CompiledQuery, EngineOptions, QueryTime, Timestamp, Value as Answer, storage::Control,
};
use serde_json::Value;

const FIRST: Seconds = 1_790_000_000;
const STOP: Seconds = 30;
const MODES: [(&str, DbMode); 3] = [
    ("dbengine", DbMode::DbEngine),
    ("ram", DbMode::Ram),
    ("alloc", DbMode::Alloc),
];
const KINDS: [&str; 5] = ["live", "stop", "gap10", "gap60", "obs"];

/// Values by chart.
type Instant = BTreeMap<String, f64>;
/// Samples by chart, as seconds and values.
type Range = BTreeMap<String, Vec<(Seconds, f64)>>;

/// The same but for the last digits: the two daemons read the number that they store from different texts.
fn close(one: f64, other: f64) -> bool {
    (one - other).abs() <= 1e-9 * one.abs().max(1.0)
}

fn guid(mode: usize) -> String {
    format!("5a1d2c3b-4e5f-4a6b-8c7d-9e0f1a2b3c4{mode}")
}

fn sends(kind: &str, second: Seconds) -> bool {
    match kind {
        "live" => true,
        "stop" | "obs" => second <= STOP,
        "gap10" => !(STOP + 1..=STOP + 10).contains(&second),
        _ => !(STOP + 1..=STOP + 60).contains(&second),
    }
}

/// The daemon as it is after the second `now`, with what was sent until then.
fn daemon_at(now: Seconds) -> (tempfile::TempDir, Daemon) {
    let directory = tempfile::tempdir().unwrap();
    let meta = Arc::new(Meta::default());
    let daemon = Daemon::new(directory.path().to_owned(), meta, FIRST);
    let since_boot = Now::read().since_boot;
    for (number, (name, mode)) in MODES.iter().enumerate() {
        let host = daemon.host(&guid(number), name, *mode, FIRST);
        for every in [1, 10] {
            for kind in KINDS {
                let seconds: Vec<Seconds> = (1..=now)
                    .filter(|&s| s % every == 0 && sends(kind, s))
                    .collect();
                let data = ChartData {
                    id: format!("{kind}.e{every}"),
                    name: String::new(),
                    context: "stops.c".to_owned(),
                    title: "T".to_owned(),
                    units: "x".to_owned(),
                    family: "f".to_owned(),
                    every: every as u32,
                    labels: Vec::new(),
                    obsolete: false,
                    times: seconds.iter().map(|s| FIRST + s).collect(),
                    dimensions: vec![DimensionData {
                        id: "v".to_owned(),
                        name: "v".to_owned(),
                        algorithm: Algorithm::Absolute,
                        hidden: false,
                        values: seconds.iter().map(|&s| Some(s as f64)).collect(),
                        resets: Vec::new(),
                    }],
                };
                let (chart, dimensions) = define(&host, &data, FIRST);
                for (at, second) in seconds.iter().enumerate() {
                    feed(
                        &chart,
                        &dimensions,
                        &data,
                        at..at + 1,
                        since_boot - (now - second),
                    );
                }
                if kind == "obs" && now > STOP {
                    chart.set_obsolete(FIRST + STOP + 1);
                }
            }
        }
    }
    daemon.tick(FIRST + now);
    (directory, daemon)
}

fn settings() -> Settings {
    Settings {
        lookback_ms: 300_000,
        subquery_step_ms: 60_000,
        experimental_functions: false,
        binary_fill_modifiers: false,
        extended_range_selectors: false,
        start_timestamps: false,
        delayed_name_removal: false,
        pin_window_pages: false,
    }
}

const SELECTOR: &str = "%7Bnetdata_context%3D%22stops.c%22%7D";

fn result(daemon: &Daemon, mode: usize, endpoint: Endpoint, url: &str) -> Vec<Value> {
    let api = Api::new(daemon.catalogue(), daemon.samples(), settings());
    let guid = guid(mode);
    let response = api.handle(
        &Request {
            endpoint,
            method: Method::Get,
            url: url.as_bytes(),
            content_type: b"",
            body: b"",
            host: Some(guid.as_bytes()),
            tiers: 3,
            timeout: None,
        },
        None,
    );
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(response.status, 200, "{body}");
    body["data"]["result"].as_array().unwrap().clone()
}

fn chart(series: &Value) -> String {
    series["metric"]["netdata_chart_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn number(value: &Value) -> f64 {
    value.as_str().unwrap().parse().unwrap()
}

fn instant(daemon: &Daemon, mode: usize, second: Seconds) -> Instant {
    let url = format!("/api/v1/query?query={SELECTOR}&time={}", FIRST + second);
    let all = result(daemon, mode, Endpoint::Query, &url);
    all.iter()
        .map(|s| (chart(s), number(&s["value"][1])))
        .collect()
}

/// The same as an alert rule sees it.
fn rule(daemon: &Daemon, mode: usize, second: Seconds) -> Instant {
    let (catalogue, samples) = (daemon.catalogue(), daemon.samples());
    let guid = guid(mode);
    let read = |asked: &[u8]| asked == guid.as_bytes();
    let view = Data::new(&catalogue, &samples, &read, false);
    let query = CompiledQuery::new("{netdata_context=\"stops.c\"}", EngineOptions::default());
    let time = QueryTime::Instant(Timestamp::from_unix_milliseconds((FIRST + second) * 1000));
    let answer = query
        .unwrap()
        .evaluate(&view, time, &Control::default())
        .unwrap();
    let Answer::Vector(all) = answer.value else {
        panic!("no vector");
    };
    let row = |s: &netdata_promql_engine::AnswerSeries| {
        let chart = s.labels.get("netdata_chart_id").unwrap();
        (
            String::from_utf8_lossy(chart).into_owned(),
            s.floats[0].value,
        )
    };
    all.iter().map(row).collect()
}

fn range(daemon: &Daemon, mode: usize, last: Seconds) -> Range {
    let url = format!(
        "/api/v1/query_range?query={SELECTOR}&start={FIRST}&end={}&step=1",
        FIRST + last
    );
    let all = result(daemon, mode, Endpoint::QueryRange, &url);
    let sample = |v: &Value| (v[0].as_i64().unwrap() - FIRST, number(&v[1]));
    all.iter()
        .map(|s| {
            (
                chart(s),
                s["values"].as_array().unwrap().iter().map(sample).collect(),
            )
        })
        .collect()
}

#[test]
fn a_series_that_stops_is_answered_as_long_as_by_the_c_daemon() {
    let recorded: Value = serde_json::from_str(include_str!("fixtures/stops.json")).unwrap();
    let observed: BTreeMap<String, Vec<Instant>> =
        serde_json::from_value(recorded["observed"].clone()).unwrap();
    let ranges: BTreeMap<String, BTreeMap<String, Range>> =
        serde_json::from_value(recorded["ranges"].clone()).unwrap();

    let mut wrong = Vec::new();
    // The seconds around each change of an answer, and some between them.
    let seconds: Vec<Seconds> = (1..=140)
        .filter(|&s| {
            let changes = |all: &Vec<Instant>| {
                let keys = |at: Seconds| all[at.clamp(0, 140) as usize].keys().collect::<Vec<_>>();
                (s - 2..=s + 2).any(|at| keys(at) != keys(s))
            };
            s % 10 == 5 || observed.values().any(changes)
        })
        .collect();
    for second in seconds {
        let (_directory, daemon) = daemon_at(second);
        for (number, (name, _)) in MODES.iter().enumerate() {
            let ours = instant(&daemon, number, second);
            assert_eq!(ours, rule(&daemon, number, second), "{name} at {second}");
            // Arrivals count in whole seconds, so a chart may end one second apart.
            let near = (second - 1..=(second + 1).min(140)).any(|at| {
                let theirs = &observed[*name][at as usize];
                theirs.keys().eq(ours.keys())
            });
            let theirs = &observed[*name][second as usize];
            let values = ours
                .iter()
                .all(|(k, v)| theirs.get(k).is_none_or(|&w| close(*v, w)));
            if !near || !values {
                wrong.push(format!(
                    "{name} at {second}:\n  C    {theirs:?}\n  ours {ours:?}"
                ));
            }
            if let Some(theirs) = ranges[*name].get(&second.to_string()) {
                let ours = range(&daemon, number, second);
                let alike = |k: &&String| match (ours.get(*k), theirs.get(*k)) {
                    (Some(a), Some(b)) => {
                        a.len() == b.len()
                            && a.iter().zip(b).all(|(a, b)| a.0 == b.0 && close(a.1, b.1))
                    }
                    _ => false,
                };
                let differ: Vec<_> = ours
                    .keys()
                    .chain(theirs.keys())
                    .filter(|k| !alike(k))
                    .collect();
                if !differ.is_empty() {
                    let differ: Vec<_> = differ
                        .into_iter()
                        .map(|k| {
                            format!(
                                "{k}\n    C    {:?}\n    ours {:?}",
                                theirs.get(k),
                                ours.get(k)
                            )
                        })
                        .collect();
                    wrong.push(format!(
                        "{name} range after {second}:\n  {}",
                        differ.join("\n  ")
                    ));
                }
            }
        }
    }
    let count = wrong.len();
    wrong.truncate(12);
    assert_eq!(count, 0, "{}", wrong.join("\n"));
}
