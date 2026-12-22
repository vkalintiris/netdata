//! The worker threads that evaluate the sources of every logs query and
//! read the rows of its page.
//!
//! One process-wide [`Pool`] of N threads, created on first use and kept
//! for the life of the process (N is
//! [`std::thread::available_parallelism`], or the undocumented
//! `NETDATA_OTEL_LOGS_QUERY_THREADS` when it is a positive integer). A
//! running query is a [`Job`] in the pool's line. A free worker takes ONE
//! unit of work (one source) from the job at the head of the line, moves
//! that job to the back if it has units left, runs the unit, and repeats.
//! So at most N sources are evaluated at once across all queries, a short
//! query that arrives while a long one runs waits for about one source's
//! worth of work, and no query holds more than its share of the workers.
//! The pool bounds how much query work runs at once; callers need no
//! admission limit of their own.
//!
//! A job finishes its units however they end: [`Job::run`] is expected to
//! catch a panic of its own unit and account for it. The worker also
//! catches whatever escapes, so a panic never ends a worker thread.
//! [`Units`] is the bookkeeping a job keeps for that: the units handed
//! out, those finished, and the caller waiting for the last.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use tokio_util::sync::CancellationToken;

/// Work a query hands the pool: a number of units, taken one at a time.
pub(super) trait Job: Send + Sync {
    /// The next unit to run and whether any is left after it, or `None`
    /// when the job has no unit left. Called under the pool's lock, so it
    /// must be quick and must not call into the pool.
    fn take(&self) -> Option<Taken>;

    /// Run one unit taken with [`take`](Self::take), on the worker thread
    /// numbered `worker` (below [`Pool::threads`]; one unit at a time per
    /// worker).
    fn run(&self, unit: usize, worker: usize);
}

pub(super) struct Taken {
    pub(super) unit: usize,
    pub(super) more: bool,
}

/// A job's `total` units, handed out in order with [`take`](Self::take);
/// the job reports each one with [`finish`](Self::finish) however it ends,
/// and its caller blocks in [`wait`](Self::wait) until the last one has.
pub(super) struct Units {
    total: usize,
    counters: Mutex<Counters>,
    // Signalled when the last unit finishes.
    done: Condvar,
}

#[derive(Default)]
struct Counters {
    // The next unit to hand out.
    next: usize,
    // Units run, or never started because of cancellation.
    finished: usize,
}

impl Units {
    pub(super) fn new(total: usize) -> Units {
        Units {
            total,
            counters: Mutex::new(Counters::default()),
            done: Condvar::new(),
        }
    }

    /// The next unit, as [`Job::take`] returns it. Cancellation is polled
    /// here, before each unit: once `cancel` fires nothing more is handed
    /// out, and the units never started count as finished.
    pub(super) fn take(&self, cancel: &CancellationToken) -> Option<Taken> {
        let mut counters = lock(&self.counters);
        if cancel.is_cancelled() && counters.next < self.total {
            counters.finished += self.total - counters.next;
            counters.next = self.total;
            if counters.finished == self.total {
                self.done.notify_all();
            }
        }
        if counters.next == self.total {
            return None;
        }
        let unit = counters.next;
        counters.next += 1;
        Some(Taken {
            unit,
            more: counters.next < self.total,
        })
    }

    /// Count one unit as finished.
    pub(super) fn finish(&self) {
        let mut counters = lock(&self.counters);
        counters.finished += 1;
        if counters.finished == self.total {
            self.done.notify_all();
        }
    }

    /// Block until every unit has finished.
    pub(super) fn wait(&self) {
        let mut counters = lock(&self.counters);
        while counters.finished < self.total {
            counters = self
                .done
                .wait(counters)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// A fixed set of worker threads serving [`Job`]s in turn.
pub(super) struct Pool {
    shared: Arc<Shared>,
    threads: usize,
}

struct Shared {
    line: Mutex<Line>,
    // Signalled when a job joins the line or the pool closes.
    ready: Condvar,
}

#[derive(Default)]
struct Line {
    jobs: VecDeque<Arc<dyn Job>>,
    closed: bool,
}

/// The worker count when the environment does not set one.
fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// `NETDATA_OTEL_LOGS_QUERY_THREADS` as a worker count: a positive integer,
/// anything else ignored.
fn threads_from_env() -> Option<usize> {
    let value = std::env::var("NETDATA_OTEL_LOGS_QUERY_THREADS").ok()?;
    match value.trim().parse::<usize>() {
        Ok(threads) if threads > 0 => Some(threads),
        _ => None,
    }
}

impl Pool {
    /// The process-wide pool every logs query runs on.
    pub(super) fn shared() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| Pool::new(threads_from_env().unwrap_or_else(default_threads)))
    }

    /// A pool of `threads` workers (at least one). Its workers exit when it
    /// is dropped, once the jobs in line have no unit left.
    pub(super) fn new(threads: usize) -> Pool {
        let threads = threads.max(1);
        let shared = Arc::new(Shared {
            line: Mutex::new(Line::default()),
            ready: Condvar::new(),
        });
        for index in 0..threads {
            let shared = Arc::clone(&shared);
            // A query can't run without its workers, and failing to start
            // a thread at first use means the process is out of resources:
            // fail loudly rather than leave queries waiting forever.
            std::thread::Builder::new()
                .name(format!("sfsq-logs-{index}"))
                .spawn(move || work(&shared, index))
                .expect("sfsq: failed to start a logs query worker");
        }
        Pool { shared, threads }
    }

    /// The number of workers: the bound on the `worker` a job is run with.
    pub(super) fn threads(&self) -> usize {
        self.threads
    }

    /// Put `job` at the back of the line.
    pub(super) fn submit(&self, job: Arc<dyn Job>) {
        lock(&self.shared.line).jobs.push_back(job);
        self.shared.ready.notify_all();
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        lock(&self.shared.line).closed = true;
        self.shared.ready.notify_all();
    }
}

/// A worker: take one unit from the job at the head of the line, run it,
/// repeat; exit once the pool is closed and the line is empty.
fn work(shared: &Shared, index: usize) {
    loop {
        let (job, unit) = {
            let mut line = lock(&shared.line);
            loop {
                if let Some(job) = line.jobs.pop_front() {
                    let Some(taken) = job.take() else {
                        continue;
                    };
                    if taken.more {
                        line.jobs.push_back(Arc::clone(&job));
                        // Another worker may be waiting for this job.
                        shared.ready.notify_one();
                    }
                    break (job, taken.unit);
                }
                if line.closed {
                    return;
                }
                line = shared
                    .ready
                    .wait(line)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        if catch_unwind(AssertUnwindSafe(|| job.run(unit, index))).is_err() {
            tracing::error!(
                "sfsq: a logs query worker caught a panic outside a source's evaluation"
            );
        }
    }
}

/// The number of workers of the process-wide pool: what a caller sizes a
/// batch of files by.
pub fn worker_threads() -> usize {
    Pool::shared().threads()
}

/// Lock `mutex`, ignoring poisoning: every holder of the pool's lock leaves
/// the line consistent between its own statements, and a worker must keep
/// serving after a panic elsewhere.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the units of a job left in `made`, each with its unit, in the order of
/// the units.
pub(super) fn in_order<T>(made: &Mutex<Vec<(usize, T)>>) -> Vec<T> {
    let mut made = std::mem::take(&mut *lock(made));
    made.sort_unstable_by_key(|(unit, _)| *unit);
    made.into_iter().map(|(_, made)| made).collect()
}

/// The message of a caught panic, for the log.
pub(super) fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "a panic without a message"
    }
}

#[cfg(test)]
mod tests;
