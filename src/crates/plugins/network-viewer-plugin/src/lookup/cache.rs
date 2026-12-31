// SPDX-License-Identifier: GPL-3.0-or-later
//! The answers that are kept.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{Id, metrics::Metrics};
use crate::cgroup::{Cgroup, Status};

/// A new cgroup without a name yet is asked for again after this time.
const AGAIN: Duration = Duration::from_secs(1);

struct Entry {
    started: u64,
    cgroup: Arc<Cgroup>,
    /// When it is asked for again.
    until: Option<Instant>,
    /// The turn of the last use.
    used: u64,
}

pub(super) struct Cache {
    entries: HashMap<u32, Entry>,
    capacity: usize,
    turn: u64,
}

impl Cache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            turn: 0,
        }
    }

    /// What is used from now on has a higher one.
    pub fn turn(&self) -> u64 {
        self.turn
    }

    /// The entry of this process. One of an earlier process with the same number is dropped.
    fn entry(&mut self, (pid, started): Id, metrics: &Metrics) -> Option<&mut Entry> {
        if self.entries.get(&pid)?.started != started {
            self.entries.remove(&pid);
            metrics.reused.add(1);
            return None;
        }
        self.turn += 1;
        let entry = self.entries.get_mut(&pid)?;
        entry.used = self.turn;
        Some(entry)
    }

    /// Whether there is no need to ask.
    pub fn is_fresh(&mut self, id: Id, now: Instant, metrics: &Metrics) -> bool {
        let Some(entry) = self.entry(id, metrics) else {
            return false;
        };
        metrics.hits.add(1);
        entry.until.is_none_or(|until| now < until)
    }

    pub fn get(&mut self, id: Id, metrics: &Metrics) -> Option<Arc<Cgroup>> {
        Some(self.entry(id, metrics)?.cgroup.clone())
    }

    pub fn put(&mut self, (pid, started): Id, cgroup: Cgroup, metrics: &Metrics) {
        self.turn += 1;
        let entry = Entry {
            started,
            until: (cgroup.status == Status::RetryLater).then(|| Instant::now() + AGAIN),
            cgroup: Arc::new(cgroup),
            used: self.turn,
        };
        if let Some(old) = self.entries.insert(pid, entry)
            && old.started != started
        {
            metrics.reused.add(1);
        }
    }

    pub fn remove(&mut self, pid: u32) {
        self.entries.remove(&pid);
    }

    /// Drops what was not used for longest, until the rest fits, but nothing that was used after the turn `since`.
    pub fn trim(&mut self, since: u64, metrics: &Metrics) {
        let extra = self.entries.len().saturating_sub(self.capacity);
        if extra == 0 {
            return;
        }
        let entries = self.entries.iter().filter(|(_, entry)| entry.used <= since);
        let mut by_use: Vec<_> = entries.map(|(pid, entry)| (entry.used, *pid)).collect();
        by_use.sort_unstable();
        by_use.truncate(extra);
        for (_, pid) in &by_use {
            self.entries.remove(pid);
        }
        metrics.evicted.add(by_use.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cgroup::Orchestrator;

    fn cgroup(status: Status) -> Cgroup {
        Cgroup {
            status,
            orchestrator: Orchestrator::Unknown,
            path: "/x".into(),
            name: String::new(),
            labels: Vec::new(),
        }
    }

    #[test]
    fn a_number_that_is_used_again_is_another_process() {
        let (mut cache, metrics) = (Cache::new(10), Metrics::default());
        cache.put((7, 100), cgroup(Status::Known), &metrics);
        assert!(cache.get((7, 100), &metrics).is_some());
        assert!(cache.get((7, 101), &metrics).is_none());
        assert!(cache.get((7, 100), &metrics).is_none());
        assert_eq!(metrics.reused.get(), 1);
    }

    #[test]
    fn what_was_not_used_goes_first() {
        let (mut cache, metrics) = (Cache::new(2), Metrics::default());
        for pid in 1..=3 {
            cache.put((pid, 1), cgroup(Status::Known), &metrics);
        }
        cache.get((1, 1), &metrics);
        cache.trim(0, &metrics);
        assert_eq!(metrics.evicted.get(), 0);
        cache.trim(u64::MAX, &metrics);
        let kept = [1, 2, 3].map(|pid| cache.get((pid, 1), &metrics).is_some());
        assert_eq!(kept, [true, false, true]);
        assert_eq!(metrics.evicted.get(), 1);
    }

    #[test]
    fn a_new_cgroup_is_asked_for_again() {
        let (mut cache, metrics) = (Cache::new(2), Metrics::default());
        cache.put((1, 1), cgroup(Status::RetryLater), &metrics);
        let now = Instant::now();
        assert!(cache.is_fresh((1, 1), now, &metrics));
        assert!(!cache.is_fresh((1, 1), now + AGAIN * 2, &metrics));
        assert!(cache.get((1, 1), &metrics).is_some());
    }
}
