// SPDX-License-Identifier: GPL-3.0-or-later
//! Pushing: one task walks the data when instances are due, and one task per instance sends its batches.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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
        nd_base::lock(&self.state)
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

    let started = nd_base::now_s();
    let mut after = vec![started; queues.len()];
    let step = u64::from(tick) * 1_000_000;
    loop {
        // a little past the boundary, so that the clock has surely reached it
        let wake = step - nd_base::now_us() % step + 100_000;
        tokio::time::sleep(Duration::from_micros(wake)).await;
        let now_us = nd_base::now_us();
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
mod tests;
