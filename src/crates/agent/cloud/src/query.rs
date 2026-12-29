// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP over MQTT: the queries Cloud sends and their replies (`aclk_rx_msgs.c`, `aclk_query.c`,
//! `aclk_tx_msgs.c`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use crate::agent::{HttpReply, QueryControl, QueryExecutor};
use crate::{Scope, SendError, lock};

const SEPARATOR: &[u8] = b"\r\n\r\n";
const VERSION: i64 = 2;

const TOO_BIG: (u16, u32, &str) = (
    413,
    4,
    "Request reply produces message bigger than allowed maximum",
);
const SEND_FAILED: (u16, u32, &str) = (500, 6, "Timeout sending binpacked message");
const EXPIRED: (u16, u32, &str) = (503, 6, "Timeout sending binpacked message");

/// Where replies go.
pub(crate) trait Replier: Send + Sync + 'static {
    /// Microseconds since the epoch at the start of the current connection.
    fn session_id(&self) -> u64;
    fn publish_reply(&self, topic: &str, message: Vec<u8>) -> Result<(), SendError>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Command {
    pub msg_id: String,
    pub callback_topic: String,
    pub timeout: Option<Duration>,
    pub request: Vec<u8>,
}

/// A JSON object, an empty line, and a raw HTTP request.
pub(crate) fn parse_command(payload: &[u8]) -> Result<Command, &'static str> {
    let at = payload
        .windows(SEPARATOR.len())
        .position(|w| w == SEPARATOR)
        .ok_or("no HTTP request after the JSON dictionary")?;
    let (head, rest) = payload.split_at(at);
    let request = rest.get(SEPARATOR.len()..).unwrap_or_default();
    let json: Value = serde_json::from_slice(head).map_err(|_| "malformed JSON")?;
    let text = |key| json.get(key).and_then(Value::as_str);

    if text("type") != Some("http") {
        return Err("only 'http' cmd messages are supported");
    }
    if json.get("version").and_then(Value::as_i64).unwrap_or(0) < VERSION {
        return Err("the request version is too old");
    }
    let methods: [&[u8]; 4] = [b"GET /", b"PUT /", b"POST /", b"DELETE /"];
    if !methods.iter().any(|m| request.starts_with(m)) {
        return Err("only GET, POST, PUT and DELETE requests are accepted");
    }
    if !request.windows(10).any(|w| w == b"HTTP/1.1\r\n") {
        return Err("not an HTTP request");
    }
    let callback_topic = text("callback-topic")
        .filter(|t| t.starts_with('/'))
        .ok_or("missing callback-topic")?;
    Ok(Command {
        msg_id: text("msg-id").ok_or("missing msg-id")?.to_string(),
        callback_topic: callback_topic.to_string(),
        timeout: json
            .get("timeout")
            .and_then(Value::as_u64)
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis),
        request: request.to_vec(),
    })
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

fn envelope(msg_id: &str, session_us: u64) -> Map<String, Value> {
    let now = now_us();
    let mut map = Map::new();
    for (key, value) in [
        ("type", json!("http")),
        ("msg-id", json!(msg_id)),
        ("timestamp", json!(now / 1_000_000)),
        ("timestamp-offset-usec", json!(now % 1_000_000)),
        ("connect", json!(session_us / 1_000_000)),
        ("connect-offset-usec", json!(session_us % 1_000_000)),
        ("version", json!(VERSION)),
    ] {
        map.insert(key.into(), value);
    }
    map
}

#[derive(Debug, Default)]
struct Pending {
    /// By msg-id. Cloud may send one id twice: both run, and both are cancelled together.
    by_id: HashMap<String, Vec<Arc<AtomicBool>>>,
}

/// An accepted query waiting for a worker.
struct Job {
    command: Command,
    cancelled: Arc<AtomicBool>,
    received: Instant,
    received_us: u64,
    replier: Arc<dyn Replier>,
}

pub(crate) struct Queries {
    executor: Arc<dyn QueryExecutor>,
    workers: Arc<Semaphore>,
    /// Accepted and not yet answered.
    count: AtomicUsize,
    limit: usize,
    scope: Scope,
    pending: Mutex<Pending>,
    /// Bounded by `limit`. Started with the first query, which is inside the runtime.
    queue: OnceLock<mpsc::UnboundedSender<Job>>,
}

impl Queries {
    pub(crate) fn new(
        executor: Arc<dyn QueryExecutor>,
        workers: usize,
        queue: usize,
        scope: Scope,
    ) -> Arc<Self> {
        let workers = workers.max(1);
        Arc::new(Self {
            executor,
            workers: Arc::new(Semaphore::new(workers)),
            count: AtomicUsize::new(0),
            limit: workers.saturating_add(queue),
            scope,
            pending: Mutex::default(),
            queue: OnceLock::new(),
        })
    }

    pub(crate) fn submit(self: &Arc<Self>, command: Command, replier: Arc<dyn Replier>) {
        let received = Instant::now();
        let received_us = now_us();
        if self.count.fetch_add(1, Ordering::Relaxed) >= self.limit {
            self.count.fetch_sub(1, Ordering::Relaxed);
            tracing::error!(
                "ACLK: too many queries are waiting, refusing {}",
                command.msg_id
            );
            send_error(&*replier, &command, EXPIRED);
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        lock(&self.pending)
            .by_id
            .entry(command.msg_id.clone())
            .or_default()
            .push(cancelled.clone());

        let queue = self.queue.get_or_init(|| {
            let (queue, jobs) = mpsc::unbounded_channel();
            tokio::spawn(dispatch(Arc::downgrade(self), self.workers.clone(), jobs));
            queue
        });
        // the dispatcher lives as long as this sender
        let _ = queue.send(Job {
            command,
            cancelled,
            received,
            received_us,
            replier,
        });
    }

    async fn run(&self, job: &Job, _permit: OwnedSemaphorePermit) {
        let Job {
            command,
            cancelled,
            received,
            received_us,
            replier,
        } = job;
        let (received, received_us) = (*received, *received_us);
        let deadline = command.timeout.and_then(|t| received.checked_add(t));
        if deadline.is_some_and(|d| Instant::now() >= d) {
            tracing::error!(
                "QUERY CANCELED: QUEUE TIME EXCEEDED {} ms (LIMIT {:?})",
                received.elapsed().as_millis(),
                command.timeout,
            );
            send_error(&**replier, command, EXPIRED);
            return;
        }

        let control = QueryControl {
            cancelled: cancelled.clone(),
            deadline,
            scope: self.scope,
        };
        let executor = self.executor.clone();
        let request = command.request.clone();
        let reply = tokio::task::spawn_blocking(move || executor.execute(&request, &control))
            .await
            .unwrap_or_else(|e| {
                tracing::error!("ACLK: a query failed: {e}");
                HttpReply {
                    code: 500,
                    ..HttpReply::default()
                }
            });

        let mut header = envelope(&command.msg_id, replier.session_id());
        header.insert(
            "t-exec".into(),
            json!(received.elapsed().as_micros() as u64),
        );
        header.insert("t-rx".into(), json!(received_us));
        header.insert("http-code".into(), json!(reply.code));
        let mut message = Value::Object(header).to_string().into_bytes();
        if !reply.head.is_empty() || !reply.body.is_empty() {
            message.extend_from_slice(SEPARATOR);
            message.extend_from_slice(&reply.head);
            message.extend_from_slice(&reply.body);
        }
        match replier.publish_reply(&command.callback_topic, message) {
            Ok(()) => {}
            Err(SendError::TooBig) => send_error(&**replier, command, TOO_BIG),
            Err(SendError::Offline) => {
                tracing::warn!("ACLK: offline, dropping the reply to {}", command.msg_id);
            }
            Err(e) => {
                tracing::error!("ACLK: cannot send the reply to {}: {e}", command.msg_id);
                send_error(&**replier, command, SEND_FAILED);
            }
        }
    }

    fn forget(&self, msg_id: &str, cancelled: &Arc<AtomicBool>) {
        let mut pending = lock(&self.pending);
        if let Some(flags) = pending.by_id.get_mut(msg_id) {
            flags.retain(|f| !Arc::ptr_eq(f, cancelled));
            if flags.is_empty() {
                pending.by_id.remove(msg_id);
            }
        }
        self.count.fetch_sub(1, Ordering::Relaxed);
    }

    /// False when there is no such query.
    pub(crate) fn cancel(&self, msg_id: &str) -> bool {
        let pending = lock(&self.pending);
        let Some(flags) = pending.by_id.get(msg_id) else {
            return false;
        };
        flags.iter().for_each(|f| f.store(true, Ordering::Relaxed));
        true
    }

    pub(crate) fn cancel_all(&self) {
        let pending = lock(&self.pending);
        pending
            .by_id
            .values()
            .flatten()
            .for_each(|f| f.store(true, Ordering::Relaxed));
    }
}

/// Gives the workers to the queries in the order they arrived.
async fn dispatch(
    queries: Weak<Queries>,
    workers: Arc<Semaphore>,
    mut jobs: mpsc::UnboundedReceiver<Job>,
) {
    while let Some(job) = jobs.recv().await {
        // the semaphore is never closed
        let Ok(permit) = workers.clone().acquire_owned().await else {
            return;
        };
        let Some(queries) = queries.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            queries.run(&job, permit).await;
            queries.forget(&job.command.msg_id, &job.cancelled);
        });
    }
}

fn send_error(replier: &dyn Replier, command: &Command, (code, error, text): (u16, u32, &str)) {
    let mut header = envelope(&command.msg_id, replier.session_id());
    header.insert("http-code".into(), json!(code));
    header.insert("error-code".into(), json!(error));
    header.insert("error-description".into(), json!(text));
    let message = Value::Object(header).to_string().into_bytes();
    if let Err(e) = replier.publish_reply(&command.callback_topic, message) {
        tracing::error!(
            "ACLK: cannot send an error reply to {}: {e}",
            command.msg_id
        );
    }
}
