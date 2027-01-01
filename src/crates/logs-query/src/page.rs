// SPDX-License-Identifier: GPL-3.0-or-later
//! Which rows of a scan make up one page, and in which order.
//!
//! Pages are linked by timestamp: a request names the last timestamp it has, and the next page
//! starts strictly after it. That works only when a timestamp identifies one row, but rows
//! may share a timestamp. [`RowClock`] therefore gives every row a time of its own, derived
//! only from the rows scanned before it, so each page of a query computes the same times.

/// The way that rows are read in, which is also the way that pages follow each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// From the oldest to the newest.
    Forward,
    /// From the newest to the oldest.
    Backward,
}

/// What a page is made of.
pub trait PageRow {
    /// The time that [`RowClock`] gave.
    fn page_time(&self) -> u64;
}

/// Rows that share the timestamp at the end of a page stay on it, past the limit, or no page would
/// return them. The cap bounds memory for sources where a few timestamps repeat without end.
const MAX_ROWS_TIED_WITH_PAGE_END: usize = 1000;

/// The part of the query window to take rows from. Both bounds are exclusive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Page {
    pub newer_than_usec: Option<u64>,
    pub older_than_usec: Option<u64>,
    /// Leave the rows outside the page out of facets and histogram too, and do not scan further
    /// than the page needs.
    pub ignore_rows_outside: bool,
}

impl Page {
    #[inline]
    pub fn contains(&self, page_time: u64) -> bool {
        self.newer_than_usec.is_none_or(|bound| page_time > bound)
            && self.older_than_usec.is_none_or(|bound| page_time < bound)
    }

    /// True when a row at `page_time` must not be counted at all.
    pub fn ignores(&self, page_time: u64) -> bool {
        self.ignore_rows_outside && !self.contains(page_time)
    }

    /// The query window, narrowed to what the scan has to read.
    pub fn scan_window(
        &self,
        after: Option<u64>,
        before: Option<u64>,
    ) -> (Option<u64>, Option<u64>) {
        if !self.ignore_rows_outside {
            return (after, before);
        }
        (
            after.max(self.newer_than_usec),
            match (before, self.older_than_usec) {
                (Some(before), Some(bound)) => Some(before.min(bound)),
                (before, bound) => before.or(bound),
            },
        )
    }
}

/// Gives rows with the same timestamp times that differ by a microsecond, in scan order.
#[derive(Debug)]
pub struct RowClock {
    direction: Direction,
    after: Option<u64>,
    before: Option<u64>,
    newer_than: Option<u64>,
    /// Range of times given since the last row that had a timestamp of its own.
    used: Option<(u64, u64)>,
}

impl RowClock {
    pub fn new(direction: Direction, after: Option<u64>, before: Option<u64>, page: &Page) -> Self {
        Self {
            direction,
            after,
            before,
            newer_than: page.newer_than_usec,
            used: None,
        }
    }

    #[inline]
    pub fn page_time(&mut self, realtime_usec: u64) -> u64 {
        let time = match (&mut self.used, self.direction) {
            (Some((from, to)), Direction::Backward) if (*from..=*to).contains(&realtime_usec) => {
                *from = from.saturating_sub(1);
                *from
            }
            (Some((from, to)), Direction::Forward) if (*from..=*to).contains(&realtime_usec) => {
                *to = to.saturating_add(1);
                *to
            }
            (used, _) => {
                *used = Some((realtime_usec, realtime_usec));
                realtime_usec
            }
        };
        // A row must not leave the query window, nor fall behind a bound that its own timestamp is
        // past: a time outside the window is not a valid anchor for the next page.
        match self.direction {
            Direction::Backward => {
                let past_bound = self
                    .newer_than
                    .filter(|bound| realtime_usec > *bound)
                    .map(|bound| bound + 1);
                time.max(self.after.max(past_bound).unwrap_or(0))
            }
            Direction::Forward => time.min(self.before.unwrap_or(u64::MAX)),
        }
    }
}

/// True when a row at `page_time` belongs to the best `limit` rows seen so far. `rows` is in page
/// order: newest first for a backward query, oldest first for a forward one.
pub fn page_accepts<R: PageRow>(
    rows: &[R],
    limit: usize,
    direction: Direction,
    page_time: u64,
) -> bool {
    if limit == 0 {
        return false;
    }
    let Some(last) = rows.get(limit - 1) else {
        return true;
    };
    if page_time == last.page_time() {
        return rows.len() < limit.saturating_add(MAX_ROWS_TIED_WITH_PAGE_END);
    }
    is_before_in_page(direction, page_time, last.page_time())
}

/// Adds a row that [`page_accepts`] took, after the rows with the same time.
pub fn insert_page_row<R: PageRow>(rows: &mut Vec<R>, limit: usize, direction: Direction, row: R) {
    let page_time = row.page_time();
    let position =
        rows.partition_point(|other| !is_before_in_page(direction, page_time, other.page_time()));
    rows.insert(position, row);
    let Some(page_end) = rows.get(limit.saturating_sub(1)).map(|row| row.page_time()) else {
        return;
    };
    while rows.len() > limit && rows.last().is_some_and(|row| row.page_time() != page_end) {
        rows.pop();
    }
}

fn is_before_in_page(direction: Direction, left: u64, right: u64) -> bool {
    match direction {
        Direction::Backward => left > right,
        Direction::Forward => left < right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Row(u64, String);

    impl PageRow for Row {
        fn page_time(&self) -> u64 {
            self.0
        }
    }

    fn times(direction: Direction, page: Page, realtimes: &[u64]) -> Vec<u64> {
        let mut clock = RowClock::new(direction, Some(50), Some(150), &page);
        realtimes
            .iter()
            .map(|realtime| clock.page_time(*realtime))
            .collect()
    }

    fn page_of(limit: usize, direction: Direction, page_times: &[u64]) -> Vec<(u64, String)> {
        let mut rows = Vec::new();
        for (index, page_time) in page_times.iter().enumerate() {
            if page_accepts(&rows, limit, direction, *page_time) {
                insert_page_row(
                    &mut rows,
                    limit,
                    direction,
                    Row(*page_time, index.to_string()),
                );
            }
        }
        rows.into_iter().map(|row| (row.0, row.1)).collect()
    }

    #[test]
    fn repeated_timestamps_become_unique_in_scan_direction() {
        let page = Page::default();
        assert_eq!(
            times(Direction::Backward, page, &[100, 100, 100, 99, 90]),
            [100, 99, 98, 97, 90]
        );
        assert_eq!(
            times(Direction::Forward, page, &[90, 100, 100, 100, 101]),
            [90, 100, 101, 102, 103]
        );
    }

    #[test]
    fn row_times_stay_inside_the_window_and_past_the_tail_bound() {
        let page = Page::default();
        assert_eq!(
            times(Direction::Backward, page, &[51, 51, 51]),
            [51, 50, 50]
        );
        assert_eq!(
            times(Direction::Forward, page, &[149, 149, 149]),
            [149, 150, 150]
        );
        let tail = Page {
            newer_than_usec: Some(100),
            ..Page::default()
        };
        // Three new rows, then the row the previous poll ended with, which stays out.
        let polled = times(Direction::Backward, tail, &[101, 101, 101, 100]);
        assert_eq!(polled[..3], [101, 101, 101]);
        assert!(!tail.contains(polled[3]));
    }

    #[test]
    fn page_keeps_the_best_rows_and_the_ties_at_its_end() {
        let ids =
            |rows: Vec<(u64, String)>| -> String { rows.into_iter().map(|(_, id)| id).collect() };
        assert_eq!(
            ids(page_of(2, Direction::Backward, &[10, 30, 20, 40])),
            "31"
        );
        assert_eq!(ids(page_of(2, Direction::Forward, &[10, 30, 20, 5])), "30");
        assert_eq!(
            ids(page_of(2, Direction::Backward, &[30, 20, 20, 10, 20])),
            "0124"
        );
        assert_eq!(
            ids(page_of(2, Direction::Backward, &[20, 20, 20, 30])),
            "3012"
        );
        assert_eq!(
            ids(page_of(2, Direction::Backward, &[20, 20, 30, 40])),
            "32"
        );
        assert!(page_of(0, Direction::Backward, &[10]).is_empty());
    }

    #[test]
    fn scan_window_is_narrowed_only_when_outside_rows_are_ignored() {
        let mut page = Page {
            newer_than_usec: Some(60),
            older_than_usec: Some(90),
            ignore_rows_outside: false,
        };
        assert_eq!(page.scan_window(Some(50), None), (Some(50), None));
        page.ignore_rows_outside = true;
        assert_eq!(page.scan_window(Some(50), None), (Some(60), Some(90)));
        assert_eq!(page.scan_window(Some(70), Some(80)), (Some(70), Some(80)));
    }
}
