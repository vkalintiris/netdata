// SPDX-License-Identifier: GPL-3.0-or-later
//! Tells the daemon about rotation, from a thread of its own.
//!
//! The callback may do anything with the engine: wait for it, or drop it. So nothing in the engine ever waits for this
//! thread, and no lock is held while the callback runs.

use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use nd_base::STORAGE_TIERS;
use tracing::error;

use super::guard::contain;
use super::sync::{lock, wait};

type Callback = Arc<dyn Fn(usize) + Send + Sync>;

#[derive(Default)]
struct Pending {
    /// Calls that are due, by tier.
    calls: [u64; STORAGE_TIERS],
    stop: bool,
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    changed: Condvar,
}

pub struct Notifier(Arc<Shared>);

impl Notifier {
    pub fn start(callback: Callback) -> io::Result<Self> {
        let shared = Arc::<Shared>::default();
        let notifier = Self(Arc::clone(&shared));
        thread::Builder::new()
            .name("DBENGINE-N".into())
            .spawn(move || shared.run(&callback))?;
        Ok(notifier)
    }

    pub fn rotated(&self, tier: usize) {
        if let Some(calls) = lock(&self.0.pending).calls.get_mut(tier) {
            *calls += 1;
        }
        self.0.changed.notify_one();
    }

    /// No further call starts. One that is running goes on.
    pub fn stop(&self) {
        lock(&self.0.pending).stop = true;
        self.0.changed.notify_one();
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Shared {
    fn run(&self, callback: &Callback) {
        while let Some(tier) = self.next() {
            if let Err(panic) = contain(|| callback(tier)) {
                error!(
                    tier,
                    "DBENGINE: the callback for rotation panicked: {panic}"
                );
            }
        }
    }

    fn next(&self) -> Option<usize> {
        let mut pending = lock(&self.pending);
        loop {
            if pending.stop {
                return None;
            }
            let mut due = pending.calls.iter_mut().enumerate();
            if let Some((tier, calls)) = due.find(|(_, calls)| **calls > 0) {
                *calls -= 1;
                return Some(tier);
            }
            pending = wait(&self.changed, pending);
        }
    }
}
