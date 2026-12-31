// SPDX-License-Identifier: GPL-3.0-or-later
//! Asks `apps.plugin` for the cgroups of processes.
//!
//! `apps.plugin` knows them all, and also the names and labels of containers. A [`Lookup`] keeps its answers and has one
//! thread, the `worker`, which asks for what is missing. So calls of Functions never talk to the other plugin themselves,
//! and wait for it only as long as they want to: when `apps.plugin` does not run or is slow, answers just say less.
//!
//! ```text
//! Function ──▶ Lookup::cgroups ──▶ cache ──────────────▶ answer
//!                     │ missing      ▲
//!                     ▼              │
//!                   queue ──▶ worker ──▶ apps.plugin, over netipc
//! ```
//!
//! Whoever controls the user of the agent can answer in place of `apps.plugin`, and so give false names of containers. So
//! the answers are only shown: nothing is decided by them.

mod cache;
pub mod charts;
mod metrics;
mod token;
mod worker;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use indexmap::IndexSet;
use netipc::service::apps_lookup::ClientAbortHandle;

use crate::cgroup::Cgroup;
use cache::Cache;
use metrics::Metrics;
use worker::{Client, Worker};

/// Processes that may still wait to be asked for when all calls that wanted them are over. The oldest above that are
/// forgotten.
const QUEUE_MAX: usize = 16_384;
/// Processes in one request.
const BATCH_MAX: usize = 8_192;

/// Which process: its number, and the time it started, since numbers are used again.
pub type Id = (u32, u64);

pub struct Lookup {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    abort: ClientAbortHandle,
}

/// What calls and the worker share.
struct Shared {
    state: Mutex<State>,
    /// There is something to ask, or the end came.
    work: Condvar,
    /// Questions were answered, or given up.
    settled: Condvar,
    metrics: Metrics,
}

struct State {
    cache: Cache,
    /// The turn of the cache at which each call began that is not over yet.
    calls: Vec<u64>,
    /// In the order they came.
    queue: IndexSet<u32>,
    /// What the worker is asking now.
    asked: HashSet<u32>,
    end: bool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn is_open(&self, pid: u32) -> bool {
        self.queue.contains(&pid) || self.asked.contains(&pid)
    }

    /// Makes the cache smaller, but keeps what the calls that are not over have looked at.
    fn trim(&mut self, metrics: &Metrics) {
        let oldest = self.calls.iter().copied().min();
        self.cache.trim(oldest.unwrap_or(u64::MAX), metrics);
    }
}

impl Lookup {
    /// `run_dir` is where the sockets of the plugins are, `invocation` the id that all processes of one start of the agent
    /// share, and `capacity` how many answers are kept.
    pub fn start(
        run_dir: &str,
        invocation: Option<&str>,
        capacity: usize,
    ) -> std::io::Result<Self> {
        let token = invocation
            .and_then(token::of_invocation)
            .unwrap_or_default();
        let client = Client::new(run_dir, token);
        let abort = client.abort_handle();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                cache: Cache::new(capacity),
                calls: Vec::new(),
                queue: IndexSet::new(),
                asked: HashSet::new(),
                end: false,
            }),
            work: Condvar::new(),
            settled: Condvar::new(),
            metrics: Metrics::default(),
        });
        let worker = Worker::new(shared.clone(), client);
        let worker = std::thread::Builder::new()
            .name("APPS-LOOKUP".into())
            .spawn(move || worker.run())?;
        Ok(Self {
            shared,
            worker: Some(worker),
            abort,
        })
    }

    /// The cgroups of these processes, as far as they are known. Waits up to `patience` for those that have to be asked for;
    /// what comes later is there for the next call.
    pub fn cgroups(
        &self,
        processes: impl IntoIterator<Item = Id>,
        patience: Duration,
    ) -> HashMap<u32, Arc<Cgroup>> {
        let start = Instant::now();
        // a process that ended, or one that we may not look at, has no start time
        let wanted: HashMap<u32, u64> = processes
            .into_iter()
            .filter(|(pid, started)| *pid != 0 && *started != 0)
            .collect();
        let metrics = &self.shared.metrics;
        let mut state = self.shared.state();
        let begin = state.cache.turn();
        state.calls.push(begin);

        let mut missing = Vec::new();
        for (&pid, &started) in &wanted {
            if !state.cache.is_fresh((pid, started), start, metrics) {
                missing.push(pid);
            }
        }
        if state.calls.len() == 1 {
            while state.queue.len() > QUEUE_MAX {
                state.queue.shift_remove_index(0);
                metrics.dropped.add(1);
            }
        }
        for &pid in &missing {
            if !state.asked.contains(&pid) {
                state.queue.insert(pid);
            }
        }
        metrics.waiting.set(state.queue.len());
        if !missing.is_empty() {
            self.shared.work.notify_one();
        }

        while missing.iter().any(|pid| state.is_open(*pid)) {
            let left = patience.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            state = self
                .shared
                .settled
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let found = wanted
            .iter()
            .filter_map(|(pid, started)| Some((*pid, state.cache.get((*pid, *started), metrics)?)))
            .collect();
        if let Some(own) = state.calls.iter().position(|call| *call == begin) {
            state.calls.swap_remove(own);
        }
        state.trim(metrics);
        drop(state);
        metrics.calls.observe(start.elapsed());
        found
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.shared.state().end = true;
        self.shared.work.notify_one();
        self.abort.abort();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
