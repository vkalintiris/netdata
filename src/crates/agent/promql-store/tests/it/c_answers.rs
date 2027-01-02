// SPDX-License-Identifier: GPL-3.0-or-later
//! Requests of the PromQL API over a small host, with the answers of the C daemon for the same data.
//!
//! The answers in `fixtures/` were recorded from the C daemon of revision 5e09cda807: a child sent it the host of
//! `scenario.json` over the streaming protocol (`BEGIN2`, `SET2`, `END2`), and each request went to
//! `/host/fixture-host/api/v1/...`. `live.json` has the answers while the child was connected, and `archived.json` those
//! that differ after a restart of the daemon.

use std::sync::Arc;

use crate::daemon::{ChartData, Daemon, DimensionData, Meta, ask, define, feed, settings};
use nd_base::{Algorithm, DbMode, Seconds};
use nd_model::{LabelSource, collect::Now};
use nd_model_test::{Cases, close, differences};
use nd_promql::{Api, Endpoint};
use nd_promql_store::{Contexts, Samples};
use serde_json::Value;

struct Scenario {
    guid: String,
    host: String,
    labels: Vec<(String, String)>,
    end: Seconds,
    charts: Vec<ChartData>,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn pairs(value: &Value) -> Vec<(String, String)> {
    let all = value.as_array().unwrap().iter();
    all.map(|pair| (text(&pair[0]), text(&pair[1]))).collect()
}

fn times(value: &Value) -> Vec<Seconds> {
    let all = value.as_array().unwrap().iter();
    all.map(|time| time.as_i64().unwrap()).collect()
}

fn scenario() -> Scenario {
    let all: Value = serde_json::from_str(include_str!("../fixtures/scenario.json")).unwrap();
    let dimension = |d: &Value| DimensionData {
        id: text(&d["id"]),
        name: text(&d["name"]),
        algorithm: match d["algorithm"].as_str().unwrap() {
            "incremental" => Algorithm::Incremental,
            _ => Algorithm::Absolute,
        },
        hidden: d["options"] == "hidden",
        values: d["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::as_f64)
            .collect(),
        resets: times(&d["resets"]),
    };
    let chart = |c: &Value| ChartData {
        id: text(&c["id"]),
        name: text(&c["name"]),
        context: text(&c["context"]),
        title: text(&c["title"]),
        units: text(&c["units"]),
        family: text(&c["family"]),
        every: c["every"].as_u64().unwrap() as u32,
        labels: pairs(&c["labels"]),
        obsolete: c["id"].as_str().unwrap().starts_with("gone."),
        times: times(&c["times"]),
        dimensions: c["dims"]
            .as_array()
            .unwrap()
            .iter()
            .map(dimension)
            .collect(),
    };
    Scenario {
        guid: text(&all["guid"]),
        host: text(&all["host"]),
        labels: pairs(&all["labels"]),
        end: all["end"].as_i64().unwrap(),
        charts: all["charts"]
            .as_array()
            .unwrap()
            .iter()
            .map(chart)
            .collect(),
    }
}

fn collect(daemon: &Daemon, scenario: &Scenario, mode: DbMode) {
    let now = scenario.end;
    let host = daemon.host(&scenario.guid, &scenario.host, mode, now);
    host.change_labels(|labels| {
        for (name, value) in &scenario.labels {
            labels.set(name, value, LabelSource::CONFIG);
        }
        // Those that the daemon gives to each child.
        labels.set("_hostname", &scenario.host, LabelSource::AUTO);
        labels.set("_is_ephemeral", "false", LabelSource::AUTO);
        labels.set("_os", "linux", LabelSource::AUTO);
    });
    let arrived = Now::read().since_boot;
    let charts: Vec<_> = scenario
        .charts
        .iter()
        .map(|data| (data, define(&host, data, now)))
        .collect();
    for (data, (chart, dimensions)) in &charts {
        feed(chart, dimensions, data, 0..data.times.len(), arrived);
    }
    for (data, (chart, _)) in &charts {
        if data.obsolete {
            chart.set_obsolete(now);
        }
    }
    daemon.tick(now);
}

fn answer(api: &Api<Contexts, Samples>, guid: &str, url: &str) -> (u16, Value) {
    let path = url.split('?').next().unwrap();
    let command = path.strip_prefix("/api/v1/").unwrap();
    let command = command.split('/').next().unwrap();
    let endpoint = match command {
        "query" => Endpoint::Query,
        "query_range" => Endpoint::QueryRange,
        "labels" => Endpoint::Labels,
        "label" => Endpoint::LabelValues,
        "series" => Endpoint::Series,
        _ => Endpoint::Metadata,
    };
    ask(api, guid, endpoint, url)
}

/// Numbers in texts may differ in their last digits.
fn is_near(_: &str, c: &Value, ours: &Value) -> bool {
    let number = |value: &Value| value.as_str()?.parse::<f64>().ok();
    match (number(c), number(ours)) {
        (Some(c), Some(ours)) => close(c, ours, 1e-9, 1e-9),
        _ => false,
    }
}

fn compare(daemon: &Daemon, guid: &str, expected: &[(String, u16, Value)]) {
    let api = Api::new(daemon.catalogue(), daemon.samples(), settings(false));
    let mut cases = Cases::default();
    for (url, status, body) in expected {
        let (got_status, got) = answer(&api, guid, url);
        let mut wrong = differences(body, &got, is_near);
        if got_status != *status {
            wrong.push(format!("status: C {status}, ours {got_status}"));
        }
        cases.add(url, wrong);
    }
    cases.end();
}

fn recorded(text: &str) -> Vec<(String, u16, Value)> {
    let all: Value = serde_json::from_str(text).unwrap();
    let all = all.as_object().unwrap().iter();
    all.map(|(url, a)| (url.clone(), a[0].as_u64().unwrap() as u16, a[1].clone()))
        .collect()
}

/// The C daemon names a chart that it loaded from its database without the type: `cpu_fancy` in place of
/// `temp.cpu_fancy`. Here the name stays what it was.
const CHART_NAME_BUG: &str = "netdata_chart_name%3D%22temp.cpu_fancy%22";

#[test]
fn answers_are_those_of_the_c_daemon_before_and_after_a_restart() {
    let scenario = scenario();
    let directory = tempfile::tempdir().unwrap();
    let daemon = Daemon::new(
        directory.path().to_owned(),
        Arc::new(Meta::default()),
        scenario.end,
    );
    collect(&daemon, &scenario, DbMode::DbEngine);
    let live = recorded(include_str!("../fixtures/live.json"));
    compare(&daemon, &scenario.guid, &live);

    let daemon = daemon.restart(scenario.end);
    let changed = recorded(include_str!("../fixtures/archived.json"));
    let archived: Vec<_> = live
        .into_iter()
        .filter(|(url, ..)| !url.contains(CHART_NAME_BUG))
        .map(|before| {
            let after = changed.iter().find(|(url, ..)| *url == before.0);
            let (url, status, body) = after.cloned().unwrap_or(before);
            let text = body
                .to_string()
                .replace("\"cpu_fancy\"", "\"temp.cpu_fancy\"");
            let mut body: Value = serde_json::from_str(&text).unwrap();
            // Values of a label are sorted, and the full name sorts elsewhere.
            if url.starts_with("/api/v1/label/netdata_chart_name/")
                && let Some(names) = body["data"].as_array_mut()
            {
                names.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            }
            (url, status, body)
        })
        .collect();
    compare(&daemon, &scenario.guid, &archived);
}

/// The C daemon gives the same answers for a host in memory: its ring keeps the same numbers.
#[test]
fn a_host_in_memory_gives_the_same_answers() {
    let scenario = scenario();
    for mode in [DbMode::Ram, DbMode::Alloc] {
        let directory = tempfile::tempdir().unwrap();
        let meta = Arc::new(Meta::default());
        let mut daemon = Daemon::new(directory.path().to_owned(), meta, scenario.end);
        collect(&daemon, &scenario, mode);
        let live = recorded(include_str!("../fixtures/live.json"));
        compare(&daemon, &scenario.guid, &live);
        // a daemon without an engine on disk
        daemon.with_disk = false;
        compare(&daemon, &scenario.guid, &live);
    }
}

#[test]
fn a_host_that_keeps_nothing_has_no_samples() {
    let scenario = scenario();
    let directory = tempfile::tempdir().unwrap();
    let meta = Arc::new(Meta::default());
    let daemon = Daemon::new(directory.path().to_owned(), meta, scenario.end);
    collect(&daemon, &scenario, DbMode::None);
    let api = Api::new(daemon.catalogue(), daemon.samples(), settings(false));
    let url = format!("/api/v1/query?query=fix_temp&time={}", scenario.end);
    let (status, body) = answer(&api, &scenario.guid, &url);
    assert_eq!(
        (status, &body["data"]["result"]),
        (200, &Value::Array(Vec::new()))
    );
}
