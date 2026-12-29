// SPDX-License-Identifier: GPL-3.0-or-later
//! A query over samples that were copied out of the ring when it started.

use nd_base::{Seconds, SnFlags, StorageNumber, StoragePoint};
use nd_storage::Cursor;

use crate::ring::Window;

pub(crate) struct MemCursor {
    samples: std::vec::IntoIter<StorageNumber>,
    /// The times of the first of `samples`, and of the newest sample the ring had.
    first: Seconds,
    last: Seconds,
    /// The end of the next point. The points are `step` apart from the start of the query, not from the samples.
    next: Seconds,
    before: Seconds,
    step: Seconds,
    done: bool,
}

impl MemCursor {
    pub(crate) fn new(window: Window, after: Seconds, before: Seconds, update_every: u32) -> Self {
        Self {
            samples: window.samples.into_iter(),
            first: window.first,
            last: window.last,
            next: after,
            before,
            step: Seconds::from(update_every),
            done: false,
        }
    }

    fn point(&mut self) -> Option<StoragePoint> {
        let end_time = self.next;
        if self.done || end_time > self.before {
            return None;
        }
        match end_time.checked_add(self.step) {
            Some(next) => self.next = next,
            None => self.done = true,
        }
        let gap = StoragePoint {
            start_time: end_time.saturating_sub(self.step),
            end_time,
            ..StoragePoint::GAP
        };
        if end_time < self.first || end_time > self.last {
            return Some(gap);
        }
        let Some(number) = self.samples.next() else {
            return Some(gap);
        };
        let value = number.unpack();
        Some(StoragePoint {
            min: value,
            max: value,
            sum: value,
            anomaly_count: u32::from(number.is_anomalous()),
            flags: number.flags().with(SnFlags::ORDINARY_SOURCE),
            ..gap
        })
    }
}

impl Cursor for MemCursor {
    fn next(&mut self) -> Option<StoragePoint> {
        self.point()
    }

    fn next_batch(&mut self, out: &mut [StoragePoint]) -> usize {
        let mut count = 0;
        for slot in out {
            let Some(point) = self.point() else { break };
            *slot = point;
            count += 1;
        }
        count
    }

    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.before
    }
}
