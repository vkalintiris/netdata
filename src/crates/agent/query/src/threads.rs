// SPDX-License-Identifier: GPL-3.0-or-later
//! How many threads queries keep busy in the whole daemon: a query starts threads of its own only while processors
//! are left. With many requests at once, threads of single queries only cost.
//!
//! Queries with a limit of one thread are not counted: they are parts of a larger one, whose threads are counted already.
//! Neither are the lookups of alerts ([`Evaluator`](crate::Evaluator)), which take one thread.

use std::sync::atomic::{AtomicUsize, Ordering};

static BUSY: Budget = Budget(AtomicUsize::new(0));

/// Counts the calling thread as busy with a query that may keep `limit` threads busy, and up to `more` others while so many
/// are free. It is never refused: without others the query runs on the calling thread.
pub fn claim(more: usize, limit: usize) -> Grant {
    BUSY.claim(more, limit)
}

struct Budget(AtomicUsize);

/// Threads that are counted until this is dropped.
pub struct Grant {
    budget: &'static Budget,
    counted: usize,
}

impl Grant {
    /// How many threads the caller may have busy besides its own.
    pub fn others(&self) -> usize {
        self.counted.saturating_sub(1)
    }
}

impl Budget {
    fn claim(&'static self, more: usize, limit: usize) -> Grant {
        if limit < 2 {
            return Grant {
                budget: self,
                counted: 0,
            };
        }
        let count = |busy: usize| 1 + more.min(limit.saturating_sub(busy + 1));
        // `try_update`, its new name, is newer than the compiler that this code still builds with
        #[allow(deprecated)]
        let before = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |busy| {
                Some(busy + count(busy))
            });
        let (Ok(busy) | Err(busy)) = before;
        Grant {
            budget: self,
            counted: count(busy),
        }
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.counted, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_share_the_threads_that_there_are() {
        static BUDGET: Budget = Budget(AtomicUsize::new(0));
        let busy = || BUDGET.0.load(Ordering::Relaxed);
        let first = BUDGET.claim(5, 8);
        assert_eq!((first.others(), busy()), (5, 6));
        let second = BUDGET.claim(5, 8);
        assert_eq!((second.others(), busy()), (1, 8));
        // the next ones run on their own threads, and are never refused
        let third = BUDGET.claim(5, 8);
        assert_eq!((third.others(), busy()), (0, 9));
        drop(first);
        let fourth = BUDGET.claim(15, 8);
        assert_eq!((fourth.others(), busy()), (4, 8));
        // a part of a larger query
        assert_eq!((BUDGET.claim(5, 1).others(), busy()), (0, 8));
        drop((second, third, fourth));
        assert_eq!(busy(), 0);
        assert_eq!(BUDGET.claim(0, 8).others(), 0);
    }
}
