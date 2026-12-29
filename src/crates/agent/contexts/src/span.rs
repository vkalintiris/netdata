// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use nd_base::Seconds;
use nd_storage::Retention;

/// The time that has data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub first: Seconds,
    /// The last sample that is known of. While `collected`, there are newer ones: use [`Span::last_at`].
    pub last: Seconds,
    pub collected: bool,
}

impl Span {
    /// The end of the data for somebody who asks at `now`.
    pub fn last_at(&self, now: Seconds) -> Seconds {
        if self.collected {
            now.max(self.last)
        } else {
            self.last
        }
    }
    /// Whether a query of this window could find something. A sample covers an interval, so two of them are allowed at
    /// each end (`query_matches_retention()`).
    pub fn overlaps(&self, window: Window, now: Seconds, update_every: u32) -> bool {
        let slack = 2 * Seconds::from(update_every);
        self.first - slack <= window.before && self.last_at(now) + slack >= window.after
    }
    pub(crate) fn join(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(Self {
                first: a.first.min(b.first),
                last: a.last.max(b.last),
                collected: a.collected || b.collected,
            }),
            (a, b) => a.or(b),
        }
    }
}

/// Both ends included, in seconds since the epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub after: Seconds,
    pub before: Seconds,
}

/// A retention that is read and written in one step. 32 bits for each time last until 2106, and there are millions.
#[derive(Debug, Default)]
pub(crate) struct AtomicRetention(AtomicU64);

fn short(time: Seconds) -> u64 {
    u64::from(u32::try_from(time.max(0)).unwrap_or(u32::MAX))
}

impl AtomicRetention {
    pub fn new(retention: Option<Retention>) -> Self {
        let new = Self::default();
        new.store(retention);
        new
    }
    pub fn load(&self) -> Option<Retention> {
        let packed = self.0.load(Relaxed);
        (packed != 0).then_some(Retention {
            first: (packed >> 32).cast_signed(),
            last: (packed & u64::from(u32::MAX)).cast_signed(),
        })
    }
    pub fn store(&self, retention: Option<Retention>) {
        let packed = retention.map_or(0, |r| short(r.first) << 32 | short(r.last));
        self.0.store(packed, Relaxed);
    }
}
