// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-agent/src/stop.rs at 5e09cda807, without the poll for C.
//! Ending work early.
use std::{
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

/// Why work ended early.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interrupted {
    /// The flag was set.
    Cancelled,
    /// The time was over.
    Deadline,
}

/// Tells long work when to end: when a flag is set, or when the time is over.
///
/// The first interruption stays: later checks give the same, whatever happens to the flag.
pub struct Stop<'a> {
    flag: &'a AtomicBool,
    deadline: Option<Instant>,
    first: Cell<Option<Interrupted>>,
}

impl<'a> Stop<'a> {
    /// Without a deadline there is no limit of time.
    pub fn new(flag: &'a AtomicBool, deadline: Option<Instant>) -> Self {
        Self {
            flag,
            deadline,
            first: Cell::new(None),
        }
    }

    /// For work that nobody ends.
    pub fn never() -> Stop<'static> {
        static NEVER: AtomicBool = AtomicBool::new(false);
        Stop::new(&NEVER, None)
    }

    /// Whether the work goes on. Looks at the flag, and at the clock when there is a deadline.
    pub fn check(&self) -> Result<(), Interrupted> {
        if self.first.get().is_none() {
            if self.flag.load(Ordering::Acquire) {
                self.first.set(Some(Interrupted::Cancelled));
            } else if self.deadline.is_some_and(|end| Instant::now() >= end) {
                self.first.set(Some(Interrupted::Deadline));
            }
        }
        self.first.get().map_or(Ok(()), Err)
    }

    /// The interruption that an earlier check found. It does not look again.
    pub fn interrupted(&self) -> Option<Interrupted> {
        self.first.get()
    }
}
