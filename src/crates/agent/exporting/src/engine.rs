// SPDX-License-Identifier: GPL-3.0-or-later
//! Pushing: one task walks the data when instances are due, and one task per instance sends its batches.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_base::Seconds;
use rustls::ClientConfig;
use tokio::sync::Notify;
use tokio::task::JoinSet;

use crate::config::{Connector, Instance};
use crate::cpu::{CpuTime, Meter};
use crate::encode::{Batch, format_all};
use crate::send::{Connection, request_header};
use crate::source::Source;
use crate::stats::{Report, Stats};
use crate::value::Window;

/// How long the reply to a request that could not be written whole is waited for.
const EARLY_REPLY: Duration = Duration::from_secs(1);

mod refusals;
mod restart;

use refusals::{Refusal, Refusals};

/// What the engine needs besides the configuration and the data.
#[derive(Clone)]
pub struct Environment {
    /// The collection interval of localhost: the engine wakes this often.
    pub update_every: u32,
    /// For the `https` connectors; see [`tls_without_verification`](crate::tls_without_verification).
    pub tls: Arc<ClientConfig>,
    /// Receives the statistics of each instance after each of its batches.
    /// While a backlog drains, several reports can come within one interval.
    pub report: Arc<dyn Fn(Report) + Send + Sync>,
    /// Receives what the reading and formatting for all instances took since the start, at each tick.
    pub report_cpu: Arc<dyn Fn(CpuTime) + Send + Sync>,
}

#[derive(Default)]
struct State {
    batches: VecDeque<Batch>,
    stats: Stats,
}

/// The batches of one instance that wait to be sent.
pub(crate) struct Queue {
    pub(crate) instance: Instance,
    capacity: usize,
    state: Mutex<State>,
    pub(crate) ready: Notify,
    cpu: Meter,
}

impl Queue {
    pub(crate) fn new(instance: Instance) -> Self {
        let capacity = match instance.connector {
            // the C daemon keeps one batch less for MongoDB
            Connector::MongoDb { .. } => instance.buffer_on_failures.saturating_sub(1).max(1),
            _ => instance.buffer_on_failures,
        };
        Self {
            instance,
            capacity,
            state: Mutex::new(State::default()),
            ready: Notify::new(),
            cpu: Meter::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn trim(&self, state: &mut State) {
        while state.batches.len() > self.capacity {
            let Some(oldest) = state.batches.pop_front() else {
                break;
            };
            state.stats.discards += 1;
            state.stats.lost_metrics += oldest.metrics;
            state.stats.lost_bytes += oldest.body.len() as u64;
        }
    }

    pub(crate) fn push(&self, batch: Batch) {
        let mut state = self.state();
        state.stats.buffered_metrics += batch.metrics;
        state.stats.buffered_bytes += batch.body.len() as u64;
        state.batches.push_back(batch);
        self.trim(&mut state);
        drop(state);
        self.ready.notify_one();
    }

    pub(crate) fn pop(&self) -> Option<Batch> {
        self.state().batches.pop_front()
    }

    /// A batch that could not be sent is still the oldest.
    fn give_back(&self, batch: Batch) {
        let mut state = self.state();
        state.batches.push_front(batch);
        self.trim(&mut state);
    }

    pub(crate) fn count(&self, count: impl FnOnce(&mut Stats)) {
        count(&mut self.state().stats);
    }

    pub(crate) fn report(&self, environment: &Environment) {
        let stats = std::mem::take(&mut self.state().stats);
        (environment.report)(Report {
            instance: self.instance.name.clone(),
            update_every: self.instance.update_every,
            stats,
            cpu: self.cpu.time(),
        });
    }
}

/// Reads and drops what the server says until a batch is ready. A server that closes is noticed here, so that the
/// batch goes over a new connection; so is an HTTP server that says what was not asked for.
async fn wait(queue: &Queue, connection: &mut Option<Connection>) {
    let mut buffer = [0u8; 4096];
    let http = !request_header(&queue.instance, "", 0).is_empty();
    loop {
        let Some(open) = connection else {
            queue.ready.notified().await;
            return;
        };
        tokio::select! {
            biased;
            read = open.receive(&mut buffer) => {
                let length = read.unwrap_or(0);
                if length > 0 {
                    queue.count(|stats| {
                        stats.received_bytes += length as u64;
                        stats.reads += 1;
                    });
                }
                if length == 0 || (http && open.replies()) {
                    tracing::debug!("EXPORTING: '{}' closed the connection", queue.instance.destination);
                    *connection = None;
                }
            },
            () = queue.ready.notified() => return,
        }
    }
}

/// What became of a request that need not be sent again.
enum Outcome {
    Taken,
    /// Written whole, with no reply in time. The receiver most likely has it, and another copy would repeat it for as
    /// long as the receiver is slow.
    Unanswered,
    /// The receiver will never take it.
    Refused(Refusal),
}

struct Answer {
    /// Whether the connection can take another request.
    keep: bool,
    outcome: Outcome,
}

/// One batch over an open connection. An error comes with how much of the body was taken before it, and whether the
/// connection ended with no sign that the server saw the request.
async fn exchange(
    queue: &Queue,
    open: &mut Connection,
    body: &[u8],
) -> Result<Answer, (usize, bool, io::Error)> {
    let instance = &queue.instance;
    let header = request_header(instance, &open.connected_to, body.len());
    let written = open.send(header.as_bytes(), body, instance.timeout).await;
    let answers = !header.is_empty() && open.replies();
    let received = |length: usize| {
        queue.count(|stats| {
            stats.received_bytes += length as u64;
            stats.reads += 1;
        });
    };
    if let Err((sent, error)) = written {
        // a server may refuse from the headers alone and close before it has read the body
        if answers
            && let Ok(reply) = open
                .reply(instance.timeout.min(EARLY_REPLY), received)
                .await
            && refusals::is_final(reply.status)
        {
            return Ok(Answer {
                keep: false,
                outcome: Outcome::Refused(Refusal {
                    status: reply.status,
                    excerpt: reply.excerpt,
                }),
            });
        }
        return Err((sent, error.kind() != io::ErrorKind::TimedOut, error));
    }
    if !answers {
        return Ok(Answer {
            keep: true,
            outcome: Outcome::Taken,
        });
    }
    let reply = match open.reply(instance.timeout, received).await {
        Ok(reply) => reply,
        // our own limit; one of the system says that the connection is dead
        Err(error) if error.kind() == io::ErrorKind::TimedOut && error.raw_os_error().is_none() => {
            return Ok(Answer {
                keep: false,
                outcome: Outcome::Unanswered,
            });
        }
        Err(error) => {
            let stale = error.kind() == io::ErrorKind::ConnectionAborted;
            return Err((0, stale, error));
        }
    };
    let status = reply.status;
    let refused = refusals::is_final(status);
    if !refused && !(200..300).contains(&status) {
        let error = io::Error::other(format!("the server replied {status}"));
        return Err((0, false, error));
    }
    Ok(Answer {
        keep: reply.reusable,
        outcome: if refused {
            Outcome::Refused(Refusal {
                status,
                excerpt: reply.excerpt,
            })
        } else {
            Outcome::Taken
        },
    })
}

/// Sends a batch, connecting first when needed. An outcome means that the batch is not to be sent again. An error comes
/// with how much of the body was taken before it.
async fn deliver(
    queue: &Queue,
    environment: &Environment,
    connection: &mut Option<Connection>,
    body: &[u8],
) -> Result<Outcome, (usize, io::Error)> {
    let instance = &queue.instance;
    loop {
        let reused = connection.is_some();
        let open = match connection {
            Some(open) => open,
            None => {
                let mut attempts = 0;
                let connected =
                    Connection::connect(instance, &environment.tls, &mut attempts).await;
                queue.count(|stats| stats.reconnects += attempts);
                connection.insert(connected.map_err(|error| (0, error))?)
            }
        };
        match exchange(queue, open, body).await {
            Ok(answer) => {
                if !answer.keep {
                    *connection = None;
                }
                return Ok(answer.outcome);
            }
            Err((sent, stale, error)) => {
                *connection = None;
                // an HTTP server may close a connection that was idle; the request goes again, on a new one
                if !(reused && stale && !request_header(instance, "", 0).is_empty()) {
                    return Err((sent, error));
                }
            }
        }
    }
}

/// Removes from a batch of the line protocols the lines that were taken whole, so that a receiver does not get them
/// twice. The line that was cut is sent again from its start.
fn keep_unsent(queue: &Queue, batch: &mut Batch, sent: usize) {
    // an HTTP server drops a request that it did not get whole
    if !request_header(&queue.instance, "", 0).is_empty() {
        return;
    }
    let taken = batch.body.get(..sent).unwrap_or_default();
    let Some(end) = taken.iter().rposition(|&c| c == b'\n').map(|at| at + 1) else {
        return;
    };
    let lines = batch.body.iter().take(end).filter(|&&c| c == b'\n').count();
    let metrics = batch.metrics.min(lines as u64);
    batch.body.drain(..end);
    batch.metrics -= metrics;
    queue.count(|stats| {
        stats.sent_metrics += metrics;
        stats.sent_bytes += end as u64;
    });
}

/// Sends the batches of one instance, each as one request. After a failure it waits for the next batch and starts with
/// the oldest; a batch that is refused for good is dropped, and the next one follows at once, as after one that got no
/// reply in time.
async fn sender(queue: Arc<Queue>, environment: Environment) {
    let mut connection = None;
    let mut refusals = Refusals::default();
    // said once, until a reply comes in time again
    let mut unanswered = false;
    loop {
        wait(&queue, &mut connection).await;
        while let Some(mut batch) = queue.pop() {
            let delivered = deliver(&queue, &environment, &mut connection, &batch.body).await;
            let failed = delivered.is_err();
            let sent_whole = |stats: &mut Stats| {
                stats.writes += 1;
                stats.sent_metrics += batch.metrics;
                stats.sent_bytes += batch.body.len() as u64;
            };
            match delivered {
                Ok(Outcome::Taken) => {
                    unanswered = false;
                    queue.count(sent_whole);
                }
                Ok(Outcome::Unanswered) => {
                    if !unanswered {
                        tracing::error!(
                            "EXPORTING: no reply from '{}' in time; what was written counts as sent",
                            queue.instance.destination
                        );
                        unanswered = true;
                    }
                    // the charts of the C daemon have no dimension of its own for this
                    queue.count(|stats| {
                        sent_whole(stats);
                        stats.failures += 1;
                    });
                }
                Ok(Outcome::Refused(refusal)) => {
                    let name = &queue.instance.name;
                    if let Some(message) = refusals.message(name, &refusal, Instant::now()) {
                        tracing::error!("{message}");
                    }
                    queue.count(|stats| {
                        stats.failures += 1;
                        stats.discards += 1;
                        stats.lost_metrics += batch.metrics;
                        stats.lost_bytes += batch.body.len() as u64;
                    });
                }
                Err((sent, error)) => {
                    tracing::error!(
                        "EXPORTING: failed to send to '{}': {error}",
                        queue.instance.destination
                    );
                    queue.count(|stats| stats.failures += 1);
                    keep_unsent(&queue, &mut batch, sent);
                    queue.give_back(batch);
                }
            }
            // also while there is a backlog: a slow receiver must not silence the charts
            queue.report(&environment);
            if failed {
                break;
            }
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

/// Whether an instance sends at this tick.
fn is_due(now: Seconds, update_every: u32, tick: u32) -> bool {
    let every = Seconds::from(update_every.max(1));
    now % every >= every - Seconds::from(tick)
}

/// The time of `sender` counts for its instance.
async fn measured(queue: Arc<Queue>, sender: impl Future<Output = ()>) {
    queue.cpu.measure_all(sender).await;
}

/// Exports to every instance until the future is dropped. It returns at once when there is no instance.
pub async fn run<S: Source>(instances: Vec<Instance>, source: Arc<S>, environment: Environment) {
    if instances.is_empty() {
        return;
    }
    let tick = environment.update_every.max(1);
    let cpu = Arc::new(Meter::default());
    let mut tasks = JoinSet::new();
    let queues: Vec<Arc<Queue>> = instances
        .into_iter()
        .map(|instance| {
            let queue = Arc::new(Queue::new(instance));
            tasks.spawn(restart::supervised(queue.clone(), environment.clone()));
            queue
        })
        .collect();

    let started = (now_us() / 1_000_000) as Seconds;
    let mut after = vec![started; queues.len()];
    let step = u64::from(tick) * 1_000_000;
    loop {
        // a little past the boundary, so that the clock has surely reached it
        let wake = step - now_us() % step + 100_000;
        tokio::time::sleep(Duration::from_micros(wake)).await;
        let now_us = now_us();
        let now = (now_us / 1_000_000) as Seconds;

        let mut due = Vec::new();
        for (queue, after) in queues.iter().zip(&mut after) {
            if is_due(now, queue.instance.update_every, tick) {
                let window = Window {
                    after: *after,
                    before: now,
                };
                *after = now;
                due.push((queue.clone(), window));
            }
        }
        if due.is_empty() {
            (environment.report_cpu)(cpu.time());
            continue;
        }

        let (source, meter) = (source.clone(), cpu.clone());
        let walk = tokio::task::spawn_blocking(move || {
            let jobs: Vec<(&Instance, Window)> = due
                .iter()
                .map(|(queue, window)| (&queue.instance, *window))
                .collect();
            let batches =
                meter.measure(|| format_all(source.as_ref(), &jobs, (now_us / 1000) as i64));
            for ((queue, _), batch) in due.iter().zip(batches) {
                queue.push(batch);
            }
        });
        if let Err(error) = walk.await {
            tracing::error!("EXPORTING: cannot format metrics: {error}");
        }
        (environment.report_cpu)(cpu.time());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::SocketAddr;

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
        let accepted = tokio::time::timeout(Duration::from_secs(10), listener.accept()).await;
        accepted.expect("in time").expect("connection").0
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
        let report = tokio::time::timeout(Duration::from_secs(10), reports.recv()).await;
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
            let _ = tokio::time::timeout(Duration::from_millis(200), stream.read_to_end(&mut rest))
                .await;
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

    /// An address where nothing listens yet.
    async fn free_address() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        listener.local_addr().expect("address")
    }

    #[tokio::test]
    async fn batches_wait_for_the_server_up_to_the_limit() {
        let address = free_address().await;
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

        let listener = TcpListener::bind(address).await.expect("bind again");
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
        drop(stream);
        // the sender must see the end of the stream before the next batch
        tokio::time::sleep(Duration::from_millis(100)).await;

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
        let provider = Arc::new(rustls::crypto::ring::default_provider());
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
}
