// SPDX-License-Identifier: GPL-3.0-or-later
//! Accounts of memory that cannot drift.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The bytes that a page has added to a counter. It takes away exactly those, whatever the page has become since.
#[derive(Debug)]
#[must_use = "it must be ended, or the counter keeps the bytes"]
pub struct Charge(u64);

impl Charge {
    pub fn new(counter: &AtomicU64, bytes: usize) -> Self {
        counter.fetch_add(bytes as u64, Relaxed);
        Self(bytes as u64)
    }

    /// The page has another size now.
    pub fn set(&mut self, counter: &AtomicU64, bytes: usize) {
        let bytes = bytes as u64;
        if bytes > self.0 {
            counter.fetch_add(bytes - self.0, Relaxed);
        } else if bytes < self.0 {
            counter.fetch_sub(self.0 - bytes, Relaxed);
        }
        self.0 = bytes;
    }

    pub fn end(self, counter: &AtomicU64) {
        counter.fetch_sub(self.0, Relaxed);
    }
}
