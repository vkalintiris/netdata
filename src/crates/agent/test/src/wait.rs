// SPDX-License-Identifier: GPL-3.0-or-later
//! Waiting for what something else does.

use std::{
    future::Future,
    panic::Location,
    time::{Duration, Instant},
};

/// Nothing that works takes as long, also on a busy machine. Only what hangs meets it, so nothing is gained by a smaller one.
pub const LIMIT: Duration = Duration::from_secs(60);

const PAUSE: Duration = Duration::from_millis(5);

/// Waits until `is_so`. `what` stands in the message when it does not come.
#[track_caller]
pub fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    wait_for(what, || is_so().then_some(()));
}

/// Waits for a value.
#[track_caller]
pub fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(start.elapsed() < LIMIT, "waited {LIMIT:?} for {what}");
        std::thread::sleep(PAUSE);
    }
}

/// Does `work` on a thread of its own, so that a test that hangs fails.
#[track_caller]
pub fn in_time<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let thread = std::thread::spawn(work);
    wait_until(what, || thread.is_finished());
    thread
        .join()
        .unwrap_or_else(|failure| std::panic::resume_unwind(failure))
}

/// [`wait_until`] for a task.
#[track_caller]
pub fn wait_until_async(what: &str, mut is_so: impl FnMut() -> bool) -> impl Future<Output = ()> {
    wait_for_async(what, move || is_so().then_some(()))
}

/// [`wait_for`] for a task.
#[track_caller]
pub fn wait_for_async<T>(
    what: &str,
    mut look: impl FnMut() -> Option<T>,
) -> impl Future<Output = T> {
    let caller = Location::caller();
    async move {
        let start = Instant::now();
        loop {
            if let Some(found) = look() {
                return found;
            }
            assert!(
                start.elapsed() < LIMIT,
                "{caller}: waited {LIMIT:?} for {what}"
            );
            tokio::time::sleep(PAUSE).await;
        }
    }
}
