// SPDX-License-Identifier: GPL-3.0-or-later
//! The numbers beside a page: how many rows match, and how many are before and after the page.

use crate::{Direction, Request};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// How many rows match, and how many of them are on each side of the page.
#[derive(Clone, Copy, Debug, Default)]
pub struct PageCounts {
    pub matched: u64,
    pub before: u64,
    pub after: u64,
}

/// Newer rows are before the page, older ones after it, whatever the direction.
enum Side {
    Before,
    After,
}

#[derive(Debug)]
enum PageHeap {
    Backward(BinaryHeap<Reverse<u64>>),
    Forward(BinaryHeap<u64>),
}

/// Knows the times on the page, while rows come in any order, and counts those that are not on it.
#[derive(Debug)]
pub struct PageCounter {
    direction: Direction,
    anchor_start_usec: Option<u64>,
    anchor_stop_usec: Option<u64>,
    limit: usize,
    heap: PageHeap,
    oldest_retained_usec: Option<u64>,
    newest_retained_usec: Option<u64>,
    matched: u64,
    skips_before: u64,
    skips_after: u64,
    shifts: u64,
}

impl PageCounter {
    pub fn for_request(request: &Request) -> Self {
        let (anchor_start_usec, anchor_stop_usec) = if request.tail {
            (None, request.anchor)
        } else {
            (request.anchor, None)
        };
        let heap = match request.direction {
            Direction::Backward => PageHeap::Backward(BinaryHeap::new()),
            Direction::Forward => PageHeap::Forward(BinaryHeap::new()),
        };
        Self {
            direction: request.direction,
            anchor_start_usec,
            anchor_stop_usec,
            limit: request.limit,
            heap,
            oldest_retained_usec: None,
            newest_retained_usec: None,
            matched: 0,
            skips_before: 0,
            skips_after: 0,
            shifts: 0,
        }
    }

    /// True when a row at this time may be shown, so that it must be read whole.
    pub fn candidate_to_keep(&self, realtime_usec: u64) -> bool {
        if self.limit == 0 {
            return false;
        }
        // Entries before the anchor count too while the page has room. Without them the scan spends
        // its sampling budget, and ends, before it gets to the page.
        if self.retained_len() < self.limit {
            return true;
        }
        self.side_of_page(realtime_usec).is_none()
            && self
                .oldest_retained_usec
                .zip(self.newest_retained_usec)
                .is_some_and(|(oldest, newest)| realtime_usec >= oldest && realtime_usec <= newest)
    }

    pub fn observe(&mut self, realtime_usec: u64) {
        if !self.entry_within_anchor(realtime_usec) || self.limit == 0 {
            return;
        }
        self.matched = self.matched.saturating_add(1);
        match (&mut self.heap, self.direction) {
            (PageHeap::Backward(heap), Direction::Backward) => {
                if heap.len() < self.limit {
                    heap.push(Reverse(realtime_usec));
                    self.add_retained_bound(realtime_usec);
                    return;
                }
                let Some(Reverse(oldest)) = heap.peek().copied() else {
                    heap.push(Reverse(realtime_usec));
                    self.refresh_retained_bounds();
                    return;
                };
                if realtime_usec < oldest {
                    self.skips_after = self.skips_after.saturating_add(1);
                    return;
                }
                heap.pop();
                heap.push(Reverse(realtime_usec));
                self.refresh_retained_bounds();
                if realtime_usec > oldest {
                    self.shifts = self.shifts.saturating_add(1);
                }
            }
            (PageHeap::Forward(heap), Direction::Forward) => {
                if heap.len() < self.limit {
                    heap.push(realtime_usec);
                    self.add_retained_bound(realtime_usec);
                    return;
                }
                let Some(newest) = heap.peek().copied() else {
                    heap.push(realtime_usec);
                    self.refresh_retained_bounds();
                    return;
                };
                if realtime_usec > newest {
                    self.skips_before = self.skips_before.saturating_add(1);
                    return;
                }
                heap.pop();
                heap.push(realtime_usec);
                self.refresh_retained_bounds();
                if realtime_usec < newest {
                    self.shifts = self.shifts.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    fn retained_len(&self) -> usize {
        match &self.heap {
            PageHeap::Backward(heap) => heap.len(),
            PageHeap::Forward(heap) => heap.len(),
        }
    }

    fn add_retained_bound(&mut self, realtime_usec: u64) {
        self.oldest_retained_usec = Some(
            self.oldest_retained_usec
                .map_or(realtime_usec, |current| current.min(realtime_usec)),
        );
        self.newest_retained_usec = Some(
            self.newest_retained_usec
                .map_or(realtime_usec, |current| current.max(realtime_usec)),
        );
    }

    fn refresh_retained_bounds(&mut self) {
        let (oldest, newest) = match &self.heap {
            PageHeap::Backward(heap) => heap
                .iter()
                .map(|Reverse(usec)| *usec)
                .fold((None, None), retained_bounds_fold),
            PageHeap::Forward(heap) => heap
                .iter()
                .copied()
                .fold((None, None), retained_bounds_fold),
        };
        self.oldest_retained_usec = oldest;
        self.newest_retained_usec = newest;
    }

    /// Counts the rows that the anchors leave out.
    fn entry_within_anchor(&mut self, realtime_usec: u64) -> bool {
        match self.side_of_page(realtime_usec) {
            None => return true,
            Some(Side::Before) => self.skips_before = self.skips_before.saturating_add(1),
            Some(Side::After) => self.skips_after = self.skips_after.saturating_add(1),
        }
        false
    }

    /// The side on which the anchors leave out a row, if they do.
    fn side_of_page(&self, realtime_usec: u64) -> Option<Side> {
        let (start, stop) = (self.anchor_start_usec, self.anchor_stop_usec);
        match self.direction {
            Direction::Backward if start.is_some_and(|anchor| realtime_usec >= anchor) => {
                Some(Side::Before)
            }
            Direction::Backward if stop.is_some_and(|anchor| realtime_usec <= anchor) => {
                Some(Side::After)
            }
            Direction::Forward if start.is_some_and(|anchor| realtime_usec <= anchor) => {
                Some(Side::After)
            }
            Direction::Forward if stop.is_some_and(|anchor| realtime_usec >= anchor) => {
                Some(Side::Before)
            }
            _ => None,
        }
    }

    pub fn counters(&self) -> PageCounts {
        PageCounts {
            matched: self.matched,
            before: self.skips_before,
            after: self.skips_after.saturating_add(self.shifts),
        }
    }

    /// True when the page is full and rows at this time and after it in the scan cannot change it.
    pub fn is_past_page(&self, realtime_usec: u64, slack_usec: u64) -> bool {
        if self.limit == 0 {
            return false;
        }
        match (&self.heap, self.direction) {
            (PageHeap::Backward(heap), Direction::Backward) => {
                if heap.len() < self.limit {
                    return false;
                }
                heap.peek().is_some_and(|Reverse(oldest)| {
                    realtime_usec < oldest.saturating_sub(slack_usec)
                })
            }
            (PageHeap::Forward(heap), Direction::Forward) => {
                if heap.len() < self.limit {
                    return false;
                }
                heap.peek()
                    .is_some_and(|newest| realtime_usec > newest.saturating_add(slack_usec))
            }
            _ => false,
        }
    }
}

fn retained_bounds_fold(
    (oldest, newest): (Option<u64>, Option<u64>),
    realtime_usec: u64,
) -> (Option<u64>, Option<u64>) {
    (
        Some(oldest.map_or(realtime_usec, |current| current.min(realtime_usec))),
        Some(newest.map_or(realtime_usec, |current| current.max(realtime_usec))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::function;
    use serde_json::json;

    #[test]
    fn page_window_counts_forward_anchor() {
        let request = Request::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_005_000_000u64,
                "direction": "forward",
                "last": 2
            }),
            &function(),
        )
        .expect("parse request");
        let mut window = PageCounter::for_request(&request);

        for realtime_usec in [
            1_700_000_003_000_000,
            1_700_000_004_000_000,
            1_700_000_006_000_000,
            1_700_000_007_000_000,
            1_700_000_008_000_000,
        ] {
            window.observe(realtime_usec);
        }

        let counters = window.counters();
        assert_eq!(counters.matched, 3);
        assert_eq!(counters.before, 1);
        assert_eq!(counters.after, 2);
    }

    #[test]
    fn page_window_counts_backward_anchor() {
        let request = Request::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_008_000_000u64,
                "direction": "backward",
                "last": 2
            }),
            &function(),
        )
        .expect("parse request");
        let mut window = PageCounter::for_request(&request);

        for realtime_usec in [
            1_700_000_009_000_000,
            1_700_000_007_000_000,
            1_700_000_006_000_000,
            1_700_000_005_000_000,
        ] {
            window.observe(realtime_usec);
        }

        let counters = window.counters();
        assert_eq!(counters.matched, 3);
        assert_eq!(counters.before, 1);
        assert_eq!(counters.after, 1);
    }

    #[test]
    fn page_window_counts_tail_anchor() {
        let request = Request::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_008_000_000u64,
                "if_modified_since": 1_700_000_008_000_000u64,
                "data_only": true,
                "tail": true,
                "last": 2
            }),
            &function(),
        )
        .expect("parse request");
        let mut window = PageCounter::for_request(&request);

        for realtime_usec in [
            1_700_000_009_000_000,
            1_700_000_008_000_000,
            1_700_000_007_000_000,
        ] {
            window.observe(realtime_usec);
        }

        let counters = window.counters();
        assert_eq!(counters.matched, 1);
        assert_eq!(counters.before, 0);
        assert_eq!(counters.after, 2);
    }

    #[test]
    fn a_page_far_from_the_start_of_a_sampled_scan_is_not_skipped() {
        let request = Request::parse(
            &json!({"anchor": 1_700_000_500_000_000_u64, "last": 2,
                "after": 1_700_000_000, "before": 1_700_001_000}),
            &function(),
        )
        .expect("parse request");
        let mut window = PageCounter::for_request(&request);
        let anchor = request.anchor.expect("anchor");
        assert!(window.candidate_to_keep(anchor + 1));
        window.observe(anchor - 10);
        window.observe(anchor - 20);
        assert!(window.candidate_to_keep(anchor - 15));
        assert!(!window.candidate_to_keep(anchor + 1));
        assert!(!window.candidate_to_keep(anchor - 30));
    }
}
