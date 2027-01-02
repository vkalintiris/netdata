// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries while charts are collected, removed, defined again and renamed; and the view that alert rules read.

use std::sync::Arc;

use crate::daemon::{ChartData, Daemon, DimensionData, Meta, ask, define, feed, settings};
use nd_base::{Algorithm, DbMode, Seconds};
use nd_model::{Host, collect::Now};
use nd_promql::{Api, Data, Endpoint};
use netdata_promql_engine::{
    CompiledQuery, EngineOptions, QueryTime, Timestamp, Value, storage::Control,
};

const GUID: &str = "0b9f3a52-1f0e-4f9c-9a3b-5c4d3e2f1a00";
const START: Seconds = 1_790_000_000;
const POINTS: usize = 3000;

fn chart(id: &str, context: &str, value: f64, count: usize) -> ChartData {
    ChartData {
        id: id.to_owned(),
        name: String::new(),
        context: context.to_owned(),
        title: "Fixture".to_owned(),
        units: "x".to_owned(),
        family: "f".to_owned(),
        every: 1,
        labels: vec![("kind".to_owned(), context.to_owned())],
        obsolete: false,
        times: (0..count as Seconds).map(|i| START + i).collect(),
        dimensions: vec![DimensionData {
            id: "v".to_owned(),
            name: "v".to_owned(),
            algorithm: Algorithm::Absolute,
            hidden: false,
            values: vec![Some(value); count],
            resets: Vec::new(),
        }],
    }
}

/// The body of a request that has to succeed.
fn get(
    api: &Api<nd_promql_store::Contexts, nd_promql_store::Samples>,
    endpoint: Endpoint,
    url: &str,
) -> serde_json::Value {
    let (status, body) = ask(api, GUID, endpoint, url);
    assert_eq!(status, 200, "{url}: {body}");
    body
}

fn setup(mode: DbMode) -> (tempfile::TempDir, Daemon, Arc<Host>) {
    let directory = tempfile::tempdir().unwrap();
    let meta = Arc::new(Meta::default());
    let daemon = Daemon::new(directory.path().to_owned(), meta, START);
    let host = daemon.host(GUID, "fixture", mode, START);
    (directory, daemon, host)
}

fn churn(mode: DbMode) {
    let (_directory, daemon, host) = setup(mode);
    let arrived = Now::read().since_boot;
    let stays = chart("stays.one", "fix.stays", 5.0, POINTS);
    let (kept, dimensions) = define(&host, &stays, START);
    feed(&kept, &dimensions, &stays, 0..200, arrived);
    daemon.tick(START);

    std::thread::scope(|scope| {
        // the others end with it, also when it fails
        let feeder = Arc::new(scope.spawn(|| {
            for at in (200..POINTS).step_by(10) {
                feed(&kept, &dimensions, &stays, at..at + 10, arrived);
            }
        }));
        let fed = Arc::clone(&feeder);
        scope.spawn(|| {
            let fed = fed;
            let mut round = 0;
            while !fed.is_finished() || round < 12 {
                let k = round % 4;
                let id = format!("comes.c{k}");
                let data = chart(&id, "fix.comes", f64::from(k + 10), 20);
                let (comes, dimensions) = define(&host, &data, START);
                feed(&comes, &dimensions, &data, 0..20, arrived);
                daemon.tick(START);
                let mut renamed = chart("stays.one", "fix.stays", 5.0, POINTS);
                renamed.name = format!("name{}", round % 3);
                define(&host, &renamed, START);
                if round % 2 == 0 {
                    comes.set_obsolete(START);
                }
                comes.remove();
                daemon.tick(START);
                round += 1;
            }
        });
        for _ in 0..2 {
            let fed = Arc::clone(&feeder);
            scope.spawn(|| {
                let fed = fed;
                let api = Api::new(daemon.catalogue(), daemon.samples(), settings(true));
                let mut rounds = 0;
                while !fed.is_finished() || rounds < 5 {
                    queries(&api);
                    rounds += 1;
                }
            });
        }
    });
}

fn queries(api: &Api<nd_promql_store::Contexts, nd_promql_store::Samples>) {
    // The samples that were there before stay, whatever happens to the charts.
    let url = format!(
        "/api/v1/query?query=count_over_time(fix_stays[100s])&time={}",
        START + 150
    );
    let body = get(api, Endpoint::Query, &url);
    assert_eq!(body["data"]["result"][0]["value"][1], "100", "{body}");

    let url = format!(
        "/api/v1/query_range?query=%7Bnetdata_context%3D~%22fix.*%22%7D&start={START}&end={}&step=7",
        START + 3000
    );
    let body = get(api, Endpoint::QueryRange, &url);
    for series in body["data"]["result"].as_array().unwrap() {
        let chart = series["metric"]["netdata_chart_id"].as_str().unwrap();
        let expected = match chart.strip_prefix("comes.c") {
            Some(k) => (k.parse::<u32>().unwrap() + 10).to_string(),
            None => "5".to_owned(),
        };
        for sample in series["values"].as_array().unwrap() {
            assert_eq!(sample[1], expected.as_str(), "{chart}");
        }
    }

    get(
        api,
        Endpoint::Series,
        "/api/v1/series?match[]=%7Bnetdata_context%3D~%22fix.*%22%7D",
    );
    get(api, Endpoint::Labels, "/api/v1/labels");
    get(api, Endpoint::LabelValues, "/api/v1/label/kind/values");
    get(api, Endpoint::Metadata, "/api/v1/metadata");
}

#[test]
fn queries_run_while_charts_of_the_engine_change() {
    churn(DbMode::DbEngine);
}

#[test]
fn queries_run_while_charts_in_memory_change() {
    churn(DbMode::Alloc);
}

#[test]
fn alert_rules_read_the_same_data() {
    let (_directory, daemon, host) = setup(DbMode::DbEngine);
    let data = chart("stays.one", "fix.stays", 5.0, 100);
    let (kept, dimensions) = define(&host, &data, START);
    feed(&kept, &dimensions, &data, 0..100, Now::read().since_boot);
    daemon.tick(START);

    let (catalogue, samples) = (daemon.catalogue(), daemon.samples());
    let read = |guid: &[u8]| guid == GUID.as_bytes();
    let view = Data::new(&catalogue, &samples, &read, false);
    let query =
        CompiledQuery::new("sum_over_time(fix_stays[10s])", EngineOptions::default()).unwrap();
    let time = QueryTime::Instant(Timestamp::from_unix_milliseconds((START + 50) * 1000));
    let answer = query.evaluate(&view, time, &Control::default()).unwrap();
    let Value::Vector(all) = answer.value else {
        panic!("no vector");
    };
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].floats[0].value, 50.0);
}
