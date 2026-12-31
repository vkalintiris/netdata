// SPDX-License-Identifier: GPL-3.0-or-later
//! Counters about the lookups, for the charts.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Counter(AtomicU64);

impl Counter {
    pub fn add(&self, count: usize) {
        self.0.fetch_add(count as u64, Relaxed);
    }
    pub fn set(&self, value: usize) {
        self.0.store(value as u64, Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

/// How often something took how long.
#[derive(Default)]
pub(super) struct Durations([Counter; 8]);

/// The longest duration of each bucket in milliseconds; the last bucket has all longer ones.
const BUCKETS: [u64; 7] = [1, 5, 10, 50, 100, 500, 1000];

impl Durations {
    pub fn observe(&self, took: Duration) {
        let bucket = BUCKETS
            .iter()
            .position(|limit| took <= Duration::from_millis(*limit));
        if let Some(counter) = self.0.get(bucket.unwrap_or(BUCKETS.len())) {
            counter.add(1);
        }
    }
    pub fn get(&self, bucket: usize) -> u64 {
        self.0.get(bucket).map_or(0, Counter::get)
    }
}

#[derive(Default)]
pub(super) struct Metrics {
    pub sent: Counter,
    pub responded: Counter,
    pub failed: Counter,

    pub hits: Counter,
    /// Processes that the other side does not know, or not yet.
    pub unknown: Counter,
    /// Forgotten before they were asked for.
    pub dropped: Counter,
    /// Answers dropped since the number belongs to another process now.
    pub reused: Counter,
    /// Answers dropped to make room.
    pub evicted: Counter,

    pub connects: Counter,
    pub disconnects: Counter,

    pub requests: Durations,
    pub calls: Durations,

    /// Processes in the queue now.
    pub waiting: Counter,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_is_in_one_bucket() {
        let durations = Durations::default();
        for micros in [0, 1000, 1001, 5000, 1_000_000, 1_000_001, 9_000_000] {
            durations.observe(Duration::from_micros(micros));
        }
        let all: Vec<_> = (0..8).map(|bucket| durations.get(bucket)).collect();
        assert_eq!(all, [2, 2, 0, 0, 0, 0, 1, 2]);
    }
}
