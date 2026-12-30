// SPDX-License-Identifier: GPL-3.0-or-later
//! The limits of a request as the query engines take them, and their failures as answers.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use nd_query::QueryError;

use crate::call::Control;
use crate::error::ApiError;

/// How often the client is looked for, and progress told.
const EVERY: Duration = Duration::from_millis(50);

/// Runs `work` with a flag that is set once the client went away. `tick` runs on the watching thread now and then, and
/// once more at the end.
pub(crate) fn watched<T>(
    control: &Control<'_>,
    tick: Option<&(dyn Fn() + Sync)>,
    work: impl FnOnce(&AtomicBool) -> T,
) -> T {
    let cancelled = AtomicBool::new(control.cancelled());
    if control.gone.is_none() && tick.is_none() {
        return work(&cancelled);
    }
    let (done, wait) = mpsc::channel::<()>();
    let result = std::thread::scope(|scope| {
        let flag = &cancelled;
        // a query that can get no thread for it runs unwatched, within its time limit
        let _watcher = std::thread::Builder::new().spawn_scoped(scope, move || {
            while wait.recv_timeout(EVERY) == Err(RecvTimeoutError::Timeout) {
                if control.cancelled() {
                    flag.store(true, Relaxed);
                }
                if let Some(tick) = tick {
                    tick();
                }
            }
        });
        // the watcher ends when the sender is dropped, also when `work` panics
        let _done = done;
        work(flag)
    });
    if let Some(tick) = tick {
        tick();
    }
    result
}

/// The answer of a failed query. `failed` is what the version says when the query could not be made at all.
pub(crate) fn query_error(error: QueryError, failed: &str) -> ApiError {
    match error {
        QueryError::Timeout => ApiError::Timeout,
        QueryError::Cancelled => ApiError::Cancelled,
        QueryError::InvalidCondition | QueryError::TooLarge => {
            ApiError::bad_request(error.to_string())
        }
        QueryError::InvalidWindow | QueryError::Internal => ApiError::new(500, failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_that_leaves_sets_the_flag() {
        let left = AtomicBool::new(false);
        let gone = || left.load(Relaxed);
        let control = Control {
            deadline: None,
            gone: Some(&gone),
        };
        watched(&control, None, |cancelled| {
            assert!(!cancelled.load(Relaxed));
            left.store(true, Relaxed);
            while !cancelled.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }

    #[test]
    fn failures_as_answers() {
        assert_eq!(query_error(QueryError::Timeout, "x"), ApiError::Timeout);
        assert_eq!(
            query_error(QueryError::TooLarge, "x"),
            ApiError::bad_request("Query result is too large")
        );
        assert_eq!(
            query_error(QueryError::Internal, "x"),
            ApiError::new(500, "x")
        );
    }
}
