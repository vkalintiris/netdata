// SPDX-License-Identifier: GPL-3.0-or-later
//! The queue of dimensions to train, shared by the workers. Its lock is held only to add and take.
//!
//! Dimensions are trained one pass at a time, in the order in which their current database pages will be full, so that
//! trainings that follow each other read the same extents.
//!
//! A pass takes `train every`, however long the queue is. A dimension without a model does not wait for it: it is
//! in a second line too, by the time at which it is looked at next. C has only the passes.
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
pub struct PassTiming {
    pub resolve: Duration,
    pub sort: Duration,
}

/// The queue for self-monitoring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueSnapshot {
    pub size: u64,
    pub pushed: u64,
    pub popped: u64,
    pub received_models: u64,
    pub passes: u64,
    pub pass_entries: u64,
    pub pass_entries_without_key: u64,
}

pub(crate) enum Popped<K> {
    Stop,
    /// Models are waiting to be written.
    Flush,
    Train(K, Option<PassTiming>),
    /// The passes are empty: only dimensions without a model wait.
    Idle,
}

struct State<K> {
    current: VecDeque<K>,
    next: Vec<K>,
    /// Entries a worker is sorting.
    sorting: usize,
    /// Dimensions without a model, by when to look, and then by arrival.
    first: BTreeMap<(Instant, u64), (K, u32)>,
    arrivals: u64,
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

    /// Has a dimension without a model looked at when `due`; `attempts` trainings of it gave none.
    pub fn push_first(&self, key: K, due: Instant, attempts: u32) {
        let mut state = self.state.lock();
        state.arrivals += 1;
        let arrival = state.arrivals;
        state.first.insert((due, arrival), (key, attempts));
        self.changed.notify_one();
    }

    /// The dimension without a model that waits longest among those that are due, with its failed trainings.
    pub fn pop_first(&self, now: Instant) -> Option<(K, u32)> {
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

    /// The next thing to do; waits when there is none. `key_of` says when a dimension's page will be full.
    pub fn pop(&self, key_of: impl Fn(&K) -> Seconds) -> Popped<K> {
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
                timing = Some(self.start_pass(&mut state, &key_of));
                continue;
            }
            if !state.first.is_empty() && state.next.is_empty() {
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

    fn take(queue: &Queue<i64>) -> Option<i64> {
        match queue.pop(|&k| k % 100) {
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
        assert!(matches!(queue.pop(|_| 0), Popped::Flush));
        queue.stop();
        assert!(matches!(queue.pop(|_| 0), Popped::Stop));
    }
}
