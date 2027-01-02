// SPDX-License-Identifier: GPL-3.0-or-later
//! The queue of dimensions to train, shared by the workers. Its lock is held only to add and take.
//!
//! Dimensions are trained one pass at a time, in the order in which their current database pages will be full, so that
//! trainings that follow each other read the same extents.
//!
//! A pass takes `train every`, however long the queue is. A dimension without a model does not wait for it: it is
//! in a second line too, by the time at which it is looked at next. The line and the passes
//! take turns, each at its own pace, and a pass takes no time for what is the line's work. C has only the passes.
//!
//! C: `ml/ml_queue.cc`.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};

use nd_base::Seconds;
use parking_lot::{Condvar, Mutex, MutexGuard};

/// How long it took to prepare a pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PassTiming {
    pub(crate) resolve: Duration,
    pub(crate) sort: Duration,
}

/// The queue for self-monitoring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueSnapshot {
    pub size: u64,
    pub(crate) pushed: u64,
    pub(crate) popped: u64,
    pub(crate) received_models: u64,
    pub passes: u64,
    pub(crate) pass_entries: u64,
    pub(crate) pass_entries_without_key: u64,
}

pub(crate) enum Popped<K> {
    Stop,
    /// Models are waiting to be written.
    Flush,
    Train(K, Option<PassTiming>),
    /// The passes have nothing to do for now.
    Idle,
}

/// A place in the line of dimensions without a model.
pub(crate) struct Waiting<K> {
    pub(crate) key: K,
    /// Trainings that gave none.
    pub(crate) attempts: u32,
    /// Of the dimension when it got in line: a reset ends the place.
    pub(crate) generation: u32,
}

struct State<K> {
    current: VecDeque<K>,
    next: Vec<K>,
    /// Entries a worker is sorting.
    sorting: usize,
    /// Dimensions without a model, by when to look, and then by arrival.
    first: BTreeMap<(Instant, u64), Waiting<K>>,
    arrivals: u64,
    /// Entries of this pass that were left to the line, and when it began.
    skipped: u64,
    began: Option<Instant>,
    flush: bool,
    snapshot: QueueSnapshot,
}

pub(crate) struct Queue<K> {
    state: Mutex<State<K>>,
    changed: Condvar,
    stopping: Condvar,
    /// Also read while a pass is prepared, without the lock.
    stopped: AtomicBool,
}

impl<K> Default for Queue<K> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                current: VecDeque::new(),
                next: Vec::new(),
                sorting: 0,
                first: BTreeMap::new(),
                arrivals: 0,
                skipped: 0,
                began: None,
                flush: false,
                snapshot: QueueSnapshot::default(),
            }),
            changed: Condvar::new(),
            stopping: Condvar::new(),
            stopped: AtomicBool::new(false),
        }
    }
}

impl<K> Queue<K> {
    pub fn push(&self, key: K) {
        let mut state = self.state.lock();
        state.next.push(key);
        state.snapshot.pushed += 1;
        self.changed.notify_one();
    }

    /// Keeps an entry for the next pass that this one had nothing to do for.
    pub fn skip(&self, key: K) {
        self.state.lock().skipped += 1;
        self.push(key);
    }

    /// Has a dimension without a model looked at when `due`.
    pub fn push_first(&self, waiting: Waiting<K>, due: Instant) {
        let mut state = self.state.lock();
        state.arrivals += 1;
        let arrival = state.arrivals;
        state.first.insert((due, arrival), waiting);
        self.changed.notify_one();
    }

    /// The dimension without a model that waits longest among those that are due.
    pub fn pop_first(&self, now: Instant) -> Option<Waiting<K>> {
        let mut state = self.state.lock();
        let entry = state.first.first_entry()?;
        (entry.key().0 <= now).then(|| entry.remove())
    }

    /// When the next dimension without a model is due.
    pub fn first_due(&self) -> Option<Instant> {
        self.state.lock().first.first_key_value().map(|(k, _)| k.0)
    }

    /// Wakes a worker to write the pending models.
    pub fn want_flush(&self) {
        self.state.lock().flush = true;
        self.changed.notify_one();
    }

    /// Entries that wait to be trained.
    pub fn len(&self) -> usize {
        let state = self.state.lock();
        state.current.len() + state.next.len() + state.sorting
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        let size = self.len() as u64;
        QueueSnapshot {
            size,
            ..self.state.lock().snapshot
        }
    }

    pub fn stop(&self) {
        // under the lock, or a worker about to wait would miss it
        let _state = self.state.lock();
        self.stopped.store(true, Relaxed);
        self.changed.notify_all();
        self.stopping.notify_all();
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Relaxed)
    }

    /// Sleeps, unless the queue stops.
    pub fn pause(&self, duration: Duration) {
        let deadline = Instant::now() + duration;
        let mut state = self.state.lock();
        while !self.stopped() {
            if self.stopping.wait_until(&mut state, deadline).timed_out() {
                break;
            }
        }
    }

    /// The next thing to do; waits when there is none. `key_of` says when a dimension's page will be full. A pass
    /// that was all skipped is not followed by another before `rest` has gone since it began.
    pub fn pop(&self, now: Instant, rest: Duration, key_of: impl Fn(&K) -> Seconds) -> Popped<K> {
        let mut timing = None;
        let mut state = self.state.lock();
        loop {
            if self.stopped() {
                return Popped::Stop;
            }
            if std::mem::take(&mut state.flush) {
                return Popped::Flush;
            }
            if let Some(key) = state.current.pop_front() {
                state.snapshot.popped += 1;
                return Popped::Train(key, timing);
            }
            if !state.next.is_empty() && state.sorting == 0 {
                let entries = state.snapshot.pass_entries;
                let in_vain = entries > 0 && state.skipped >= entries;
                if in_vain && state.began.is_some_and(|began| now < began + rest) {
                    return Popped::Idle;
                }
                state.skipped = 0;
                state.began = Some(now);
                timing = Some(self.start_pass(&mut state, &key_of));
                continue;
            }
            // while another sorts, its end wakes this one
            if !state.first.is_empty() && state.next.is_empty() && state.sorting == 0 {
                return Popped::Idle;
            }
            self.changed.wait(&mut state);
        }
    }

    /// Sorts what was collected into the next pass, without the lock.
    fn start_pass(
        &self,
        state: &mut MutexGuard<'_, State<K>>,
        key_of: &impl Fn(&K) -> Seconds,
    ) -> PassTiming {
        let entries = std::mem::take(&mut state.next);
        state.sorting = entries.len();

        let (pass, timing, without_key) = MutexGuard::unlocked(state, || {
            let start = Instant::now();
            let mut keyed: Vec<(Seconds, K)> = entries
                .into_iter()
                // a stop does not wait for the rest to be looked up
                .map(|entry| (if self.stopped() { 0 } else { key_of(&entry) }, entry))
                .collect();
            let resolved = Instant::now();
            keyed.sort_by_key(|&(key, _)| key);
            let without_key = keyed.iter().take_while(|&&(key, _)| key == 0).count();
            let pass: VecDeque<K> = keyed.into_iter().map(|(_, entry)| entry).collect();
            let timing = PassTiming {
                resolve: resolved - start,
                sort: resolved.elapsed(),
            };
            (pass, timing, without_key)
        });

        state.sorting = 0;
        state.snapshot.passes += 1;
        state.snapshot.pass_entries = pass.len() as u64;
        state.snapshot.pass_entries_without_key = without_key as u64;
        state.current = pass;
        self.changed.notify_all();
        timing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_wakes_a_worker_that_pauses() {
        nd_test::in_time("the worker to wake", || {
            let queue = Queue::<i64>::default();
            std::thread::scope(|scope| {
                scope.spawn(|| queue.pause(Duration::from_secs(3600)));
                // mostly it pauses by then; if it does not, the test holds too
                std::thread::sleep(Duration::from_millis(50));
                queue.stop();
            });
        });
    }

    fn take(queue: &Queue<i64>) -> Option<i64> {
        match queue.pop(Instant::now(), Duration::ZERO, |&k| k % 100) {
            Popped::Train(k, _) => Some(k),
            _ => None,
        }
    }

    #[test]
    fn passes_go_by_page_close_and_requeues_wait_for_the_next() {
        let queue = Queue::default();
        for k in [30, 10, 200, 20] {
            queue.push(k);
        }
        assert_eq!(take(&queue), Some(200));
        queue.push(5);
        assert_eq!(
            [take(&queue), take(&queue), take(&queue), take(&queue)],
            [Some(10), Some(20), Some(30), Some(5)]
        );
        let snapshot = queue.snapshot();
        assert_eq!(
            (snapshot.pushed, snapshot.popped, snapshot.passes),
            (5, 5, 2)
        );
        queue.want_flush();
        let pop = || queue.pop(Instant::now(), Duration::ZERO, |_| 0);
        assert!(matches!(pop(), Popped::Flush));
        queue.stop();
        assert!(matches!(pop(), Popped::Stop));
    }

    #[test]
    fn a_worker_waits_while_another_sorts() {
        let queue = Queue::default();
        queue.push(1);
        queue.push_first(
            Waiting {
                key: 1,
                attempts: 0,
                generation: 0,
            },
            Instant::now() + Duration::from_secs(60),
        );
        let (sorting, started) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let returned = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                queue.pop(Instant::now(), Duration::ZERO, |_| {
                    let _ = sorting.send(());
                    let _ = wait.lock().recv();
                    0
                })
            });
            started.recv().unwrap();
            let other = scope.spawn(|| {
                let popped = queue.pop(Instant::now(), Duration::ZERO, |_| 0);
                returned.store(true, Relaxed);
                popped
            });
            // a worker that does not wait can be missed on a busy machine, never seen without a fault
            std::thread::sleep(Duration::from_millis(100));
            let early = returned.load(Relaxed);
            go.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            queue.stop();
            let _ = other.join();
            assert!(!early);
        });
    }
}
