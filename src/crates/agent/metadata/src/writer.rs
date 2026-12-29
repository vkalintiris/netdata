// SPDX-License-Identifier: GPL-3.0-or-later
//! The one thread that writes for callers that must not wait for the disk.

use crate::{
    maintenance::Maintenance,
    store::{DimensionData, Error, Store},
    write::Write,
};
use std::{
    collections::VecDeque,
    fmt, io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

/// A batch that was not stored. Submit it again, or mark what it holds as still to be stored.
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

/// A batch that the queue did not take; `done` was dropped without a call.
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

type Done = Box<dyn FnOnce(Result<(), Failed>) + Send>;

#[derive(Default)]
struct Queue {
    batches: VecDeque<(Vec<Write>, Done)>,
    /// The changes in `batches`.
    waiting: usize,
    /// Set by shutdown; no batch is started after it.
    deadline: Option<Instant>,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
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
        });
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
    /// failed; it must not block. Batches are stored in the order of submission.
    pub fn submit(
        &self,
        batch: Vec<Write>,
        done: impl FnOnce(Result<(), Failed>) + Send + 'static,
    ) -> Result<(), Rejected> {
        let mut queue = self.shared.queue();
        let reason = if queue.deadline.is_some() {
            Some(RejectReason::Closed)
        } else if !queue.batches.is_empty() && queue.waiting + batch.len() > self.capacity {
            Some(RejectReason::Full)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(Rejected { batch, reason });
        }
        queue.waiting += batch.len();
        queue.batches.push_back((batch, Box::new(done)));
        drop(queue);
        self.shared.wake.notify_one();
        Ok(())
    }

    /// The changes that wait.
    pub fn waiting(&self) -> usize {
        self.shared.queue().waiting
    }

    /// Takes no more batches, stores those that wait until `patience` is over, and fails the rest with
    /// [`Error::Shutdown`]. Call it before the databases are closed.
    pub fn shutdown(&self, patience: Duration) -> Shutdown {
        let until = Instant::now() + patience;
        self.shared.queue().deadline.get_or_insert(until);
        self.shared.wake.notify_one();
        let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        match ended.recv_timeout(until.saturating_duration_since(Instant::now())) {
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
    let mut queue = shared.queue();
    loop {
        let now = Instant::now();
        let stopping = queue.deadline;
        if stopping.is_none()
            && let (Some(at), Some(maintenance)) = (next_pass, maintenance.as_mut())
            && at <= now
        {
            drop(queue);
            if let Err(error) = maintenance.run(store, data, now) {
                tracing::error!("METADATA: the clean-up failed: {error}");
            }
            next_pass = Some(Instant::now() + maintenance.limits().pass_every);
            queue = shared.queue();
            continue;
        }

        if let Some((batch, done)) = queue.batches.pop_front() {
            queue.waiting -= batch.len();
            drop(queue);
            if stopping.is_some_and(|deadline| deadline <= now) {
                dropped += batch.len();
                done(Err(Failed {
                    batch,
                    error: Error::Shutdown,
                }));
            } else {
                match store.apply(&batch, data) {
                    Ok(()) => done(Ok(())),
                    Err(error) => {
                        tracing::error!(
                            "METADATA: failed to store {} changes: {error}",
                            batch.len()
                        );
                        done(Err(Failed { batch, error }));
                    }
                }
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
