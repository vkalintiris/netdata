// SPDX-License-Identifier: GPL-3.0-or-later
//! The one thread that writes for callers that must not wait for the disk.

use crate::{
    maintenance::Maintenance,
    store::{DimensionData, Error, Store},
    write::Write,
};
use std::{
    any::Any,
    cell::Cell,
    collections::VecDeque,
    fmt, io,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// A batch that was not stored, or of which only the beginning was. Later batches may be stored
/// already, so do not submit it again as it is: mark what it holds as still to be stored, and make those writes
/// again from what the daemon holds then. See [`Write`] for the writes that are safe to send again.
#[derive(Debug)]
pub struct Failed {
    pub batch: Vec<Write>,
    pub error: Error,
}

/// Why [`Writer::submit`] did not take a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    /// The queue has no room now.
    Full,
    /// The writer is stopping.
    Closed,
}

/// A batch that the queue did not take; `done` was dropped without a call. It can be submitted again as it is
/// only if no newer batch was taken in between: see [`Write`].
#[derive(Debug)]
pub struct Rejected {
    pub batch: Vec<Write>,
    pub reason: RejectReason,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let why = match self.reason {
            RejectReason::Full => "full",
            RejectReason::Closed => "closed",
        };
        write!(f, "the metadata queue is {why}")
    }
}

impl std::error::Error for Rejected {}

/// How [`Writer::shutdown`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shutdown {
    /// The thread ended in time. If not, it may still hold a database.
    pub finished: bool,
    /// Changes that were given up because the deadline passed.
    pub dropped: usize,
}

pub struct WriterOptions {
    /// The most changes that wait. A larger batch is taken when nothing waits.
    pub capacity: usize,
    pub data: Arc<dyn DimensionData>,
    /// None runs no clean-up.
    pub maintenance: Option<Maintenance>,
}

impl WriterOptions {
    /// `CMD_POOL_SIZE` of C.
    pub const CAPACITY: usize = 32768;
}

/// How often [`Writer::shutdown_while_writing`] looks whether changes are made.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// After so many changes their pages are copied from the log into the database.
const CHECKPOINT_EVERY: usize = 1000;

type Done = Box<dyn FnOnce(Result<(), Failed>) + Send>;

#[derive(Default)]
struct Queue {
    /// Batches of which every write [comes first](Write::comes_first).
    first: VecDeque<(Vec<Write>, Done)>,
    batches: VecDeque<(Vec<Write>, Done)>,
    /// The changes in `first`.
    waiting_first: usize,
    /// All changes that wait.
    waiting: usize,
    /// Set by shutdown; no batch is started after it.
    deadline: Option<Instant>,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    /// The changes that were made since the start.
    made: AtomicU64,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        // nothing that runs under this lock can panic half way
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The handle of the writing thread. Share it behind an `Arc`.
pub struct Writer {
    shared: Arc<Shared>,
    capacity: usize,
    /// Gets the number of dropped changes when the thread ends.
    ended: Mutex<mpsc::Receiver<usize>>,
}

impl Writer {
    pub fn start(store: Arc<Store>, options: WriterOptions) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            wake: Condvar::new(),
            made: AtomicU64::new(0),
        });
        // this thread waits for the disk, so that no one else has to
        if let Err(e) = store.meta.checkpoint_apart() {
            tracing::warn!("METADATA: those who write also do the checkpoints: {e}");
        }
        let (ends, ended) = mpsc::channel();
        let WriterOptions {
            capacity,
            data,
            maintenance,
        } = options;
        let theirs = Arc::clone(&shared);
        thread::Builder::new()
            .name("METASYNC".into())
            .spawn(move || {
                let dropped = run(&theirs, &store, &*data, maintenance);
                let _ = ends.send(dropped);
            })?;
        Ok(Self {
            shared,
            capacity,
            ended: Mutex::new(ended),
        })
    }

    /// Queues a batch and returns at once. `done` is called on the writing thread when the batch is stored or has
    /// failed; it must not block. A panic in it, or in [`DimensionData`], is logged and the thread goes on.
    /// Batches are stored in the order of submission, but for those that overtake the others: see [`Write`].
    pub fn submit(
        &self,
        batch: Vec<Write>,
        done: impl FnOnce(Result<(), Failed>) + Send + 'static,
    ) -> Result<(), Rejected> {
        let mut queue = self.shared.queue();
        let reason = if queue.deadline.is_some() {
            Some(RejectReason::Closed)
        } else if queue.waiting > 0 && queue.waiting + batch.len() > self.capacity {
            Some(RejectReason::Full)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Rejected { batch, reason });
        }
        queue.waiting += batch.len();
        if !batch.is_empty() && batch.iter().all(Write::comes_first) {
            queue.waiting_first += batch.len();
            let at = if batch.iter().all(Write::describes_a_host) {
                let other =
                    |(waiting, _): &(Vec<Write>, Done)| !waiting.iter().all(Write::is_of_a_chart);
                queue
                    .first
                    .iter()
                    .rposition(other)
                    .map_or(0, |last| last + 1)
            } else {
                queue.first.len()
            };
            queue.first.insert(at, (batch, Box::new(done)));
        } else {
            queue.batches.push_back((batch, Box::new(done)));
        }
        drop(queue);
        self.shared.wake.notify_one();
        Ok(())
    }

    /// The changes that wait.
    pub fn waiting(&self) -> usize {
        self.shared.queue().waiting
    }

    /// Those of them that overtake the others.
    pub fn waiting_first(&self) -> usize {
        self.shared.queue().waiting_first
    }

    /// The changes that were made since the start. While some wait and this does not grow, the disk takes nothing.
    pub fn made(&self) -> u64 {
        self.shared.made.load(Ordering::Relaxed)
    }

    /// Takes no more batches, stores those that wait until `limit` is over, and fails the rest with
    /// [`Error::Shutdown`]. Call it before the databases are closed.
    pub fn shutdown(&self, limit: Duration) -> Shutdown {
        self.shutdown_while_writing(limit, limit)
    }

    /// As [`shutdown`](Self::shutdown), but it gives up earlier on a disk that takes nothing for `patience`. So `limit` can be
    /// all the time there is.
    pub fn shutdown_while_writing(&self, patience: Duration, limit: Duration) -> Shutdown {
        let until = Instant::now() + limit;
        self.shared.queue().deadline.get_or_insert(until);
        self.shared.wake.notify_one();
        let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let mut made = self.made();
        let mut gives_up = Instant::now() + patience;
        let result = loop {
            let now = Instant::now();
            if self.made() != made {
                made = self.made();
                gives_up = now + patience;
            }
            let left = until.min(gives_up).saturating_duration_since(now);
            let result = ended.recv_timeout(left.min(LOOK_EVERY));
            if left.is_zero() || !matches!(result, Err(mpsc::RecvTimeoutError::Timeout)) {
                break result;
            }
        };
        match result {
            Ok(dropped) => Shutdown {
                finished: true,
                dropped,
            },
            // the thread is gone: it ended at an earlier call
            Err(mpsc::RecvTimeoutError::Disconnected) => Shutdown {
                finished: true,
                dropped: 0,
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // it may still get on, and must not begin anything more
                self.shared.queue().deadline = Some(Instant::now());
                tracing::warn!("METADATA: the writer did not end in time");
                Shutdown {
                    finished: false,
                    dropped: self.waiting(),
                }
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // without a shutdown call the thread stores what waits and ends on its own
        let mut queue = self.shared.queue();
        queue
            .deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(15));
        drop(queue);
        self.shared.wake.notify_one();
    }
}

/// Runs what can call code of the user of this crate, so that a panic there does not end the thread. None
/// after a panic, which is logged.
fn guarded<T>(what: &str, work: impl FnOnce() -> T) -> Option<T> {
    panic::catch_unwind(AssertUnwindSafe(work))
        .map_err(|panic: Box<dyn Any + Send>| {
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message");
            tracing::error!("METADATA: {what} panicked: {message}");
        })
        .ok()
}

fn run(
    shared: &Shared,
    store: &Store,
    data: &dyn DimensionData,
    mut maintenance: Option<Maintenance>,
) -> usize {
    let mut next_pass = maintenance
        .as_ref()
        .map(|m| Instant::now() + m.limits().pass_every);
    let mut dropped = 0;
    let mut in_log = 0;
    let mut checkpoints = true;
    let mut queue = shared.queue();
    loop {
        let now = Instant::now();
        let stopping = queue.deadline;
        if stopping.is_none()
            && let (Some(at), Some(maintenance)) = (next_pass, maintenance.as_mut())
            && at <= now
        {
            drop(queue);
            // what waits must be written before the deadline of a shutdown
            let stop = || shared.queue().deadline.is_some();
            let pass = guarded("the clean-up", || maintenance.run(store, data, now, &stop));
            if let Some(Err(error)) = pass {
                tracing::error!("METADATA: the clean-up failed: {error}");
            }
            next_pass = Some(Instant::now() + maintenance.limits().pass_every);
            queue = shared.queue();
            continue;
        }

        let next = match queue.first.pop_front() {
            Some(first) => {
                queue.waiting_first -= first.0.len();
                Some(first)
            }
            None => queue.batches.pop_front(),
        };
        if let Some((batch, done)) = next {
            queue.waiting -= batch.len();
            drop(queue);
            // a commit that copies the log can take longer than all the time there is, and nothing interrupts it
            if stopping.is_some() && checkpoints {
                checkpoints = false;
                if let Err(e) = store.meta.stop_checkpoints() {
                    tracing::warn!("METADATA: commits may still copy the log: {e}");
                }
            }
            let made = Cell::new(0);
            let go_on = || {
                made.set(made.get() + 1);
                shared.made.fetch_add(1, Ordering::Relaxed);
                let deadline = shared.queue().deadline;
                deadline.is_none_or(|deadline| Instant::now() < deadline)
            };
            let result = if stopping.is_some_and(|deadline| deadline <= now) {
                Err(Error::Shutdown)
            } else {
                // a panic rolls its transaction back, and the writer goes on with the next batch
                guarded("storing a batch", || {
                    store.apply_while(&batch, data, &go_on)
                })
                .unwrap_or(Err(Error::Panicked))
            };
            in_log += made.get();
            let result = result.map_err(|error| {
                if matches!(error, Error::Shutdown) {
                    dropped += batch.len().saturating_sub(made.get());
                } else {
                    tracing::error!("METADATA: failed to store {} changes: {error}", batch.len());
                }
                Failed { batch, error }
            });
            guarded("a done callback", || done(result));
            // at the end it is done when the database closes, if there is time. A stop can have begun meanwhile
            if in_log >= CHECKPOINT_EVERY && shared.queue().deadline.is_none() {
                in_log = 0;
                // it logs what fails
                let _ = store.meta.checkpoint();
            }
            queue = shared.queue();
            continue;
        }

        if stopping.is_some() {
            return dropped;
        }
        queue = match next_pass {
            Some(at) => {
                shared
                    .wake
                    .wait_timeout(queue, at.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => shared
                .wake
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner),
        };
    }
}
