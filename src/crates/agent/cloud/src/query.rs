// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP over MQTT: the queries Cloud sends and their replies (`aclk_rx_msgs.c`, `aclk_query.c`,
//! `aclk_tx_msgs.c`).

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::runtime::{Handle, Runtime};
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
const FAILED: (u16, u32, &str) = (500, 6, "The query failed unexpectedly");

/// Where replies go.
pub(crate) trait Replier: Send + Sync + 'static {
    /// Microseconds since the epoch at the start of the current connection.
    fn session_id(&self) -> u64;
    fn publish_reply(&self, topic: &str, message: Vec<u8>) -> Result<(), SendError>;
    /// Bytes that wait to be sent.
    fn backlog(&self) -> usize;
}

/// How much Cloud may ask for at once.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) workers: usize,
    /// Of memory, of the queries that wait or run.
    pub(crate) bytes: usize,
    /// No query starts while so many bytes wait to be sent.
    pub(crate) backlog: usize,
    /// Of each thread that runs a query.
    pub(crate) stack_size: usize,
}

/// How often to look whether answers were sent.
const BACKLOG_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Command {
    pub(crate) msg_id: String,
    pub(crate) callback_topic: String,
    pub(crate) timeout: Option<Duration>,
    pub(crate) request: Vec<u8>,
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

/// Around the texts of a query, so that very many small ones are bounded too: the job, its entry in `Pending` and what
/// the allocator adds.
const OVERHEAD: usize = size_of::<Job>() + 256;

/// The memory that a query holds until it is answered. Its id is kept twice.
fn held(command: &Command) -> usize {
    OVERHEAD + command.request.len() + command.callback_topic.len() + 2 * command.msg_id.len()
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
    bytes: AtomicUsize,
    limits: Limits,
    scope: Scope,
    pending: Mutex<Pending>,
    /// Not the threads of blocking work of the daemon: a query that waits for a Function needs one of those, and would
    /// wait in vain when queries held them all. Only for `spawn_blocking`; none when it cannot be made.
    threads: Option<Runtime>,
    /// Bounded by `limits`. Started with the first query, which is inside the runtime.
    queue: OnceLock<mpsc::UnboundedSender<Job>>,
}

impl Queries {
    pub(crate) fn new(executor: Arc<dyn QueryExecutor>, limits: Limits, scope: Scope) -> Arc<Self> {
        let limits = Limits {
            workers: limits.workers.max(1),
            ..limits
        };
        let threads = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(limits.workers)
            .thread_stack_size(limits.stack_size)
            .thread_name("ACLKQRY")
            .build()
            .map_err(|e| tracing::error!("ACLK: cannot set up the threads of the queries: {e}"))
            .ok();
        Arc::new(Self {
            threads,
            executor,
            workers: Arc::new(Semaphore::new(limits.workers)),
            count: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            limits,
            scope,
            pending: Mutex::default(),
            queue: OnceLock::new(),
        })
    }

    pub(crate) fn submit(self: &Arc<Self>, command: Command, replier: Arc<dyn Replier>) {
        let received = Instant::now();
        let received_us = now_us();
        let size = held(&command);
        let count = self.count.fetch_add(1, Ordering::Relaxed);
        let bytes = self.bytes.fetch_add(size, Ordering::Relaxed);
        // one that is alone is always taken
        if count > 0 && bytes.saturating_add(size) > self.limits.bytes {
            self.count.fetch_sub(1, Ordering::Relaxed);
            self.bytes.fetch_sub(size, Ordering::Relaxed);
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

    /// Until Cloud has read enough of the answers before. Not longer than anybody waits for this one.
    async fn wait_for_room(&self, job: &Job) {
        let deadline = job
            .command
            .timeout
            .and_then(|t| job.received.checked_add(t));
        while job.replier.backlog() >= self.limits.backlog
            && !job.cancelled.load(Ordering::Relaxed)
            && deadline.is_none_or(|d| Instant::now() < d)
        {
            tokio::time::sleep(BACKLOG_POLL).await;
        }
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
        let daemon = Handle::current();
        let work = move || {
            // what the query starts belongs to the daemon
            let _daemon = daemon.enter();
            executor.execute(&request, &control)
        };
        let running = match &self.threads {
            Some(threads) => threads.spawn_blocking(work),
            None => tokio::task::spawn_blocking(work),
        };
        let reply = running.await.unwrap_or_else(|e| {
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
        if !reply.data.is_empty() {
            message.extend_from_slice(SEPARATOR);
            message.extend_from_slice(&reply.data);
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

    fn forget(&self, job: &Job) {
        let (msg_id, cancelled) = (&job.command.msg_id, &job.cancelled);
        let mut pending = lock(&self.pending);
        if let Some(flags) = pending.by_id.get_mut(msg_id) {
            flags.retain(|f| !Arc::ptr_eq(f, cancelled));
            if flags.is_empty() {
                pending.by_id.remove(msg_id);
            }
        }
        self.count.fetch_sub(1, Ordering::Relaxed);
        self.bytes.fetch_sub(held(&job.command), Ordering::Relaxed);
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
            let mut accepted = Accepted {
                queries,
                job,
                is_answered: false,
            };
            let Accepted { queries, job, .. } = &accepted;
            queries.wait_for_room(job).await;
            queries.run(job, permit).await;
            accepted.is_answered = true;
        });
    }
}

/// A query that has a worker. It is forgotten when its task ends, also by a panic; then Cloud hears of the failure.
struct Accepted {
    queries: Arc<Queries>,
    job: Job,
    is_answered: bool,
}

impl Drop for Accepted {
    fn drop(&mut self) {
        let Job {
            command, replier, ..
        } = &self.job;
        if !self.is_answered {
            tracing::error!("ACLK: the query {} failed", command.msg_id);
            // a second panic here would end the daemon
            let _ = catch_unwind(AssertUnwindSafe(|| send_error(&**replier, command, FAILED)));
        }
        self.queries.forget(&self.job);
    }
}

impl Drop for Queries {
    fn drop(&mut self) {
        // the last owner may be a task, which must not wait for threads
        if let Some(threads) = self.threads.take() {
            threads.shutdown_background();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Cloud that reads only when it is told to.
    #[derive(Default)]
    struct Slow {
        backlog: AtomicUsize,
        codes: Mutex<Vec<i64>>,
    }

    impl Replier for Slow {
        fn session_id(&self) -> u64 {
            1
        }
        fn publish_reply(&self, _: &str, message: Vec<u8>) -> Result<(), SendError> {
            self.backlog.fetch_add(message.len(), Ordering::Relaxed);
            let json: Value = serde_json::from_slice(&message).unwrap();
            lock(&self.codes).push(json["http-code"].as_i64().unwrap());
            Ok(())
        }
        fn backlog(&self) -> usize {
            self.backlog.load(Ordering::Relaxed)
        }
    }

    struct Quick;

    impl QueryExecutor for Quick {
        fn execute(&self, _: &[u8], control: &QueryControl) -> HttpReply {
            HttpReply {
                code: if control.cancelled() { 499 } else { 200 },
                data: Vec::new(),
            }
        }
    }

    fn command(id: &str, size: usize, timeout: Option<Duration>) -> Command {
        Command {
            msg_id: id.into(),
            callback_topic: "/x".into(),
            timeout,
            request: vec![b'x'; size],
        }
    }

    async fn codes(slow: &Slow, count: usize) -> Vec<i64> {
        let there = async {
            while lock(&slow.codes).len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), there)
            .await
            .unwrap();
        std::mem::take(&mut *lock(&slow.codes))
    }

    fn queries(limits: Limits) -> (Arc<Queries>, Arc<Slow>) {
        let queries = Queries::new(Arc::new(Quick), limits, Scope::Full);
        (queries, Arc::default())
    }

    const LIMITS: Limits = Limits {
        workers: 2,
        bytes: 10_000,
        backlog: 5000,
        stack_size: 1024 * 1024,
    };

    /// Fails once in the task of a query, outside the executor.
    #[derive(Default)]
    struct Faulty {
        slow: Slow,
        failed: AtomicBool,
    }

    impl Replier for Faulty {
        fn session_id(&self) -> u64 {
            1
        }
        fn publish_reply(&self, topic: &str, message: Vec<u8>) -> Result<(), SendError> {
            self.slow.publish_reply(topic, message)
        }
        fn backlog(&self) -> usize {
            assert!(
                self.failed.swap(true, Ordering::Relaxed),
                "a fault on purpose"
            );
            0
        }
    }

    #[tokio::test]
    async fn a_query_whose_task_panics_is_answered_and_forgotten() {
        let queries = Queries::new(Arc::new(Quick), LIMITS, Scope::Full);
        let faulty = Arc::new(Faulty::default());
        queries.submit(command("fails", 1, None), faulty.clone());
        assert_eq!(codes(&faulty.slow, 1).await, [500]);
        assert_eq!(queries.count.load(Ordering::Relaxed), 0);
        assert_eq!(queries.bytes.load(Ordering::Relaxed), 0);
        assert!(!queries.cancel("fails"));
        queries.submit(command("next", 1, None), faulty.clone());
        assert_eq!(codes(&faulty.slow, 1).await, [200]);
    }

    /// As a Function: it needs another thread for blocking work and waits for it.
    struct Nested;

    impl QueryExecutor for Nested {
        fn execute(&self, _: &[u8], _: &QueryControl) -> HttpReply {
            // both queries hold their threads by now
            std::thread::sleep(Duration::from_millis(100));
            let runtime = tokio::runtime::Handle::current();
            let done = runtime.block_on(async {
                let other = tokio::task::spawn_blocking(|| ());
                tokio::time::timeout(Duration::from_secs(2), other).await
            });
            HttpReply {
                code: if done.is_ok() { 200 } else { 504 },
                data: Vec::new(),
            }
        }
    }

    #[test]
    fn queries_leave_the_threads_of_blocking_work_to_others() {
        // as many query threads as the daemon has threads for blocking work
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let queries = Queries::new(Arc::new(Nested), LIMITS, Scope::Full);
            let slow: Arc<Slow> = Arc::default();
            queries.submit(command("a", 1, None), slow.clone());
            queries.submit(command("b", 1, None), slow.clone());
            assert_eq!(codes(&slow, 2).await, [200, 200]);
        });
    }

    #[tokio::test]
    async fn no_query_starts_while_cloud_does_not_read() {
        let (queries, slow) = queries(LIMITS);
        slow.backlog.store(5000, Ordering::Relaxed);
        queries.submit(
            command("late", 1, Some(Duration::from_millis(100))),
            slow.clone(),
        );
        queries.submit(command("cancelled", 1, None), slow.clone());
        queries.submit(command("waits", 1, None), slow.clone());
        assert_eq!(codes(&slow, 1).await, [503]);
        assert!(queries.cancel("cancelled"));
        assert_eq!(codes(&slow, 1).await, [499]);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(lock(&slow.codes).is_empty());
        slow.backlog.store(0, Ordering::Relaxed);
        assert_eq!(codes(&slow, 1).await, [200]);
    }

    /// C has no limit in number either (`aclk_query_queue.c`).
    #[tokio::test]
    async fn a_burst_is_answered_whole() {
        const BURST: usize = 3000;
        let limits = Limits {
            bytes: 64 * 1024 * 1024,
            ..LIMITS
        };
        let (queries, slow) = queries(limits);
        // the test holds the only thread, so all of them wait at once
        for n in 0..BURST {
            let timeout = Some(Duration::from_secs(60));
            queries.submit(command(&n.to_string(), 1000, timeout), slow.clone());
        }
        let answered = async {
            while lock(&slow.codes).len() < BURST {
                // Cloud reads all the time
                slow.backlog.store(0, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), answered)
            .await
            .unwrap();
        assert!(lock(&slow.codes).iter().all(|code| *code == 200));
    }

    #[tokio::test]
    async fn very_many_empty_requests_are_limited_too() {
        let (queries, slow) = queries(LIMITS);
        for n in 0..1000 {
            queries.submit(command(&n.to_string(), 0, None), slow.clone());
        }
        let refused = lock(&slow.codes).len();
        assert!((950..1000).contains(&refused), "{refused}");
    }

    #[tokio::test]
    async fn waiting_requests_are_limited_in_bytes() {
        let (queries, slow) = queries(LIMITS);
        // the test holds the only thread, so nothing runs in between
        queries.submit(command("alone", 50_000, None), slow.clone());
        queries.submit(command("refused", 1, None), slow.clone());
        assert_eq!(*lock(&slow.codes), [503]);
        assert_eq!(codes(&slow, 2).await, [503, 200]);
        while queries.bytes.load(Ordering::Relaxed) != 0 {
            tokio::task::yield_now().await;
        }
        queries.submit(command("again", 9000, None), slow.clone());
        assert_eq!(codes(&slow, 1).await, [200]);
    }
}
