// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether the higher tiers of some chart are being computed from the lower ones, for whoever waits until it is over.

use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
pub(super) struct RunningBackfills(AtomicUsize);

impl RunningBackfills {
    /// It runs while the guard lives.
    pub fn start(&self) -> Running<'_> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Running(self)
    }
    pub fn is_running(&self) -> bool {
        self.0.load(Ordering::Relaxed) > 0
    }
}

pub(super) struct Running<'a>(&'a RunningBackfills);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::Relaxed);
    }
}
