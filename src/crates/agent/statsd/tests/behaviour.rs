// SPDX-License-Identifier: GPL-3.0-or-later
//! What the traffic of the C comparison does not reach.

use std::{sync::Arc, time::Duration};

use nd_statsd::{Apps, ChartUpdate, Flush, Gaps, Options, Server, Statsd};
use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;

fn statsd(options: Options) -> Statsd {
    let options = Options {
        internal_charts: false,
        ..options
    };
    Statsd::new(options, Apps::default())
}

fn chart<'a>(flush: &'a Flush, id: &str) -> Option<&'a ChartUpdate> {
    flush.charts.iter().find(|u| u.chart.id == id)
}

fn values(flush: &Flush, id: &str) -> Vec<Option<i64>> {
    chart(flush, id).unwrap().values.clone()
}

#[test]
fn silent_metrics() {
    let mut s = statsd(Options::default());
    s.process(b"a:2|g\nb:2|c\nc:x|s\nd:4|ms\ne:k|d", 1);
    s.flush(1);
    let quiet = s.flush(2);
    assert_eq!(values(&quiet, "statsd_a.gauge"), [Some(2000)]);
    assert_eq!(values(&quiet, "statsd_b.counter"), [Some(2)]);
    assert_eq!(values(&quiet, "statsd_c.set"), [Some(0)]);
    assert_eq!(values(&quiet, "statsd_d.timer"), [Some(0); 6]);
    assert_eq!(values(&quiet, "statsd_e.dictionary"), [Some(1)]);

    let gaps = Gaps {
        gauges: true,
        counters: true,
        meters: true,
        timers: true,
        histograms: true,
        sets: true,
        dictionaries: true,
    };
    let mut s = statsd(Options {
        gaps,
        ..Options::default()
    });
    s.process(b"a:2|g\nb:2|c\nc:x|s\nd:4|ms\ne:k|d", 1);
    assert_eq!(s.flush(1).charts.len(), 5);
    assert!(s.flush(2).charts.is_empty());
}

#[test]
fn obsolete_and_back() {
    let mut s = statsd(Options {
        obsolete_after: 2,
        max_private_charts: 1,
        ..Options::default()
    });
    s.process(b"a:1|c", 10);
    assert_eq!(s.flush(10).charts.len(), 1);
    assert!(s.flush(12).obsolete.is_empty());
    let gone = s.flush(13);
    assert_eq!(gone.obsolete, ["statsd_a.counter"]);
    assert_eq!(values(&gone, "statsd_a.counter"), [Some(1)]);
    assert!(s.flush(14).charts.is_empty());
    // its place under the limit is free again, and it starts from nothing
    s.process(b"a:5|c", 15);
    assert_eq!(values(&s.flush(15), "statsd_a.counter"), [Some(5)]);
}

#[test]
fn private_chart_limit_holds_within_a_flush() {
    let mut s = statsd(Options {
        max_private_charts: 3,
        ..Options::default()
    });
    s.process(b"a:1|c\nb:1|c\nc:1|c\nd:1|c\ne:1|c", 1);
    assert_eq!(s.flush(1).charts.len(), 3);
    s.process(b"f:1|c", 2);
    assert_eq!(s.flush(2).charts.len(), 3);
}

#[test]
fn tags_redefine_the_chart() {
    let mut s = statsd(Options::default());
    s.process(b"a.b:1|g", 1);
    let first = chart(&s.flush(1), "statsd_a.b_gauge").unwrap().clone();
    s.process(b"a.b:1|g", 2);
    let same = s.flush(2);
    let same = chart(&same, "statsd_a.b_gauge").unwrap();
    assert!(Arc::ptr_eq(&first.chart, &same.chart));
    s.process(b"a.b:1|g|#units:\"kB\",family:mem,name:used", 3);
    let tagged = s.flush(3);
    let tagged = &chart(&tagged, "statsd_a.b_gauge").unwrap().chart;
    assert_eq!(
        (tagged.units.as_str(), tagged.family.as_str()),
        ("'kB'", "mem")
    );
    assert_eq!(tagged.dimensions[0].id, "gauge");
    assert_eq!(tagged.dimensions[0].name, "used");
}

#[test]
fn hostile_input() {
    let mut s = statsd(Options::default());
    for data in [
        &b""[..],
        b"\n\n::::|||@@@###",
        b"a:nan|ms\nb:inf|g\nc:-inf|h\nd:1e999|c|@0",
        b"e:999999999999999999999999|c\ne:999999999999999999999999|c|@0.001",
        b"\xff\xfe:\xff|d\n\xc3:1|c|#units:\xff,name:\x01",
        b"f:1|g|@nan\ng:1|ms|@-5",
    ] {
        s.process(data, 1);
    }
    let mut long = vec![b'a'; 70_000];
    long.extend_from_slice(b":1|c|#family:x");
    s.process(&long, 1);
    s.flush(1);
    s.flush(2);
}

async fn until(statsd: &Mutex<Statsd>, what: impl Fn(&Flush) -> bool) {
    let mut now = 0;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            now += 1;
            if what(&statsd.lock().flush(now)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn total(flush: &Flush, id: &str) -> Option<i64> {
    chart(flush, id).and_then(|u| u.values[0])
}

#[tokio::test]
async fn network() {
    let socket = tempfile::tempdir().unwrap();
    let path = socket.path().join("statsd.sock");
    // where there is none, the entry is refused and the others serve
    let options = Options {
        bind_to: format!("udp:127.0.0.1:0 tcp:127.0.0.1:0 unix:{}", path.display()),
        max_tcp_sockets: 2,
        tcp_idle_timeout: 1,
        internal_charts: false,
        ..Options::default()
    };
    let server = Server::bind(&options).unwrap();
    let addresses = server.local_addresses();
    let udp = addresses.iter().find(|a| a.0).unwrap().1;
    let tcp = addresses.iter().find(|a| !a.0).unwrap().1;
    let statsd = Arc::new(Mutex::new(Statsd::new(options, Apps::default())));
    let running = tokio::spawn(server.run(statsd.clone()));
    assert_eq!(statsd.lock().traffic(), None);

    let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sender.send_to(b"u:1|c\nu:1|c", udp).await.unwrap();
    until(&statsd, |f| total(f, "statsd_u.counter") == Some(2)).await;
    assert_eq!(statsd.lock().traffic(), Some((11, 0)));

    // a line split between packets counts once, the last one needs no newline
    let mut stream = tokio::net::TcpStream::connect(tcp).await.unwrap();
    stream.write_all(b"t:1|c\nt:").await.unwrap();
    until(&statsd, |f| total(f, "statsd_t.counter") == Some(1)).await;
    stream.write_all(b"2|c\nt:4|c").await.unwrap();
    until(&statsd, |f| total(f, "statsd_t.counter") == Some(3)).await;
    // closed by the server after a second of silence
    until(&statsd, |f| total(f, "statsd_t.counter") == Some(7)).await;

    #[cfg(unix)]
    {
        let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        stream.write_all(b"x:1|c\n").await.unwrap();
        until(&statsd, |f| total(f, "statsd_x.counter") == Some(1)).await;
    }

    // a line that does not fit the buffer ends the connection
    let mut stream = tokio::net::TcpStream::connect(tcp).await.unwrap();
    let mut long = b"y:1|c|#family:".to_vec();
    long.resize(70_000, b'f');
    // the server may close before everything is written
    let _ = stream.write_all(&long).await;
    until(&statsd, |f| total(f, "statsd_y.counter") == Some(1)).await;

    running.abort();
}

/// A second daemon must not take the port of the first.
#[test]
fn a_taken_port_is_refused() {
    let options = |bind_to: String| Options {
        bind_to,
        ..Options::default()
    };
    let first = Server::bind(&options("tcp:127.0.0.1:0".into())).unwrap();
    let port = first.local_addresses()[0].1.port();
    assert!(Server::bind(&options(format!("tcp:127.0.0.1:{port}"))).is_err());
}

#[test]
fn nothing_to_listen_to() {
    let options = Options {
        bind_to: "tcp:192.0.2.1:1".into(),
        ..Options::default()
    };
    assert!(Server::bind(&options).is_err());
}
