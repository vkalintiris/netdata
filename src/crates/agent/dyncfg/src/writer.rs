// SPDX-License-Identifier: GPL-3.0-or-later
//! Changes the files, one after the other in the order they were given. A disk that hangs holds up the commands that
//! save, and nothing else.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;

use crate::files::FileOp;
use crate::service::lock;

struct Job {
    op: FileOp,
    /// Gets whether the change is on the disk.
    done: Box<dyn FnOnce(bool) + Send>,
}

impl Job {
    fn run(self) {
        let stored = attempt(|| self.op.run()).unwrap_or(false);
        attempt(|| (self.done)(stored));
    }
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// A thread takes them.
    running: bool,
    /// Those that wait and the one that is being written.
    left: usize,
}

#[derive(Default)]
pub(crate) struct Shared {
    queue: Mutex<Queue>,
    /// Nothing is left to write.
    idle: Condvar,
}

impl Shared {
    fn one_less(&self) {
        let mut queue = lock(&self.queue);
        queue.left -= 1;
        if queue.left == 0 {
            self.idle.notify_all();
        }
    }

    /// Waits until all is written, at most for `limit`. Returns how many changes are not.
    pub(crate) fn wait(&self, limit: Duration) -> usize {
        let (queue, _) = self
            .idle
            .wait_timeout_while(lock(&self.queue), limit, |queue| queue.left > 0)
            .unwrap_or_else(PoisonError::into_inner);
        queue.left
    }
}

/// It uses a blocking thread of the runtime while there is something to write. A runtime that ends does not wait long
/// for such a thread, so a daemon that stops calls [`Shared::wait`] first.
pub(crate) struct Writer {
    runtime: Handle,
    shared: Arc<Shared>,
}

/// A panic must not end what comes after it: a command that waits would never be answered.
pub(crate) fn attempt<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work))
        .inspect_err(|_| tracing::error!("DYNCFG: saving a configuration panicked"))
        .ok()
}

fn drain(shared: &Shared) {
    loop {
        let job = {
            let mut queue = lock(&shared.queue);
            let job = queue.jobs.pop_front();
            queue.running = job.is_some();
            job
        };
        let Some(job) = job else {
            return;
        };
        job.run();
        shared.one_less();
    }
}

impl Writer {
    pub(crate) fn new(runtime: Handle) -> Self {
        Self {
            runtime,
            shared: Arc::default(),
        }
    }

    /// To wait without the lock of the state, which the writes need.
    pub(crate) fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    fn push(&self, job: Job) {
        let mut queue = lock(&self.shared.queue);
        queue.jobs.push_back(job);
        queue.left += 1;
        if !std::mem::replace(&mut queue.running, true) {
            let shared = self.shared.clone();
            self.runtime.spawn_blocking(move || drain(&shared));
        }
    }

    /// `done` gets whether the change is on the disk. It may take the lock that the caller holds.
    pub(crate) fn submit(&self, op: FileOp, done: impl FnOnce(bool) + Send + 'static) {
        let done = Box::new(done);
        self.push(Job { op, done });
    }

    /// Holds the writer as a disk that hangs does, until the first sender is used or dropped. The receiver hears when
    /// all before is done and the writer stands still.
    #[cfg(test)]
    pub(crate) fn hang(&self) -> (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>) {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (stands, still) = std::sync::mpsc::channel();
        let done = Box::new(move |_| {
            let _ = stands.send(());
            let _ = held.recv();
        });
        let op = FileOp::Absent(Default::default());
        self.push(Job { op, done });
        (release, still)
    }

    /// How many changes are not done.
    #[cfg(test)]
    pub(crate) fn left(&self) -> usize {
        lock(&self.shared.queue).left
    }

    /// Writes only when [`Self::step`] is called.
    #[cfg(test)]
    pub(crate) fn by_hand(&self) {
        lock(&self.shared.queue).running = true;
    }

    /// What [`Self::by_hand`] left to do, first one first: call it without the lock of the state. The disk takes
    /// the change, or it does not.
    #[cfg(test)]
    pub(crate) fn step(&self) -> Option<impl FnOnce(bool) + use<>> {
        let job = lock(&self.shared.queue).jobs.pop_front()?;
        let shared = self.shared();
        Some(move |works: bool| {
            if works {
                job.run();
            } else {
                (job.done)(false);
            }
            shared.one_less();
        })
    }
}
