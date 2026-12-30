// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads that work for others, the most urgent work first: they read ahead for queries, or compress what is written.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nd_storage::Priority;
use tracing::error;

use super::guard::contain;
use super::sync::{join_until, lock, wait, wait_for};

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
    /// The threads that wait for work.
    idle: usize,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    work: Condvar,
}

/// What a thread does once when it had no job for some time.
#[derive(Clone, Copy)]
pub struct Rest {
    pub(crate) after: Duration,
    pub(crate) work: fn(),
}

/// Nobody may depend on a job: those that did not start when the pool stops are dropped.
pub struct Pool {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    count: usize,
}

impl Pool {
    /// `name` is that of the threads, before their number.
    pub fn new(name: &str, threads: usize, rest: Option<Rest>) -> io::Result<Self> {
        let pool = Self {
            shared: Arc::default(),
            threads: Mutex::default(),
            count: threads.max(1),
        };
        for i in 0..pool.count {
            let shared = Arc::clone(&pool.shared);
            let thread = thread::Builder::new()
                .name(format!("{name}{i}"))
                .spawn(move || shared.run(rest))?;
            lock(&pool.threads).push(thread);
        }
        Ok(pool)
    }

    pub fn threads(&self) -> usize {
        self.count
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
        // a busy thread looks at the queue before it sleeps: waking nobody would cost a system call for each job
        let is_wanted = queue.idle > 0;
        drop(queue);
        if is_wanted {
            self.shared.work.notify_one();
        }
    }

    /// Waits for the jobs that run, at most until `deadline`.
    pub fn stop(&self, deadline: Option<Instant>) {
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
            join_until(thread, deadline);
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.stop(None);
    }
}

impl Shared {
    fn run(&self, rest: Option<Rest>) {
        let mut rests_at = None;
        let mut queue = lock(&self.queue);
        loop {
            if queue.stop {
                return;
            }
            if let Some(job) = queue.jobs.pop() {
                drop(queue);
                if let Err(panic) = contain(job.work) {
                    error!("DBENGINE: a job of the engine panicked: {panic}");
                }
                rests_at = rest.map(|rest| (Instant::now() + rest.after, rest.work));
                queue = lock(&self.queue);
            } else if let Some((at, work)) = rests_at {
                let left = at.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    drop(queue);
                    work();
                    rests_at = None;
                    queue = lock(&self.queue);
                } else {
                    queue.idle += 1;
                    queue = wait_for(&self.work, queue, left);
                    queue.idle -= 1;
                }
            } else {
                queue.idle += 1;
                queue = wait(&self.work, queue);
                queue.idle -= 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn a_job_that_panics_ends_no_thread() {
        let pool = Pool::new("TEST", 1, None).unwrap();
        pool.submit(Priority::Normal, || panic!("a job"));
        let (sender, receiver) = mpsc::channel();
        pool.submit(Priority::Normal, move || {
            let _ = sender.send(1);
        });
        assert_eq!(receiver.recv_timeout(Duration::from_secs(20)), Ok(1));
    }

    #[test]
    fn a_thread_without_a_job_rests_once() {
        static RESTS: AtomicU32 = AtomicU32::new(0);
        let rest = Rest {
            after: Duration::from_millis(20),
            work: || {
                RESTS.fetch_add(1, Relaxed);
            },
        };
        let pool = Pool::new("TEST", 1, Some(rest)).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(RESTS.load(Relaxed), 0);
        for round in 1..3 {
            pool.submit(Priority::Normal, || ());
            let start = Instant::now();
            while RESTS.load(Relaxed) < round {
                assert!(start.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(100));
            assert_eq!(RESTS.load(Relaxed), round);
        }
    }
}
