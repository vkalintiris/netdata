// SPDX-License-Identifier: GPL-3.0-or-later
//! The encoders against what the C daemon sent and answered for the same data.
//!
//! The files of `fixtures/` were captured from a C daemon (revision 5e09cda807) that collected from a plugin with the
//! charts of [`source`], exported them to local listeners (graphite, json, opentsdb and remote write, `update every`
//! 2, `send charts matching = test.*`) and answered `/api/v1/allmetrics`. Each file is one batch, request or answer,
//! unchanged. The values that changed with time are read from the file and given to the mock as its data.

use std::collections::BTreeMap;
use std::sync::Arc;

use nd_base::{Algorithm, Seconds, SnFlags, StoragePoint};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use nd_text::pattern::{PrefixMode, Separators, SimplePattern};
use prost::Message;

use crate::remote_write::WriteRequest;
use crate::send::request_header;
use crate::*;

const VERSION: &str = "v2.13.0-2773-g5e09cda807";

/// A metric with the same value at every second.
struct Constant(f64);

struct Points {
    next: Seconds,
    last: Seconds,
    value: f64,
}

impl Cursor for Points {
    fn next(&mut self) -> Option<StoragePoint> {
        if self.next > self.last {
            return None;
        }
        self.next += 1;
        Some(StoragePoint {
            sum: self.value,
            count: 1,
            flags: SnFlags::DEFAULT,
            ..StoragePoint::GAP
        })
    }
    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.last
    }
}

impl Metric for Constant {
    fn id(&self) -> uuid::Uuid {
        uuid::Uuid::nil()
    }
    fn retention(&self) -> Option<Retention> {
        Some(Retention {
            first: 1,
            last: Seconds::MAX,
        })
    }
    fn update_every(&self) -> u32 {
        1
    }
    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        unimplemented!("exporting does not collect")
    }
    fn query(&self, after: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        Box::new(Points {
            next: after,
            last: before,
            value: self.0,
        })
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

#[derive(Clone)]
struct MockDimension {
    id: &'static str,
    name: &'static str,
    algorithm: Algorithm,
    multiplier: i32,
    divisor: i32,
    collected: Collected,
    collected_time: u64,
    stored: f64,
    metric: Arc<Constant>,
}

#[derive(Clone)]
struct MockChart {
    id: &'static str,
    name: &'static str,
    family: &'static str,
    context: &'static str,
    units: &'static str,
    title: &'static str,
    labels: Vec<(&'static str, &'static str)>,
    dimensions: Vec<MockDimension>,
}

#[derive(Clone)]
struct MockHost {
    charts: Vec<MockChart>,
}

struct Mock(MockHost);

impl Source for Mock {
    type Host = MockHost;
    fn hosts(&self) -> Vec<MockHost> {
        vec![self.0.clone()]
    }
}

fn configured<'a>(name: &'a str, value: &'a str) -> Label<'a> {
    Label {
        name,
        value,
        configured: true,
        automatic: false,
    }
}

impl Host for MockHost {
    type Chart = MockChart;
    fn info(&self) -> HostInfo<'_> {
        HostInfo {
            hostname: "test box",
            program_name: "netdata",
            program_version: VERSION,
            machine_guid: "guid",
            is_localhost: true,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        visit(configured("_is_ephemeral", "false"));
        visit(configured("place", "lab 1: a_b"));
        visit(configured("uni", "café:x"));
    }
    fn variables(&self) -> Vec<(String, f64)> {
        vec![("my_var.x".into(), 42.5)]
    }
    fn charts(&self) -> Vec<MockChart> {
        self.charts.clone()
    }
}

impl Chart for MockChart {
    type Dimension = MockDimension;
    fn info(&self) -> ChartInfo<'_> {
        ChartInfo {
            id: self.id,
            name: self.name,
            type_id: "test",
            family: self.family,
            context: self.context,
            units: self.units,
            title: self.title,
            module: "",
            update_every: 1,
            obsolete: false,
            hidden: false,
            memory_none: false,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        for (name, value) in &self.labels {
            visit(configured(name, value));
        }
    }
    fn dimensions(&self) -> Vec<MockDimension> {
        self.dimensions.clone()
    }
}

impl Dimension for MockDimension {
    fn info(&self) -> DimensionInfo<'_> {
        DimensionInfo {
            id: self.id,
            name: self.name,
            algorithm: self.algorithm,
            multiplier: self.multiplier,
            divisor: self.divisor,
            float: matches!(self.collected, Collected::Float(_)),
            hidden: false,
            obsolete: false,
        }
    }
    fn latest(&self) -> Latest {
        Latest {
            collected: self.collected,
            collected_time: self.collected_time,
            stored: self.stored,
        }
    }
    fn metric(&self) -> Option<&dyn Metric> {
        Some(self.metric.as_ref())
    }
}

/// The last collected value, the time of collection in microseconds, the stored value.
type Data = (f64, u64, f64);

/// The charts of the plugin; `data` is asked by the id of the dimension.
fn source(data: impl Fn(&str) -> Data) -> Mock {
    use Algorithm::{Absolute, Incremental};
    let dimension = |id: &'static str, name, algorithm, multiplier, divisor| {
        let (collected, collected_time, stored) = data(id);
        MockDimension {
            id,
            name,
            algorithm,
            multiplier,
            divisor,
            collected: if id == "flt" {
                Collected::Float(collected)
            } else {
                Collected::Integer(collected as i64)
            },
            collected_time,
            stored,
            metric: Arc::new(Constant(stored)),
        }
    };
    Mock(MockHost {
        charts: vec![
            MockChart {
                id: "test.gauge",
                name: "test.my_gauge",
                family: "fam one",
                context: "test.gauges",
                units: "percentage",
                title: "A 'gauge' / title",
                labels: vec![
                    ("_hidden", "no"),
                    ("room.no", "a b:c:d"),
                    ("unicode", "café 1"),
                ],
                dimensions: vec![
                    dimension("d1", "dim one", Absolute, 1, 1),
                    dimension("d-2", "d.two", Absolute, 1, 1),
                ],
            },
            MockChart {
                id: "test.rate",
                name: "test.rate",
                family: "rates",
                context: "test.rates",
                units: "KiB/s",
                title: "A rate",
                labels: Vec::new(),
                dimensions: vec![
                    dimension("r1", "r1", Incremental, 1, 1),
                    dimension("r2", "r2", Incremental, 8, 1000),
                ],
            },
            MockChart {
                id: "test.hetero",
                name: "test.hetero",
                family: "mix",
                context: "test.hetero-context",
                units: "things",
                title: "Mixed",
                labels: Vec::new(),
                dimensions: vec![
                    dimension("abs", "abs", Absolute, 1, 1),
                    dimension("inc", "in c", Incremental, 1, 1),
                    dimension("scaled", "scaled", Absolute, 3, 2),
                    dimension("flt", "flt", Absolute, 1, 10),
                ],
            },
        ],
    })
}

/// The dimension that C names `name` (by id or by name, sanitized or not).
fn id_of(name: &str) -> &'static str {
    match name {
        "d1" | "dim one" | "dim_one" => "d1",
        "d-2" | "d.two" => "d-2",
        "r1" => "r1",
        "r2" => "r2",
        "abs" => "abs",
        "inc" | "in c" | "in_c" => "inc",
        "scaled" => "scaled",
        "flt" => "flt",
        other => panic!("unknown dimension {other}"),
    }
}

fn instance(connector: &str, source: &str, extra: &[(&str, &str)]) -> Instance {
    let mut options = vec![
        ("enabled".to_string(), "yes".to_string()),
        ("data source".to_string(), source.to_string()),
        ("send charts matching".to_string(), "test.*".to_string()),
        ("update every".to_string(), "2".to_string()),
    ];
    options.extend(extra.iter().map(|(n, v)| (n.to_string(), v.to_string())));
    let section = Section {
        name: format!("{connector}:x"),
        options,
    };
    let config = Config::from_sections(&[section], "test box");
    config.instances.into_iter().next().expect("one instance")
}

/// Encodes for the time of C's batch: stored values are reported three seconds before the batch is made.
fn encode(instance: &Instance, mock: &Mock, at: Seconds, now_ms: i64) -> Vec<u8> {
    let before = at + 3;
    let window = Window {
        after: before - 2,
        before,
    };
    format_batch(instance, mock, window, now_ms).body
}

/// A Graphite or OpenTSDB telnet record as `(name, tags, value, time)`.
fn text_record(line: &str, telnet: bool) -> (String, Vec<String>, String, i64) {
    if telnet {
        let mut words = line.split(' ');
        assert_eq!(words.next(), Some("put"), "{line}");
        let name = words.next().unwrap().to_string();
        let at = words.next().unwrap().parse().unwrap();
        let value = words.next().unwrap().to_string();
        let mut tags: Vec<String> = words.map(String::from).collect();
        tags.sort();
        (name, tags, value, at)
    } else {
        // tag values may hold what is not a space
        let mut words = line.split(' ');
        let mut tags = words.next().unwrap().split(';').map(String::from);
        let name = tags.next().unwrap();
        let mut tags: Vec<String> = tags.collect();
        tags.sort();
        let value = words.next().unwrap().to_string();
        let at = words.next().unwrap().parse().unwrap();
        assert_eq!(words.next(), None, "{line}");
        (name, tags, value, at)
    }
}

/// The dimension at the end of a dotted name.
fn last_part(name: &str) -> &str {
    if name.ends_with("d.two") {
        "d.two"
    } else {
        name.rsplit('.').next().unwrap()
    }
}

fn check_text(fixture: &str, instance: &Instance, telnet: bool) {
    let parse = |text: &str| {
        let mut records: Vec<_> = text.lines().map(|l| text_record(l, telnet)).collect();
        records.sort();
        records
    };
    let expected = parse(fixture);
    assert_eq!(expected.len(), 8);
    let mock = source(|id| {
        let (value, at) = expected
            .iter()
            .find(|r| id_of(last_part(&r.0)) == id)
            .map(|r| (r.2.parse::<f64>().unwrap(), r.3))
            .unwrap();
        (value, at as u64 * 1_000_000, value)
    });
    // the sum of the two points of the window
    let mock = halve(mock, instance);
    let body = encode(instance, &mock, expected[0].3, 0);
    assert_eq!(parse(std::str::from_utf8(&body).unwrap()), expected);
}

/// A sum covers two points here, so each point holds half of what C sent.
fn halve(mut mock: Mock, instance: &Instance) -> Mock {
    if instance.source == DataSource::Sum {
        for chart in &mut mock.0.charts {
            for d in &mut chart.dimensions {
                d.metric = Arc::new(Constant(d.stored / 2.0));
            }
        }
    }
    mock
}

#[test]
fn graphite() {
    let average = instance("graphite", "average", &[]);
    check_text(
        include_str!("fixtures/graphite_average.txt"),
        &average,
        false,
    );
    let raw = instance("graphite:http", "as collected", &[]);
    check_text(include_str!("fixtures/graphite_http_raw.body"), &raw, false);
}

#[test]
fn opentsdb_telnet() {
    let raw = instance("opentsdb", "as collected", &[]);
    check_text(include_str!("fixtures/opentsdb_raw.txt"), &raw, true);
    let average = instance("opentsdb:telnet", "average", &[]);
    check_text(
        include_str!("fixtures/opentsdb_average.txt"),
        &average,
        true,
    );
}

fn json_values(text: &str) -> Vec<serde_json::Value> {
    if text.starts_with('[') {
        serde_json::from_str(text).unwrap()
    } else {
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

/// `dimension` gives the dimension of a record.
fn check_json(
    expected: Vec<serde_json::Value>,
    instance: &Instance,
    dimension: fn(&serde_json::Value) -> &str,
) {
    assert_eq!(expected.len(), 8);
    let mock = source(|id| {
        let record = expected.iter().find(|r| id_of(dimension(r)) == id).unwrap();
        let value = record["value"].as_f64().unwrap();
        (
            value,
            record["timestamp"].as_u64().unwrap() * 1_000_000,
            value,
        )
    });
    let mock = halve(mock, instance);
    let at = expected[0]["timestamp"].as_i64().unwrap();
    let body = encode(instance, &mock, at, 0);
    assert_eq!(json_values(std::str::from_utf8(&body).unwrap()), expected);
}

#[test]
fn json() {
    check_json(
        json_values(include_str!("fixtures/json_average.jsonl")),
        &instance("json", "average", &[]),
        |r| r["id"].as_str().unwrap(),
    );
    check_json(
        json_values(include_str!("fixtures/json_http_raw.body")),
        &instance("json:http", "as collected", &[]),
        |r| r["id"].as_str().unwrap(),
    );
}

#[test]
fn opentsdb_http() {
    let dimension: fn(&serde_json::Value) -> &str = |r| last_part(r["metric"].as_str().unwrap());
    check_json(
        json_values(include_str!("fixtures/opentsdb_http_sum.body")),
        &instance("opentsdb:http", "sum", &[]),
        dimension,
    );
    check_json(
        json_values(include_str!("fixtures/opentsdb_http_raw.body")),
        &instance("opentsdb:http", "as collected", &[]),
        dimension,
    );
}

/// What a MongoDB server received from the C daemon: the documents are the lines of the JSON format.
#[test]
fn mongodb_documents() {
    let insert: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/mongodb_average.json")).unwrap();
    let expected = insert["docs"].as_array().unwrap().clone();
    // the lines are those of the plaintext JSON connector
    check_json(expected, &instance("json", "average", &[]), |r| {
        r["id"].as_str().unwrap()
    });
}

#[test]
fn http_headers() {
    let header = |instance: &Instance, connected_to: &str, head: &str| {
        let length = head
            .split("Content-Length: ")
            .nth(1)
            .and_then(|l| l.split('\r').next())
            .unwrap()
            .parse()
            .unwrap();
        // C ends the authorization line with a bare line feed
        let head = head.replace("\r\n", "\n").replace('\n', "\r\n");
        assert_eq!(request_header(instance, connected_to, length), head);
    };
    let to = |port: u16| format!("127.0.0.1:{port}");
    header(
        &instance(
            "graphite:http",
            "average",
            &[
                ("destination", &to(19802)),
                ("username", "user"),
                ("password", "p@ss"),
            ],
        ),
        &to(19802),
        include_str!("fixtures/graphite_http_raw.head"),
    );
    for (connector, port, head) in [
        (
            "json:http",
            19804,
            include_str!("fixtures/json_http_raw.head"),
        ),
        (
            "opentsdb:http",
            19807,
            include_str!("fixtures/opentsdb_http_sum.head"),
        ),
        (
            "prometheus_remote_write",
            19809,
            include_str!("fixtures/remote_write_average.head"),
        ),
    ] {
        let instance = instance(connector, "average", &[("destination", &to(port))]);
        header(&instance, &to(port), head);
    }
}

type Series = (Vec<(String, String)>, String, i64);

fn series(body: &[u8]) -> Vec<Series> {
    let raw = snap::raw::Decoder::new().decompress_vec(body).unwrap();
    let request = WriteRequest::decode(raw.as_slice()).unwrap();
    let mut series: Vec<Series> = request
        .timeseries
        .into_iter()
        .map(|s| {
            let mut labels: Vec<(String, String)> =
                s.labels.into_iter().map(|l| (l.name, l.value)).collect();
            labels.sort();
            let [sample] = s.samples.as_slice() else {
                panic!("one sample")
            };
            (labels, format!("{}", sample.value), sample.timestamp)
        })
        .collect();
    series.sort();
    series
}

fn label<'a>(series: &'a Series, name: &str) -> Option<&'a str> {
    let found = series.0.iter().find(|(n, _)| n == name);
    found.map(|(_, v)| v.as_str())
}

#[test]
fn remote_write() {
    for (fixture, data_source) in [
        (
            include_bytes!("fixtures/remote_write_average.body").as_slice(),
            "average",
        ),
        (
            include_bytes!("fixtures/remote_write_raw.body").as_slice(),
            "as collected",
        ),
    ] {
        let expected = series(fixture);
        let info = expected
            .iter()
            .find(|s| label(s, "__name__") == Some("netdata_info"))
            .unwrap();
        let of = |id: &str| {
            expected
                .iter()
                .find(|s| {
                    // heterogeneous charts have the dimension in the name
                    let name = label(s, "dimension").map(str::to_string).or_else(|| {
                        let name = label(s, "__name__")?.trim_end_matches("_total");
                        ["r1", "r2", "abs", "in_c", "scaled", "flt"]
                            .iter()
                            .find(|d| name.ends_with(&format!("_{d}")))
                            .map(|d| d.to_string())
                    });
                    name.is_some_and(|n| id_of(&n) == id)
                })
                .map(|s| (s.1.parse::<f64>().unwrap(), s.2))
                .unwrap()
        };
        let mock = source(|id| {
            let (value, at) = of(id);
            (value, at as u64 * 1000, value)
        });
        let instance = instance(
            "prometheus_remote_write",
            data_source,
            &[("hostname", "remote name")],
        );
        // as collected, the samples are newer than the start of the window
        let at = of("d1").1 / 1000;
        let body = if instance.source == DataSource::AsCollected {
            let window = Window {
                after: at - 2,
                before: at,
            };
            format_batch(&instance, &mock, window, info.2).body
        } else {
            encode(&instance, &mock, at, info.2)
        };
        let mut got = series(&body);
        // C also sends the variables with the time of the batch cut to the millisecond
        for s in &mut got {
            if label(s, "__name__") == Some("netdata_my_var_x") {
                s.2 = expected
                    .iter()
                    .find(|e| label(e, "__name__") == Some("netdata_my_var_x"))
                    .unwrap()
                    .2;
            }
        }
        assert_eq!(got, expected);
    }
}

/// What the charts show is what is in the batch, unlike in C: see [`Stats`].
#[test]
fn the_count_of_metrics_is_that_of_the_written_values() {
    struct Two([MockHost; 2]);
    impl Source for Two {
        type Host = MockHost;
        fn hosts(&self) -> Vec<MockHost> {
            self.0.to_vec()
        }
    }
    let mut host = source(|_| (7.0, 1_000_000_000, 7.0)).0;
    // a dimension that has no value
    host.charts[0].dimensions[0].metric = Arc::new(Constant(f64::NAN));
    let two = Two([host.clone(), host]);
    let window = Window {
        after: 1000,
        before: 1002,
    };
    let formatted = |connector, extra: &[(&str, &str)]| {
        format_batch(&instance(connector, "average", extra), &two, window, 0)
    };

    for connector in ["graphite", "graphite:http", "opentsdb", "json"] {
        let batch = formatted(connector, &[]);
        let lines = batch.body.iter().filter(|&&c| c == b'\n').count();
        assert_eq!((batch.metrics, lines), (14, 14), "{connector}");
    }
    for connector in ["json:http", "opentsdb:http"] {
        let batch = formatted(connector, &[]);
        let records = json_values(std::str::from_utf8(&batch.body).unwrap());
        assert_eq!((batch.metrics, records.len()), (14, 14), "{connector}");
    }
    // the only one with variables: one of each host
    for (variables, count) in [("yes", 16), ("no", 14)] {
        let batch = formatted("prometheus_remote_write", &[("send variables", variables)]);
        let mut series = series(&batch.body);
        // what describes a host is no metric
        series.retain(|s| label(s, "__name__") != Some("netdata_info"));
        assert_eq!((batch.metrics, series.len()), (count, count as usize));
    }
}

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
    let option = |n: &str, v: &str| (n.to_string(), v.to_string());
    let sections = [
        Section {
            name: "exporting:global".into(),
            options: vec![option("update every", "2")],
        },
        Section {
            name: "prometheus:exporter".into(),
            options: vec![option("send charts matching", "test.*")],
        },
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
fn prometheus() {
    type Query = &'static [(&'static str, &'static str)];
    let cases: [(&str, Query); 5] = [
        (
            include_str!("fixtures/pull_prometheus.txt"),
            &[("format", "prometheus")],
        ),
        (
            include_str!("fixtures/pull_prometheus_raw.txt"),
            &[("format", "prometheus"), ("data", "as-collected")],
        ),
        (
            include_str!("fixtures/pull_prometheus_all_hosts.txt"),
            &[("format", "prometheus_all_hosts"), ("variables", "yes")],
        ),
        (
            include_str!("fixtures/pull_prometheus_sum.txt"),
            &[
                ("format", "prometheus"),
                ("data", "sum"),
                ("names", "no"),
                ("timestamps", "no"),
                ("hideunits", "yes"),
            ],
        ),
        (
            include_str!("fixtures/pull_prometheus_oldunits.txt"),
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
    config.charts = SimplePattern::new("none", Separators::Whitespace, PrefixMode::Exact, true);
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
fn a_host_header_names_only_the_connected_server() {
    for destination in ["tcp:box:1/path", "box%eth0:1", "box:1 other:2"] {
        let instance = instance("graphite:http", "average", &[("destination", destination)]);
        let head = request_header(&instance, "box:1", 0);
        assert!(
            head.contains("\r\nHost: box:1\r\n"),
            "{destination}: {head}"
        );
    }
}

#[test]
fn shell_and_json() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/pull_json.txt")).unwrap();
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
    assert_eq!(got, include_str!("fixtures/pull_shell.txt"));

    let answer = ask(&pull, &mock, &[("format", "json"), ("filter", "test.*")], 0);
    assert_eq!(answer.content_type, ContentType::Json);
    let mut got: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    for chart in got.as_object_mut().unwrap().values_mut() {
        // the mock has no real retention
        chart["last_updated"] = expected["test.gauge"]["last_updated"].clone();
    }
    assert_eq!(got, expected);

    let unknown = ask(&pull, &mock, &[("format", "xml")], 0);
    assert_eq!(unknown.status, 400);
}

/// The whole engine: the walk at the boundaries of the interval, the queue and the connection.
#[tokio::test]
async fn run_exports_at_each_interval() {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let mut graphite = instance("graphite", "as collected", &[("destination", &destination)]);
    graphite.update_every = 1;
    let (sender, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let environment = Environment {
        update_every: 1,
        tls: tls_without_verification().expect("TLS settings"),
        report: Arc::new(move |report: Report| {
            let _ = sender.send(report);
        }),
        report_cpu: Arc::new(drop),
    };
    let mock = Arc::new(source(|_| (7.0, 1_000_000_000, 7.0)));
    let engine = tokio::spawn(run(vec![graphite], mock, environment));

    let (mut stream, _) = listener.accept().await.expect("connection");
    let report = reports.recv().await.expect("report");
    let mut sent = vec![0; report.stats.sent_bytes as usize];
    stream.read_exact(&mut sent).await.expect("batch");
    let sent = String::from_utf8(sent).expect("text");
    assert_eq!(
        (report.instance.as_str(), report.stats.sent_metrics),
        ("x", 8)
    );
    assert_eq!(sent.lines().count(), 8);
    assert!(
        sent.starts_with("netdata.test_box.test.my_gauge.dim_one;"),
        "{sent}"
    );
    engine.abort();
}

#[test]
fn queries_of_stored_values_are_counted() {
    let (queries, read) = crate::queried();
    let window = crate::value::Window {
        after: 100,
        before: 110,
    };
    let source = crate::config::DataSource::Average;
    assert!(crate::value::stored(&Constant(1.0), 1, window, source).is_some());
    // other tests add to the totals too
    let (now_queries, now_read) = crate::queried();
    assert!(now_queries > queries && now_read >= read + 10);
}
