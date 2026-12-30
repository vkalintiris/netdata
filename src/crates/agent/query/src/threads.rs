// SPDX-License-Identifier: GPL-3.0-or-later
//! The threads that queries start besides their own, limited for the whole daemon: without a common limit each thread
//! of the web server would start one per processor.

use std::sync::atomic::{AtomicUsize, Ordering};

static STARTED: Budget = Budget(AtomicUsize::new(0));

/// Up to `wanted` threads, when at least `least` of the `limit` are free. Without them the query runs on its own thread.
pub fn take(wanted: usize, least: usize, limit: usize) -> Option<Grant> {
    STARTED.take(wanted, least, limit)
}

struct Budget(AtomicUsize);

/// Threads of the budget, returned when dropped.
pub struct Grant {
    budget: &'static Budget,
    threads: usize,
}

impl Grant {
    pub fn threads(&self) -> usize {
        self.threads
    }
}

impl Budget {
    fn take(&'static self, wanted: usize, least: usize, limit: usize) -> Option<Grant> {
        let grant = |used: usize| wanted.min(limit.saturating_sub(used));
        // `try_update`, its new name, is newer than the compiler that this code still builds with
        #[allow(deprecated)]
        let used = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                (grant(used) >= least.max(1)).then(|| used + grant(used))
            });
        used.ok().map(|used| Grant {
            budget: self,
            threads: grant(used),
        })
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.threads, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_share_the_threads_that_there_are() {
        static BUDGET: Budget = Budget(AtomicUsize::new(0));
        let first = BUDGET.take(6, 2, 8).unwrap();
        assert_eq!(first.threads(), 6);
        let second = BUDGET.take(6, 2, 8).unwrap();
        assert_eq!(second.threads(), 2);
        // and the next one runs on its own thread
        assert!(BUDGET.take(6, 1, 8).is_none());
        drop(first);
        assert_eq!(BUDGET.take(16, 2, 8).map(|grant| grant.threads()), Some(6));
        drop(second);
        assert_eq!(BUDGET.0.load(Ordering::Relaxed), 0);
        assert!(BUDGET.take(1, 2, 8).is_none());
        assert!(BUDGET.take(0, 1, 8).is_none());
    }
}
