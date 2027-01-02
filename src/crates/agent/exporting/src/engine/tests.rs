// SPDX-License-Identifier: GPL-3.0-or-later
//! The sender against real servers: failures, refusals, retries, the backlog and TLS.

use super::*;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::config::{Config, Section};

fn instance(connector: &str, options: &[(&str, &str)]) -> Instance {
    let options = [("enabled", "yes")].iter().chain(options);
    let section = Section {
        name: format!("{connector}:x"),
        options: options
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
    };
    let config = Config::from_sections(&[section], "h");
    config.instances.into_iter().next().expect("one instance")
}

fn environment() -> (Environment, UnboundedReceiver<Stats>) {
    let (sender, reports) = unbounded_channel();
    let environment = Environment {
        update_every: 1,
        tls: crate::tls_without_verification().expect("TLS settings"),
        report: Arc::new(move |report: Report| {
            let _ = sender.send(report.stats);
        }),
        report_cpu: Arc::new(drop),
    };
    (environment, reports)
}

fn batch(body: &str) -> Batch {
    Batch {
        body: body.as_bytes().to_vec(),
        metrics: 1,
    }
}

async fn read(stream: &mut (impl AsyncRead + Unpin), length: usize) -> String {
    let mut data = vec![0; length];
    stream.read_exact(&mut data).await.expect("data");
    String::from_utf8(data).expect("text")
}

async fn reply(stream: &mut (impl AsyncWrite + Unpin), status: &str) {
    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(reply.as_bytes()).await.expect("reply");
    stream.flush().await.expect("flush");
}

/// Reads one request and returns its body, which is one line.
async fn request(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.expect("headers"));
    }
    let mut body = Vec::new();
    while !body.ends_with(b"\n") {
        body.push(stream.read_u8().await.expect("body"));
    }
    String::from_utf8(body).expect("text")
}

/// Fails a test instead of leaving it to wait for a connection that will not come.
async fn accept(listener: &TcpListener) -> TcpStream {
    let accepted = tokio::time::timeout(nd_test::LIMIT, listener.accept()).await;
    accepted
        .expect("a connection in time")
        .expect("connection")
        .0
}

/// An instance that posts to the returned listener.
async fn http(options: &[(&str, &str)]) -> (TcpListener, Arc<Queue>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let options = [&[("destination", destination.as_str())], options].concat();
    let queue = Arc::new(Queue::new(instance("graphite:http", &options)));
    (listener, queue)
}

#[tokio::test]
async fn each_batch_of_a_backlog_is_reported() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let queue = Arc::new(Queue::new(instance(
        "graphite",
        &[("destination", &destination)],
    )));
    let (environment, mut reports) = environment();
    queue.push(batch("one\n"));
    queue.push(batch("two\n"));
    let task = tokio::spawn(sender(queue.clone(), environment));
    for _ in 0..2 {
        assert_eq!(reports.recv().await.expect("report").writes, 1);
    }
    task.abort();
}

#[tokio::test]
async fn an_exporter_that_panics_is_started_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let queue = Arc::new(Queue::new(instance(
        "graphite",
        &[("destination", &destination)],
    )));
    let (mut environment, mut reports) = environment();
    let report = environment.report.clone();
    let panicked = std::sync::atomic::AtomicBool::new(false);
    environment.report = Arc::new(move |told| {
        assert!(
            panicked.swap(true, std::sync::atomic::Ordering::Relaxed),
            "injected"
        );
        report(told);
    });
    queue.push(batch("one\n"));
    queue.push(batch("two\n"));
    let task = tokio::spawn(restart::supervised(queue.clone(), environment));
    let mut first = accept(&listener).await;
    assert_eq!(read(&mut first, 4).await, "one\n");
    // the batch that waited goes over the connection of the sender that was started again
    let mut second = accept(&listener).await;
    assert_eq!(read(&mut second, 4).await, "two\n");
    let report = tokio::time::timeout(nd_test::LIMIT, reports.recv()).await;
    assert_eq!(report.expect("in time").expect("report").writes, 1);
    task.abort();
}

#[tokio::test]
async fn a_backlog_survives_a_server_of_one_request_per_connection() {
    let (listener, queue) = http(&[]).await;
    let (environment, mut reports) = environment();
    for body in ["one\n", "two\n", "three\n"] {
        queue.push(batch(body));
    }
    let task = tokio::spawn(sender(queue.clone(), environment));
    // the reply does not announce that the connection closes
    for body in ["one\n", "two\n", "three\n"] {
        let mut stream = accept(&listener).await;
        assert_eq!(request(&mut stream).await, body);
        reply(&mut stream, "200 OK").await;
        stream.shutdown().await.expect("close");
        // what was sent after the request is lost with the connection
        let mut rest = Vec::new();
        let _ =
            tokio::time::timeout(Duration::from_millis(200), stream.read_to_end(&mut rest)).await;
    }
    for _ in 0..3 {
        let stats = reports.recv().await.expect("report");
        assert_eq!((stats.writes, stats.failures), (1, 0));
    }
    task.abort();
}

#[tokio::test]
async fn a_batch_answered_with_an_error_is_kept() {
    let (listener, queue) = http(&[]).await;
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));

    // refused
    queue.push(batch("one\n"));
    let mut stream = accept(&listener).await;
    assert_eq!(request(&mut stream).await, "one\n");
    reply(&mut stream, "500 Internal Server Error").await;
    let stats = reports.recv().await.expect("report");
    assert_eq!(
        (stats.failures, stats.writes, stats.sent_metrics),
        (1, 0, 0)
    );

    // it goes again first, on a new connection, with the next batch behind it
    queue.push(batch("two\n"));
    let mut stream = accept(&listener).await;
    for body in ["one\n", "two\n"] {
        assert_eq!(request(&mut stream).await, body);
        reply(&mut stream, "200 OK").await;
        assert_eq!(reports.recv().await.expect("report").writes, 1);
    }
    task.abort();
}

/// The C daemon counts these as sent (`simple_connector_send_buffer()`), and they are gone.
#[tokio::test]
async fn what_is_never_accepted_counts_as_lost_and_not_as_sent() {
    let (listener, queue) = http(&[("buffer on failures", "2")]).await;
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));
    let mut lost = Vec::new();
    for (body, oldest) in [
        ("1\n", "1\n"),
        ("2\n", "1\n"),
        ("3\n", "2\n"),
        ("4\n", "3\n"),
    ] {
        queue.push(batch(body));
        let mut stream = accept(&listener).await;
        assert_eq!(request(&mut stream).await, oldest);
        reply(&mut stream, "500 Internal Server Error").await;
        let stats = reports.recv().await.expect("report");
        assert_eq!((stats.sent_metrics, stats.sent_bytes), (0, 0));
        assert_eq!((stats.buffered_metrics, stats.failures), (1, 1));
        lost.push(stats.lost_metrics);
    }
    // the first two waited for a receiver that recovers
    assert_eq!(lost, [0, 0, 1, 1]);
    task.abort();
}

#[tokio::test]
async fn every_reply_slower_than_the_limit_gives_each_batch_once() {
    let (listener, queue) = http(&[("timeout ms", "200")]).await;
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));

    let mut open = Vec::new();
    for body in ["one\n", "two\n", "three\n"] {
        queue.push(batch(body));
        let mut stream = accept(&listener).await;
        assert_eq!(request(&mut stream).await, body);
        let stats = reports.recv().await.expect("report");
        assert_eq!(
            (stats.writes, stats.sent_metrics, stats.failures),
            (1, 1, 1),
            "{body}"
        );
        assert_eq!((stats.discards, stats.lost_metrics), (0, 0), "{body}");
        open.push(stream);
    }
    // nothing was repeated, and each connection was closed
    for mut stream in open {
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).await.expect("end");
        assert!(rest.is_empty());
    }
    let more = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;
    assert!(more.is_err(), "a fourth connection");
    task.abort();
}

#[tokio::test]
async fn a_batch_that_is_refused_for_good_is_dropped() {
    let (listener, queue) = http(&[]).await;
    let (environment, mut reports) = environment();
    for body in ["one\n", "two\n", "three\n"] {
        queue.push(batch(body));
    }
    let task = tokio::spawn(sender(queue.clone(), environment));

    // the next batch follows on the same connection
    let mut stream = accept(&listener).await;
    for (body, status) in [("one\n", "400 Bad Request"), ("two\n", "401 Unauthorized")] {
        assert_eq!(request(&mut stream).await, body);
        reply(&mut stream, status).await;
        let stats = reports.recv().await.expect("report");
        assert_eq!(
            (stats.failures, stats.discards, stats.writes),
            (1, 1, 0),
            "{status}"
        );
        assert_eq!(
            (stats.lost_metrics, stats.lost_bytes),
            (1, body.len() as u64)
        );
    }
    assert_eq!(request(&mut stream).await, "three\n");
    reply(&mut stream, "200 OK").await;
    let stats = reports.recv().await.expect("report");
    assert_eq!((stats.writes, stats.discards), (1, 0));
    task.abort();
}

// Windows drops what was received when the connection is reset, so the refusal is not seen there
#[cfg(unix)]
#[tokio::test]
async fn a_refusal_before_the_body_is_read_counts() {
    let (listener, queue) = http(&[]).await;
    let (environment, mut reports) = environment();
    // far more than the socket buffers hold
    let body = "metric 1 2\n".repeat(1_000_000);
    queue.push(batch(&body));
    let task = tokio::spawn(sender(queue.clone(), environment));

    let mut stream = accept(&listener).await;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.expect("headers"));
    }
    reply(&mut stream, "401 Unauthorized").await;
    drop(stream);

    let stats = reports.recv().await.expect("report");
    assert_eq!((stats.discards, stats.lost_bytes), (1, body.len() as u64));
    task.abort();
}

#[tokio::test]
async fn a_batch_that_may_be_taken_later_is_kept() {
    let (listener, queue) = http(&[]).await;
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));
    let statuses = ["408 Request Timeout", "429 Too Many Requests", "503 Busy"];
    for (at, status) in statuses.into_iter().enumerate() {
        queue.push(batch(&format!("{at}\n")));
        let mut stream = accept(&listener).await;
        assert_eq!(request(&mut stream).await, "0\n", "{status}");
        reply(&mut stream, status).await;
        let stats = reports.recv().await.expect("report");
        assert_eq!((stats.failures, stats.discards), (1, 0), "{status}");
    }
    task.abort();
}

// Windows takes a write of any size at once, so none ends part way there
#[cfg(unix)]
#[tokio::test]
async fn a_write_that_ends_part_way_resumes_at_a_line() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let queue = Arc::new(Queue::new(instance(
        "graphite",
        &[("destination", &destination), ("timeout ms", "500")],
    )));
    let (environment, mut reports) = environment();
    // far more than the socket buffers hold
    let body: String = (0..1_000_000)
        .map(|i| format!("metric.{i:07} 1 2\n"))
        .collect();
    queue.push(Batch {
        body: body.clone().into_bytes(),
        metrics: 1_000_000,
    });
    let task = tokio::spawn(sender(queue.clone(), environment));

    // nothing is read until the sender gives up
    let (mut first, _) = listener.accept().await.expect("connection");
    let stats = reports.recv().await.expect("report");
    assert_eq!(stats.failures, 1);
    let mut head = String::new();
    first.read_to_string(&mut head).await.expect("first part");
    let whole = head.rfind('\n').map_or(0, |at| at + 1);
    assert!(whole > 0 && whole < body.len());
    assert_eq!(stats.sent_bytes, whole as u64);
    assert_eq!(stats.sent_metrics, head.matches('\n').count() as u64);

    queue.push(batch("last\n"));
    let (mut second, _) = listener.accept().await.expect("second connection");
    let mut tail = vec![0; body.len() - whole + "last\n".len()];
    second.read_exact(&mut tail).await.expect("the rest");
    let tail = String::from_utf8(tail).expect("text");
    assert!(format!("{}{tail}", &head[..whole]) == format!("{body}last\n"));
    task.abort();
}

#[tokio::test]
async fn batches_wait_for_the_server_up_to_the_limit() {
    // bound and not yet listening: a connection is refused, and nobody else gets the port
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket
        .bind("127.0.0.1:0".parse().expect("address"))
        .expect("bind");
    let address = socket.local_addr().expect("address");
    let destination = address.to_string();
    let queue = Arc::new(Queue::new(instance(
        "graphite",
        &[("destination", &destination), ("buffer on failures", "2")],
    )));
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));

    queue.push(batch("one\n"));
    let stats = reports.recv().await.expect("report");
    assert_eq!(
        (stats.failures, stats.reconnects, stats.buffered_metrics),
        (1, 1, 1)
    );
    queue.push(batch("two\n"));
    reports.recv().await.expect("report");

    let listener = socket.listen(8).expect("listen");
    queue.push(batch("three\n"));
    let (mut stream, _) = listener.accept().await.expect("connection");
    // the oldest is gone, the rest arrives in order
    assert_eq!(read(&mut stream, 10).await, "two\nthree\n");
    let stats = reports.recv().await.expect("report");
    assert_eq!(
        (stats.discards, stats.lost_metrics, stats.lost_bytes),
        (1, 1, 4)
    );
    assert_eq!(
        (stats.writes, stats.sent_metrics, stats.sent_bytes),
        (1, 1, 4)
    );
    let stats = reports.recv().await.expect("report");
    assert_eq!(
        (stats.writes, stats.sent_metrics, stats.sent_bytes),
        (1, 1, 6)
    );
    task.abort();
}

#[tokio::test]
async fn a_server_that_closes_is_connected_again() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let queue = Arc::new(Queue::new(instance(
        "graphite",
        &[("destination", &destination)],
    )));
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));

    queue.push(batch("one\n"));
    let (mut stream, _) = listener.accept().await.expect("connection");
    assert_eq!(read(&mut stream, 4).await, "one\n");
    reports.recv().await.expect("report");
    // the sender closes its side once it has seen the end, and the next batch must not go before that
    stream.shutdown().await.expect("close");
    let mut rest = Vec::new();
    let end = tokio::time::timeout(nd_test::LIMIT, stream.read_to_end(&mut rest));
    end.await.expect("the sender to see the end").expect("end");

    queue.push(batch("two\n"));
    let (mut stream, _) = listener.accept().await.expect("second connection");
    assert_eq!(read(&mut stream, 4).await, "two\n");
    let stats = reports.recv().await.expect("report");
    assert_eq!((stats.reconnects, stats.failures), (1, 0));
    task.abort();
}

#[tokio::test]
async fn https_with_credentials_and_a_certificate_of_its_own() {
    let key = rcgen::generate_simple_self_signed(vec!["elsewhere".to_string()]).expect("key");
    let provider = nd_tls::provider();
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![key.cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()),
        )
        .expect("certificate");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let destination = listener.local_addr().expect("address").to_string();
    let queue = Arc::new(Queue::new(instance(
        "json:https",
        &[
            ("destination", &destination),
            ("username", "user"),
            ("password", "p@ss"),
        ],
    )));
    let (environment, mut reports) = environment();
    let task = tokio::spawn(sender(queue.clone(), environment));

    queue.push(batch("[]"));
    let (stream, _) = listener.accept().await.expect("connection");
    let mut stream = acceptor.accept(stream).await.expect("handshake");
    let expected = format!(
        "POST /api/put HTTP/1.1\r\nHost: {destination}\r\nAuthorization: Basic dXNlcjpwQHNz\r\n\
         Content-Type: application/json\r\nContent-Length: 2\r\n\r\n[]"
    );
    assert_eq!(read(&mut stream, expected.len()).await, expected);
    reply(&mut stream, "204 No Content").await;
    assert_eq!(reports.recv().await.expect("report").writes, 1);
    task.abort();
}

#[test]
fn schedule() {
    let due: Vec<Seconds> = (100..130).filter(|&t| is_due(t, 10, 1)).collect();
    assert_eq!(due, [109, 119, 129]);
    assert!((100..110).all(|t| is_due(t, 1, 5)));
}
