// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads for work that blocks, with a queue that is fair to the clients.
//!
//! There is one rule, for the threads and for the places in the queue: a client may have one more as long as it has
//! fewer than are free. Alone it gets half of them, `n` busy clients get an equal part each, and as much stays free
//! for the next one. No number of requests of a few clients takes everything.
//!
//! The server has its own threads, so that neither its requests hold up the rest of the daemon nor the other way round.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Jobs that wait. A dashboard sends dozens at once, and many users can share an address.
const MAX_WAITING: usize = 4096;
/// How often a job that waits looks whether its client is still there.
const LOOK: Duration = Duration::from_millis(100);
/// A thread without work ends after this.
const LINGER: Duration = Duration::from_secs(10);

/// Whom a job is for: the address of the connection, or the network of an IPv6 one.
pub(crate) type Key = Arc<str>;

type Job = Box<dyn FnOnce() + Send>;

struct Client {
    key: Key,
    running: usize,
    jobs: VecDeque<(u64, Job)>,
}

#[derive(Default)]
struct State {
    /// Those with jobs. Who was served last is last.
    clients: VecDeque<Client>,
    next_id: u64,
    waiting: usize,
    running: usize,
    idle: usize,
    threads: usize,
    closed: bool,
}

struct Inner {
    name: &'static str,
    threads: usize,
    stack_size: usize,
    state: Mutex<State>,
    wake: Condvar,
}

/// A group of threads. They start when they are needed.
pub(crate) struct Workers(Arc<Inner>);

/// Why a job did not run to its end.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotRun {
    /// The queue is full, or the wait was too long.
    Busy,
    /// The client left before the job began.
    Gone,
    /// It panicked.
    Failed,
}

impl State {
    /// The client whose turn it is.
    fn next(&self, threads: usize) -> Option<usize> {
        let free = threads.saturating_sub(self.running);
        self.clients
            .iter()
            .position(|c| !c.jobs.is_empty() && c.running < free)
    }

    /// The next job, of the client whose turn it is among those that may have one more.
    fn take(&mut self, threads: usize) -> Option<(Key, Job)> {
        let at = self.next(threads)?;
        let mut client = self.clients.remove(at)?;
        let job = client.jobs.pop_front();
        client.running += usize::from(job.is_some());
        let key = client.key.clone();
        self.clients.push_back(client);
        let (_, job) = job?;
        self.waiting -= 1;
        self.running += 1;
        Some((key, job))
    }

    fn done(&mut self, key: &Key) {
        self.running -= 1;
        if let Some(at) = self.clients.iter().position(|c| c.key == *key)
            && let Some(client) = self.clients.get_mut(at)
        {
            client.running -= 1;
            self.forget_if_done(at);
        }
    }

    fn forget_if_done(&mut self, at: usize) {
        if self
            .clients
            .get(at)
            .is_some_and(|c| c.running == 0 && c.jobs.is_empty())
        {
            self.clients.remove(at);
        }
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        // nothing under the lock can leave the state half changed
        nd_base::lock(&self.state)
    }

    fn work(&self) {
        let mut state = self.lock();
        loop {
            if let Some((key, job)) = state.take(self.threads) {
                // a thread that became free can have made room for more than one client
                let more = state.idle > 0 && state.next(self.threads).is_some();
                drop(state);
                if more {
                    self.wake.notify_one();
                }
                // the caller learns of a panic from the answer that does not come
                let _ = catch_unwind(AssertUnwindSafe(job));
                state = self.lock();
                state.done(&key);
                continue;
            }
            if state.closed {
                break;
            }
            state.idle += 1;
            let (back, timeout) = self
                .wake
                .wait_timeout(state, LINGER)
                .unwrap_or_else(PoisonError::into_inner);
            state = back;
            state.idle -= 1;
            if timeout.timed_out() && state.waiting == 0 {
                break;
            }
        }
        state.threads -= 1;
    }

    /// Takes a job back. `false` when it runs or ran already.
    fn withdraw(&self, key: &Key, id: u64) -> bool {
        let mut state = self.lock();
        let Some(at) = state.clients.iter().position(|c| c.key == *key) else {
            return false;
        };
        let job = state.clients.get_mut(at).and_then(|client| {
            let at = client.jobs.iter().position(|(other, _)| *other == id)?;
            client.jobs.remove(at)
        });
        if job.is_some() {
            state.waiting -= 1;
            state.forget_if_done(at);
        }
        // what the job holds is dropped without the lock
        drop(state);
        job.is_some()
    }
}

/// A job in the queue. It leaves the queue when nobody waits for it any more.
struct Queued<'a> {
    inner: &'a Inner,
    key: &'a Key,
    id: u64,
}

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        self.inner.withdraw(self.key, self.id);
    }
}

impl Workers {
    pub fn new(name: &'static str, threads: usize, stack_size: usize) -> Self {
        Self(Arc::new(Inner {
            name,
            threads: threads.max(1),
            stack_size,
            state: Mutex::default(),
            wake: Condvar::new(),
        }))
    }

    fn submit(&self, key: &Key, limited: bool, job: Job) -> Option<u64> {
        let mut state = self.0.lock();
        let at = state.clients.iter().position(|c| c.key == *key);
        let of_client = at
            .and_then(|at| state.clients.get(at))
            .map_or(0, |c| c.jobs.len());
        if limited && of_client >= MAX_WAITING.saturating_sub(state.waiting) {
            return None;
        }
        // sleeping threads may have been woken for others already, so all that waits counts
        if state.waiting >= state.idle && state.threads < self.0.threads {
            let inner = self.0.clone();
            let thread = std::thread::Builder::new()
                .name(self.0.name.into())
                .stack_size(self.0.stack_size)
                .spawn(move || inner.work());
            match thread {
                Ok(_) => state.threads += 1,
                Err(e) => tracing::error!("cannot start a thread of the web server: {e}"),
            }
            if state.threads == 0 {
                return None;
            }
        }
        let id = state.next_id;
        state.next_id += 1;
        state.waiting += 1;
        match at.and_then(|at| state.clients.get_mut(at)) {
            Some(client) => client.jobs.push_back((id, job)),
            None => state.clients.push_back(Client {
                key: key.clone(),
                running: 0,
                jobs: VecDeque::from([(id, job)]),
            }),
        }
        let ready = state.next(self.0.threads).is_some();
        drop(state);
        if ready {
            self.0.wake.notify_one();
        }
        Some(id)
    }

    /// Runs `work` on one of the threads, inside the runtime of the caller. It waits for its turn no longer than
    /// `patience`; without one it is never refused.
    pub async fn run<T: Send + 'static>(
        &self,
        key: &Key,
        patience: Option<Duration>,
        gone: impl Fn() -> bool,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, NotRun> {
        let (answer, mut answered) = oneshot::channel();
        let runtime = Handle::current();
        let job = Box::new(move || {
            let _inside = runtime.enter();
            let _ = answer.send(work());
        });
        let Some(id) = self.submit(key, patience.is_some(), job) else {
            return Err(NotRun::Busy);
        };
        let queued = Queued {
            inner: &self.0,
            key,
            id,
        };
        let since = Instant::now();
        let mut look = tokio::time::interval_at(since + LOOK, LOOK);
        loop {
            tokio::select! {
                biased;
                done = &mut answered => return done.map_err(|_| NotRun::Failed),
                _ = look.tick() => {}
            }
            let why = if gone() {
                NotRun::Gone
            } else if patience.is_some_and(|p| since.elapsed() >= p) {
                NotRun::Busy
            } else {
                continue;
            };
            if self.0.withdraw(queued.key, queued.id) {
                return Err(why);
            }
            // it runs, and looks after its client itself
            return answered.await.map_err(|_| NotRun::Failed);
        }
    }
}

impl Workers {
    /// How many jobs wait, and how many run.
    pub fn load(&self) -> (usize, usize) {
        let state = self.0.lock();
        (state.waiting, state.running)
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nd_test::wait_until_async;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A patience that only a job that hangs runs out of.
    const SOON: Option<Duration> = Some(nd_test::LIMIT);

    fn key(name: &str) -> Key {
        Arc::from(name)
    }

    fn workers(threads: usize) -> Arc<Workers> {
        Arc::new(Workers::new("TEST", threads, 256 * 1024))
    }

    /// Starts `count` jobs of a client that run until `release`.
    fn block(
        workers: &Arc<Workers>,
        client: &str,
        count: usize,
        release: &Arc<AtomicBool>,
        running: &Arc<AtomicUsize>,
    ) {
        for _ in 0..count {
            let (workers, key) = (workers.clone(), key(client));
            let (release, running) = (release.clone(), running.clone());
            tokio::spawn(async move {
                let work = move || {
                    running.fetch_add(1, Ordering::SeqCst);
                    while !release.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                };
                workers.run(&key, SOON, || false, work).await
            });
        }
    }

    #[tokio::test]
    async fn one_client_cannot_take_all_threads() {
        let workers = workers(4);
        let (release, running) = (Arc::default(), Arc::default());
        block(&workers, "a", 50, &release, &running);
        wait_until_async("two jobs of a", || running.load(Ordering::SeqCst) == 2).await;
        for n in 0..10 {
            assert_eq!(
                workers.run(&key("b"), SOON, || false, move || n).await,
                Ok(n)
            );
        }
        assert_eq!(running.load(Ordering::SeqCst), 2);
        release.store(true, Ordering::SeqCst);
        wait_until_async("all jobs of a", || running.load(Ordering::SeqCst) == 50).await;
        wait_until_async("no client left", || workers.0.lock().clients.is_empty()).await;
        assert_eq!(workers.0.lock().waiting, 0);
    }

    #[tokio::test]
    async fn busy_clients_have_equal_parts_and_leave_one() {
        let workers = workers(12);
        let release = Arc::default();
        let counts: Vec<Arc<AtomicUsize>> = (0..3).map(|_| Arc::default()).collect();
        let running =
            || -> Vec<usize> { counts.iter().map(|c| c.load(Ordering::SeqCst)).collect() };
        for (client, expected) in [("a", [6, 0, 0]), ("b", [6, 3, 0]), ("c", [6, 3, 2])] {
            let count = &counts[expected.iter().rposition(|n| *n > 0).unwrap()];
            block(&workers, client, 3000, &release, count);
            wait_until_async("the part of each client", || running() == expected).await;
        }
        // the places in the queue are shared like the threads
        assert!(workers.0.lock().waiting < MAX_WAITING);
        let d = workers.run(&key("d"), SOON, || false, || 1).await;
        assert_eq!(d, Ok(1));
        release.store(true, Ordering::SeqCst);
        wait_until_async("all jobs to end", || workers.load() == (0, 0)).await;
    }

    #[tokio::test]
    async fn clients_take_turns() {
        let workers = workers(1);
        let (release, running) = (Arc::default(), Arc::default());
        block(&workers, "a", 1, &release, &running);
        wait_until_async("the thread to be taken", || {
            running.load(Ordering::SeqCst) == 1
        })
        .await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut all = tokio::task::JoinSet::new();
        for (n, client) in ["a", "a", "a", "a", "b", "b"].into_iter().enumerate() {
            let (pool, noted) = (workers.clone(), order.clone());
            all.spawn(async move {
                let work = move || noted.lock().unwrap().push(client);
                pool.run(&key(client), SOON, || false, work).await
            });
            // one after the other, so that the order in the queue is that of this loop
            wait_until_async("the job in the queue", || workers.load().0 == n + 1).await;
        }
        release.store(true, Ordering::SeqCst);
        while let Some(done) = all.join_next().await {
            done.unwrap().unwrap();
        }
        let order = order.lock().unwrap();
        let last_b = order.iter().rposition(|c| *c == "b").unwrap();
        assert!(last_b <= 3, "{order:?}");
    }

    #[tokio::test]
    async fn waiting_ends_with_patience_or_with_the_client() {
        let workers = workers(1);
        let (release, running) = (Arc::default(), Arc::default());
        block(&workers, "a", 1, &release, &running);
        wait_until_async("the thread to be taken", || {
            running.load(Ordering::SeqCst) == 1
        })
        .await;
        let b = key("b");
        let short = Some(Duration::from_millis(150));
        assert_eq!(
            workers.run(&b, short, || false, || ()).await,
            Err(NotRun::Busy)
        );
        assert_eq!(
            workers.run(&b, SOON, || true, || ()).await,
            Err(NotRun::Gone)
        );
        // a connection that ends takes its job with it
        let held = Arc::new(());
        let inside = held.clone();
        let dropped = tokio::time::timeout(
            Duration::from_millis(10),
            workers.run(&b, SOON, || false, move || drop(inside)),
        );
        assert!(dropped.await.is_err());
        assert_eq!(Arc::strong_count(&held), 1);
        assert_eq!(workers.0.lock().waiting, 0);
        release.store(true, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn the_queue_has_an_end_and_a_panic_costs_no_thread() {
        let workers = workers(1);
        let a = key("a");
        let panics = workers.run(&a, SOON, || false, || panic!("on purpose"));
        assert_eq!(panics.await, Err::<(), _>(NotRun::Failed));
        assert_eq!(workers.run(&a, SOON, || false, || 1).await, Ok(1));

        let (release, running) = (Arc::default(), Arc::default());
        block(&workers, "a", 1, &release, &running);
        wait_until_async("the thread to be taken", || {
            running.load(Ordering::SeqCst) == 1
        })
        .await;
        for _ in 0..MAX_WAITING / 2 {
            assert!(workers.submit(&a, true, Box::new(|| ())).is_some());
        }
        assert_eq!(
            workers.run(&a, SOON, || false, || ()).await,
            Err(NotRun::Busy)
        );
        // others still may
        assert!(workers.submit(&key("b"), true, Box::new(|| ())).is_some());
        release.store(true, Ordering::SeqCst);
        wait_until_async("an empty queue", || workers.0.lock().waiting == 0).await;
    }
}
