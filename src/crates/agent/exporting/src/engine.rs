// SPDX-License-Identifier: GPL-3.0-or-later
//! Pushing: one task walks the data when instances are due, and one task per instance sends its batches.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nd_base::Seconds;
use rustls::ClientConfig;
use tokio::sync::Notify;
use tokio::task::JoinSet;

use crate::config::{Connector, Instance};
use crate::encode::{Batch, format_all};
use crate::send::{Connection, request_header};
use crate::source::Source;
use crate::stats::{Report, Stats};
use crate::value::Window;

/// What the engine needs besides the configuration and the data.
#[derive(Clone)]
pub struct Environment {
    /// The collection interval of localhost: the engine wakes this often.
    pub update_every: u32,
    /// For the `https` connectors; see [`tls_without_verification`](crate::tls_without_verification).
    pub tls: Arc<ClientConfig>,
    /// Receives the statistics of each instance after each of its batches.
    pub report: Arc<dyn Fn(Report) + Send + Sync>,
}

#[derive(Default)]
struct State {
    batches: VecDeque<Batch>,
    stats: Stats,
}

/// The batches of one instance that wait to be sent.
pub(crate) struct Queue {
    pub instance: Instance,
    capacity: usize,
    state: Mutex<State>,
    pub ready: Notify,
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
        });
    }
}

/// Reads and drops what the server says until a batch is ready. A server that closes is noticed here, so that the
/// batch goes over a new connection.
async fn wait(queue: &Queue, connection: &mut Option<Connection>) {
    let mut buffer = [0u8; 4096];
    loop {
        let Some(open) = connection else {
            queue.ready.notified().await;
            return;
        };
        tokio::select! {
            biased;
            read = open.receive(&mut buffer) => match read {
                Ok(n) if n > 0 => queue.count(|stats| {
                    stats.received_bytes += n as u64;
                    stats.reads += 1;
                }),
                _ => {
                    tracing::debug!("EXPORTING: '{}' closed the connection", queue.instance.destination);
                    *connection = None;
                }
            },
            () = queue.ready.notified() => return,
        }
    }
}

async fn deliver(
    queue: &Queue,
    environment: &Environment,
    connection: &mut Option<Connection>,
    body: &[u8],
) -> std::io::Result<()> {
    let instance = &queue.instance;
    if connection.is_none() {
        let mut attempts = 0;
        let connected = Connection::connect(instance, &environment.tls, &mut attempts).await;
        queue.count(|stats| stats.reconnects += attempts);
        *connection = Some(connected?);
    }
    if let Some(open) = connection {
        let header = request_header(instance, &open.connected_to, body.len());
        open.send(header.as_bytes(), body, instance.timeout).await?;
    }
    Ok(())
}

/// Sends the batches of one instance. After a failure it waits for the next batch and starts with the oldest.
async fn sender(queue: Arc<Queue>, environment: Environment) {
    let mut connection = None;
    loop {
        wait(&queue, &mut connection).await;
        while let Some(batch) = queue.pop() {
            match deliver(&queue, &environment, &mut connection, &batch.body).await {
                Ok(()) => queue.count(|stats| {
                    stats.writes += 1;
                    stats.sent_metrics += batch.metrics;
                    stats.sent_bytes += batch.body.len() as u64;
                }),
                Err(error) => {
                    tracing::error!(
                        "EXPORTING: failed to send to '{}': {error}",
                        queue.instance.destination
                    );
                    connection = None;
                    queue.count(|stats| stats.failures += 1);
                    queue.give_back(batch);
                    break;
                }
            }
        }
        queue.report(&environment);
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

/// Exports to every instance until the future is dropped. It returns at once when there is no instance.
pub async fn run<S: Source>(instances: Vec<Instance>, source: Arc<S>, environment: Environment) {
    if instances.is_empty() {
        return;
    }
    let tick = environment.update_every.max(1);
    let mut tasks = JoinSet::new();
    let queues: Vec<Arc<Queue>> = instances
        .into_iter()
        .map(|instance| {
            let queue = Arc::new(Queue::new(instance));
            #[cfg(feature = "mongodb")]
            if matches!(queue.instance.connector, Connector::MongoDb { .. }) {
                tasks.spawn(crate::mongo::sender(queue.clone(), environment.clone()));
                return queue;
            }
            tasks.spawn(sender(queue.clone(), environment.clone()));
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
            continue;
        }

        let source = source.clone();
        let walk = tokio::task::spawn_blocking(move || {
            let jobs: Vec<(&Instance, Window)> = due
                .iter()
                .map(|(queue, window)| (&queue.instance, *window))
                .collect();
            let batches = format_all(source.as_ref(), &jobs, (now_us / 1000) as i64);
            for ((queue, _), batch) in due.iter().zip(batches) {
                queue.push(batch);
            }
        });
        if let Err(error) = walk.await {
            tracing::error!("EXPORTING: cannot format metrics: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::SocketAddr;

    use tokio::io::{AsyncRead, AsyncReadExt};
    use tokio::net::TcpListener;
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
            (2, 2, 10)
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
