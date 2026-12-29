// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads that read ahead for queries, the most urgent first.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use nd_storage::Priority;

use super::sync::{lock, wait};

type Work = Box<dyn FnOnce() + Send>;

struct Job {
    /// The urgency, then the order of arrival.
    order: Reverse<(Priority, u64)>,
    work: Work,
}

impl PartialEq for Job {
    fn eq(&self, other: &Self) -> bool {
        self.order == other.order
    }
}
impl Eq for Job {}
impl PartialOrd for Job {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Job {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.order.cmp(&other.order)
    }
}

#[derive(Default)]
struct Queue {
    jobs: BinaryHeap<Job>,
    arrived: u64,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    work: Condvar,
}

/// Nobody may depend on a job: those that did not start when the pool stops are dropped.
pub struct Pool {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Pool {
    pub fn new(threads: usize) -> io::Result<Self> {
        let pool = Self {
            shared: Arc::default(),
            threads: Mutex::default(),
        };
        for i in 0..threads {
            let shared = Arc::clone(&pool.shared);
            let thread = thread::Builder::new()
                .name(format!("DBENGINE-R{i}"))
                .spawn(move || shared.run())?;
            lock(&pool.threads).push(thread);
        }
        Ok(pool)
    }

    pub fn submit(&self, priority: Priority, work: impl FnOnce() + Send + 'static) {
        let mut queue = lock(&self.shared.queue);
        if queue.stop {
            return;
        }
        queue.arrived += 1;
        let order = Reverse((priority, queue.arrived));
        queue.jobs.push(Job {
            order,
            work: Box::new(work),
        });
        drop(queue);
        self.shared.work.notify_one();
    }

    pub fn stop(&self) {
        let jobs = {
            let mut queue = lock(&self.shared.queue);
            queue.stop = true;
            std::mem::take(&mut queue.jobs)
        };
        drop(jobs);
        self.shared.work.notify_all();
        let threads = std::mem::take(&mut *lock(&self.threads));
        for thread in threads {
            // the last user of the engine can be a job of this pool
            if thread.thread().id() != thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn run(&self) {
        let mut queue = lock(&self.queue);
        loop {
            if queue.stop {
                return;
            }
            if let Some(job) = queue.jobs.pop() {
                drop(queue);
                (job.work)();
                queue = lock(&self.queue);
            } else {
                queue = wait(&self.work, queue);
            }
        }
    }
}
