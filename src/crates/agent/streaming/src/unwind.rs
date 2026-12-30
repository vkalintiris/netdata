// SPDX-License-Identifier: GPL-3.0-or-later
//! A part that a bug stops is started again, the daemon goes on. The panic hook of the daemon says what happened.

use std::{
    future::{Future, poll_fn},
    panic::{AssertUnwindSafe, catch_unwind},
    pin::pin,
    task::Poll,
};

pub(crate) struct Panicked;

/// Runs `work` until it ends or panics. What it held is dropped. Who calls this puts right what it left behind.
pub(crate) async fn caught<F: Future>(work: F) -> Result<F::Output, Panicked> {
    let mut work = pin!(work);
    poll_fn(|context| {
        match catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(context))) {
            Ok(poll) => poll.map(Ok),
            // it is not polled again
            Err(_) => Poll::Ready(Err(Panicked)),
        }
    })
    .await
}
