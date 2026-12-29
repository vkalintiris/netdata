// SPDX-License-Identifier: GPL-3.0-or-later
//! Against code that panics, and against logs that repeat.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::sync::lock;

/// Runs `work`, and returns the message of a panic in it. The caller must not trust what `work` was changing.
pub fn contain<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(work)).map_err(|panic| {
        let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
        text.or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic without a message".to_owned())
    })
}

/// What can happen thousands of times is logged once per `every`.
#[derive(Debug)]
pub struct RateLimit {
    every: Duration,
    last: Mutex<Option<Instant>>,
}

impl RateLimit {
    pub const fn new(every: Duration) -> Self {
        Self {
            every,
            last: Mutex::new(None),
        }
    }

    /// Whether to log now.
    pub fn ready(&self) -> bool {
        let mut last = lock(&self.last);
        let ready = last.is_none_or(|last| last.elapsed() >= self.every);
        if ready {
            *last = Some(Instant::now());
        }
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_its_message() {
        assert_eq!(contain(|| 1), Ok(1));
        assert_eq!(contain(|| panic!("no {}", 1)), Err::<(), _>("no 1".into()));
        assert_eq!(contain(|| panic!("no")), Err::<(), _>("no".into()));
    }

    #[test]
    fn repeated_messages_are_limited() {
        let limit = RateLimit::new(Duration::from_secs(3600));
        assert!(limit.ready());
        assert!(!limit.ready());
        assert!(RateLimit::new(Duration::ZERO).ready());
    }
}
