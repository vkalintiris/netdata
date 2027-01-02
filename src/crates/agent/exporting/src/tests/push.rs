// SPDX-License-Identifier: GPL-3.0-or-later
//! The batches that are pushed, their headers and counts.

use std::sync::Arc;

use nd_base::Seconds;
use prost::Message;

use super::*;
use crate::remote_write::WriteRequest;
use crate::send::request_header;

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
fn graphite_lines_are_as_c_sends_them() {
    let average = instance("graphite", "average", &[]);
    check_text(
        include_str!("../../tests/fixtures/graphite_average.txt"),
        &average,
        false,
    );
    let raw = instance("graphite:http", "as collected", &[]);
    check_text(
        include_str!("../../tests/fixtures/graphite_http_raw.body"),
        &raw,
        false,
    );
}

#[test]
fn opentsdb_telnet_lines_are_as_c_sends_them() {
    let raw = instance("opentsdb", "as collected", &[]);
    check_text(
        include_str!("../../tests/fixtures/opentsdb_raw.txt"),
        &raw,
        true,
    );
    let average = instance("opentsdb:telnet", "average", &[]);
    check_text(
        include_str!("../../tests/fixtures/opentsdb_average.txt"),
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
fn json_and_mongodb_documents_are_as_c_sends_them() {
    check_json(
        json_values(include_str!("../../tests/fixtures/json_average.jsonl")),
        &instance("json", "average", &[]),
        |r| r["id"].as_str().unwrap(),
    );
    check_json(
        json_values(include_str!("../../tests/fixtures/json_http_raw.body")),
        &instance("json:http", "as collected", &[]),
        |r| r["id"].as_str().unwrap(),
    );
    // what a MongoDB server received from the C daemon: its documents are the lines of this format
    let insert: serde_json::Value =
        serde_json::from_str(include_str!("../../tests/fixtures/mongodb_average.json")).unwrap();
    check_json(
        insert["docs"].as_array().unwrap().clone(),
        &instance("json", "average", &[]),
        |r| r["id"].as_str().unwrap(),
    );
}

#[test]
fn opentsdb_http_documents_are_as_c_sends_them() {
    let dimension: fn(&serde_json::Value) -> &str = |r| last_part(r["metric"].as_str().unwrap());
    check_json(
        json_values(include_str!("../../tests/fixtures/opentsdb_http_sum.body")),
        &instance("opentsdb:http", "sum", &[]),
        dimension,
    );
    check_json(
        json_values(include_str!("../../tests/fixtures/opentsdb_http_raw.body")),
        &instance("opentsdb:http", "as collected", &[]),
        dimension,
    );
}

#[test]
fn http_headers_are_as_c_sends_them() {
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
        include_str!("../../tests/fixtures/graphite_http_raw.head"),
    );
    for (connector, port, head) in [
        (
            "json:http",
            19804,
            include_str!("../../tests/fixtures/json_http_raw.head"),
        ),
        (
            "opentsdb:http",
            19807,
            include_str!("../../tests/fixtures/opentsdb_http_sum.head"),
        ),
        (
            "prometheus_remote_write",
            19809,
            include_str!("../../tests/fixtures/remote_write_average.head"),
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
fn remote_write_series_are_as_c_sends_them() {
    for (fixture, data_source) in [
        (
            include_bytes!("../../tests/fixtures/remote_write_average.body").as_slice(),
            "average",
        ),
        (
            include_bytes!("../../tests/fixtures/remote_write_raw.body").as_slice(),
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

    let accepted = nd_test::in_time_async("a connection", listener.accept()).await;
    let (mut stream, _) = accepted.expect("connection");
    let report = reported(&mut reports).await;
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
