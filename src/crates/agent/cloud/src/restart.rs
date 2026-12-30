// SPDX-License-Identifier: GPL-3.0-or-later
//! A part that panics is started again after a pause, and the daemon goes on.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;
use std::time::{Duration, Instant};

const LONGEST: Duration = Duration::from_secs(60);
/// A part that ran so long after a failure starts with the short pause again.
const FORGOTTEN: Duration = Duration::from_secs(600);

/// The pauses before the restarts of one part.
#[derive(Debug)]
pub struct Restarts {
    first: Duration,
    next: Duration,
    last: Option<Instant>,
}

impl Restarts {
    pub fn new(first: Duration) -> Self {
        Self {
            first,
            next: first,
            last: None,
        }
    }

    /// How long to wait after this failure: twice as long as after the one before.
    pub fn pause(&mut self) -> Duration {
        let now = Instant::now();
        if self
            .last
            .replace(now)
            .is_some_and(|last| now.duration_since(last) >= FORGOTTEN)
        {
            self.next = self.first;
        }
        let pause = self.next;
        self.next = pause.saturating_mul(2).min(LONGEST);
        pause
    }
}

/// The output of `future`, or `None` when it panicked.
pub(crate) async fn unless_panicked<F: Future>(future: F) -> Option<F::Output> {
    let mut future = pin!(future);
    std::future::poll_fn(|context| {
        // the future is not polled again after a panic
        match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(context))) {
            Ok(poll) => poll.map(Some),
            Err(_) => Poll::Ready(None),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pauses_grow_to_a_limit() {
        let mut restarts = Restarts::new(Duration::from_secs(1));
        let pauses: Vec<_> = (0..8).map(|_| restarts.pause().as_secs()).collect();
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60]);
    }
}
