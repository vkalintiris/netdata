// SPDX-License-Identifier: GPL-3.0-or-later
//! The pace at which children start. A child that connects sends the definitions of all its charts at once, and hundreds of
//! children come back together when a parent restarts. So only a few at a time are read until their definitions are over;
//! the others wait with their data in the socket. The C daemon starts one child in each thread every 5 seconds.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

/// The definitions are over when no more came for so long.
const QUIET: Duration = Duration::from_secs(1);
/// The next child does not wait longer than that.
const LONGEST: Duration = Duration::from_secs(5);

pub(super) struct Gate {
    turns: Arc<Semaphore>,
    backfilling: AtomicUsize,
}

impl Gate {
    pub fn new(at_once: usize) -> Self {
        Self {
            turns: Arc::new(Semaphore::new(at_once.max(1))),
            backfilling: AtomicUsize::new(0),
        }
    }
    /// Children start in the order they came.
    pub async fn enter(&self) -> Turn {
        // it is never closed; without a permit the child would just start early
        let permit = self.turns.clone().acquire_owned().await.ok();
        let now = Instant::now();
        Turn {
            permit,
            since: now,
            last: now,
        }
    }
    /// The higher tiers of a chart are computed from the lower ones while the guard lives.
    pub fn backfill(&self) -> Backfilling<'_> {
        self.backfilling.fetch_add(1, Ordering::Relaxed);
        Backfilling(self)
    }
    pub fn is_backfilling(&self) -> bool {
        self.backfilling.load(Ordering::Relaxed) > 0
    }
}

pub(super) struct Backfilling<'a>(&'a Gate);

impl Drop for Backfilling<'_> {
    fn drop(&mut self) {
        self.0.backfilling.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Lets the next child start when it is dropped or [`Turn::check`] finds that the definitions are over.
pub(super) struct Turn {
    permit: Option<OwnedSemaphorePermit>,
    since: Instant,
    last: Instant,
}

impl Turn {
    pub fn defined(&mut self) {
        if self.permit.is_some() {
            self.last = Instant::now();
        }
    }
    pub fn check(&mut self) {
        if self.last.elapsed() >= QUIET || self.since.elapsed() >= LONGEST {
            self.permit = None;
        }
    }
}
