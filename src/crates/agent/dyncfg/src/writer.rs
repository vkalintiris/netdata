// SPDX-License-Identifier: GPL-3.0-or-later
//! Changes the files, one after the other in the order they were given. A disk that hangs holds up the commands that
//! save, and nothing else.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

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
}

/// It uses a blocking thread of the runtime while there is something to write, so that a daemon that stops gives a
/// write the time it gives all such threads.
pub(crate) struct Writer {
    runtime: Handle,
    queue: Arc<Mutex<Queue>>,
}

/// A panic must not end what comes after it: a command that waits would never be answered.
pub(crate) fn attempt<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work))
        .inspect_err(|_| tracing::error!("DYNCFG: saving a configuration panicked"))
        .ok()
}

fn drain(queue: &Mutex<Queue>) {
    loop {
        let job = {
            let mut queue = lock(queue);
            let job = queue.jobs.pop_front();
            queue.running = job.is_some();
            job
        };
        let Some(job) = job else {
            return;
        };
        job.run();
    }
}

impl Writer {
    pub(crate) fn new(runtime: Handle) -> Self {
        Self {
            runtime,
            queue: Arc::default(),
        }
    }

    fn push(&self, job: Job) {
        let mut queue = lock(&self.queue);
        queue.jobs.push_back(job);
        if !std::mem::replace(&mut queue.running, true) {
            let queue = self.queue.clone();
            self.runtime.spawn_blocking(move || drain(&queue));
        }
    }

    /// `done` gets whether the change is on the disk. It may take the lock that the caller holds.
    pub(crate) fn submit(&self, op: FileOp, done: impl FnOnce(bool) + Send + 'static) {
        let done = Box::new(done);
        self.push(Job { op, done });
    }

    /// Holds the writer as a disk that hangs does, until the sender is used or dropped.
    #[cfg(test)]
    pub(crate) fn hang(&self) -> std::sync::mpsc::Sender<()> {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let done = Box::new(move |_| {
            let _ = held.recv();
        });
        let op = FileOp::Absent(Default::default());
        self.push(Job { op, done });
        release
    }

    /// Writes only when [`Self::step`] is called.
    #[cfg(test)]
    pub(crate) fn by_hand(&self) {
        lock(&self.queue).running = true;
    }

    /// What [`Self::by_hand`] left to do, first one first: call it without the lock of the state. The disk takes
    /// the change, or it does not.
    #[cfg(test)]
    pub(crate) fn step(&self) -> Option<impl FnOnce(bool) + use<>> {
        let job = lock(&self.queue).jobs.pop_front()?;
        Some(move |works: bool| {
            if works {
                job.run();
            } else {
                (job.done)(false);
            }
        })
    }
}
