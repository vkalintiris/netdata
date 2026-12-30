// SPDX-License-Identifier: GPL-3.0-or-later
//! How many threads queries keep busy in the whole daemon: a query starts threads of its own only while processors
//! are left. With many requests at once, threads of single queries only cost.

use std::sync::atomic::{AtomicUsize, Ordering};

static BUSY: Budget = Budget(AtomicUsize::new(0));

/// Counts the calling thread as busy with a query, whatever the limit.
pub fn enter() -> Grant {
    BUSY.enter()
}

/// Up to `wanted` more threads, when at least `least` of the `limit` are free. Without them the query runs on its own
/// thread.
pub fn take(wanted: usize, least: usize, limit: usize) -> Option<Grant> {
    BUSY.take(wanted, least, limit)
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
    fn enter(&'static self) -> Grant {
        self.0.fetch_add(1, Ordering::Relaxed);
        Grant {
            budget: self,
            threads: 1,
        }
    }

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
        // queries on their own threads leave fewer for others, and are never refused
        let callers: Vec<_> = (0..7).map(|_| BUDGET.enter()).collect();
        assert!(BUDGET.take(4, 1, 8).is_none());
        drop(callers);
        drop(second);
        assert_eq!(BUDGET.0.load(Ordering::Relaxed), 0);
        assert!(BUDGET.take(1, 2, 8).is_none());
        assert!(BUDGET.take(0, 1, 8).is_none());
    }
}
