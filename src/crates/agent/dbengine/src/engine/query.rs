// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries of one tier: points in time order.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use nd_base::{Seconds, StoragePoint};
use nd_storage::{Cursor, Priority};

use super::file::PageRef;
use super::live::{MetricRef, PageData};
use super::sync::lock;
use super::warn_read;
use crate::page;

/// Pages that are read ahead of a query.
const AHEAD: usize = 8;

/// A page, and the first and the last of its samples that are served.
pub struct Part {
    pub(crate) page: PageRef,
    pub(crate) first: Seconds,
    pub(crate) last: Seconds,
}

/// Where to look for the next page after the end of one.
#[derive(Clone, Copy)]
pub enum After {
    /// The next second.
    Second,
    /// One step of the page later, as the queries of C. After a change to a shorter interval they miss the first samples.
    Step,
}

/// What serves a range, in time order. `pages` are in the order of their start.
///
/// Where pages overlap, because a clock was wrong, the one written later is served as a whole, and the others outside of it.
/// The sample of another one that reaches into its first interval is left out. A page with one sample covers only its
/// second: its interval is not its own, but what was known of the metric when the page was read.
pub fn choose(pages: Vec<PageRef>, first: Seconds, last: Seconds, after: After) -> Vec<Part> {
    let step = |page: &PageRef| match page.start == page.end {
        true => 1,
        false => Seconds::from(page.update_every.max(1)),
    };
    let mut parts = Vec::with_capacity(pages.len());
    let mut later: VecDeque<_> = pages.into();
    let mut covering: Vec<PageRef> = Vec::new();
    let mut now = first;
    while now <= last {
        let started = later.iter().take_while(|page| page.start <= now).count();
        covering.extend(later.drain(..started));
        covering.retain(|page| page.end >= now);
        let Some(best) = (0..covering.len()).max_by_key(|&i| covering[i].written) else {
            match later.front() {
                Some(page) => now = page.start,
                None => break,
            }
            continue;
        };
        let page = covering.swap_remove(best);
        let distance = now - page.start;
        // the first page also has what is before the range
        let from = match now == first {
            true => page.start,
            false => now + (-distance).rem_euclid(step(&page)),
        };
        let next = later
            .iter()
            .take_while(|other| other.start <= page.end)
            .find(|other| other.written > page.written);
        let to = match next {
            Some(next) => {
                now = next.start;
                let end = next.start - step(next);
                covering.push(page.clone());
                end - (end - page.start).rem_euclid(step(&page))
            }
            None => {
                now = page.end
                    + match after {
                        After::Second => 1,
                        After::Step => step(&page),
                    };
                page.end
            }
        };
        if from <= to {
            parts.push(Part {
                page,
                first: from,
                last: to,
            });
        }
    }
    parts
}

enum Loaded {
    Waiting,
    /// `None`: the page cannot be read.
    Ready(Option<PageData>),
    Taken,
}

struct Plan {
    pages: Vec<(Part, Mutex<Loaded>)>,
    /// The query can stop here without leaving a page half read.
    optimal_end: Seconds,
}

/// What the query shares with the threads that read ahead for it.
struct Query {
    metric: MetricRef,
    after: Seconds,
    before: Seconds,
    /// The last sample that a reader sees.
    limit: Seconds,
    priority: Priority,
    plan: OnceLock<Plan>,
    /// The pages that the query has taken.
    taken: AtomicUsize,
    /// A thread reads ahead, or will.
    reading: AtomicBool,
    dropped: AtomicBool,
}

impl Query {
    fn plan(&self) -> &Plan {
        self.plan.get_or_init(|| {
            let tier = &self.metric.tier;
            let (pages, error) = tier.pages(&self.metric.entry, self.after, self.before);
            if let Some(error) = error {
                warn_read(&error);
            }
            self.plan_of(pages)
        })
    }

    /// The plan, unless a file has to be read to make it.
    fn cached_plan(&self) -> Option<&Plan> {
        if let Some(plan) = self.plan.get() {
            return Some(plan);
        }
        let tier = &self.metric.tier;
        let pages = tier.cached_pages(&self.metric.entry, self.after, self.before)?;
        Some(self.plan.get_or_init(|| self.plan_of(pages)))
    }

    fn plan_of(&self, pages: Vec<PageRef>) -> Plan {
        let pages = choose(pages, self.after, self.before, After::Step);
        Plan {
            optimal_end: pages.last().map_or(0, |part| part.last.min(self.limit)),
            pages: pages
                .into_iter()
                .map(|page| (page, Mutex::new(Loaded::Waiting)))
                .collect(),
        }
    }

    /// Loads the page if the cache has all for it. False when a thread has to get it, or one is at it.
    fn load_cached(&self, page: &PageRef, place: &Mutex<Loaded>) -> bool {
        let Ok(mut place) = place.try_lock() else {
            return false;
        };
        if matches!(*place, Loaded::Waiting)
            && let Some(data) = self.metric.tier.cached_page(&self.metric.entry, page)
        {
            *place = Loaded::Ready(Some(data));
        }
        !matches!(*place, Loaded::Waiting)
    }

    /// Loads a page once. A second thread that needs it waits for the first.
    fn load(&self, page: &PageRef, place: &mut Loaded) {
        if matches!(place, Loaded::Waiting) {
            let data = self.metric.tier.load(&self.metric.entry, page);
            *place = Loaded::Ready(data.inspect_err(warn_read).ok());
        }
    }

    fn take(&self, index: usize) -> Option<PageData> {
        let (part, place) = self.plan().pages.get(index)?;
        let mut place = lock(place);
        self.load(&part.page, &mut place);
        match std::mem::replace(&mut *place, Loaded::Taken) {
            Loaded::Ready(data) => data,
            _ => None,
        }
    }

    fn read_ahead(self: &Arc<Self>) {
        if self.reading.swap(true, Ordering::AcqRel) {
            return;
        }
        let query = Arc::clone(self);
        let shared = &self.metric.tier.shared;
        shared.pool.submit(self.priority, move || {
            let plan = query.plan();
            let mut index = query.taken.load(Ordering::Relaxed);
            while index < query.taken.load(Ordering::Relaxed) + AHEAD
                && !query.dropped.load(Ordering::Relaxed)
                && let Some((part, place)) = plan.pages.get(index)
            {
                query.load(&part.page, &mut lock(place));
                index += 1;
            }
            query.reading.store(false, Ordering::Release);
        });
    }
}

pub struct QueryCursor {
    query: Arc<Query>,
    /// `Synchronous` queries read everything themselves.
    reads_ahead: bool,
    after: Seconds,
    end: Seconds,
    next_page: usize,
    /// The pages before this one need no thread.
    loaded: usize,
    page: Option<OpenPage>,
}

struct OpenPage {
    data: PageData,
    cursor: page::Cursor,
    /// Of its samples that are served.
    last: Seconds,
}

impl QueryCursor {
    pub fn new(metric: MetricRef, after: Seconds, before: Seconds, priority: Priority) -> Self {
        let retention = metric.retention();
        // without samples in the range, the range is empty
        let (after, before) =
            retention.map_or((1, 0), |r| (after.max(r.first), before.min(r.last)));
        let reads_ahead = priority != Priority::Synchronous && after <= before;
        let query = Arc::new(Query {
            metric,
            after,
            before,
            limit: retention.map_or(0, |r| r.last),
            priority: priority.max(Priority::High),
            plan: OnceLock::new(),
            taken: AtomicUsize::new(0),
            reading: AtomicBool::new(false),
            dropped: AtomicBool::new(false),
        });
        if after > before {
            let _ = query.plan.set(Plan {
                pages: Vec::new(),
                optimal_end: 0,
            });
        }
        let ahead_now = reads_ahead
            && after <= before
            && priority != Priority::SynchronousFirst
            && !query.is_in_memory();
        let mut cursor = Self {
            query,
            reads_ahead,
            after,
            end: before,
            next_page: 0,
            loaded: 0,
            page: None,
        };
        if ahead_now {
            cursor.look_ahead();
        }
        cursor
    }

    /// Keeps the next pages at hand. What the cache has is taken here; a thread is asked only for what has to be read
    /// or uncompressed. Only when half of the pages are used up, so that it gets several of them at once.
    fn look_ahead(&mut self) {
        self.loaded = self.loaded.max(self.next_page);
        if self.loaded >= self.next_page + AHEAD / 2 {
            return;
        }
        let Some(plan) = self.query.cached_plan() else {
            self.query.read_ahead();
            return;
        };
        while self.loaded < self.next_page + AHEAD
            && let Some((part, place)) = plan.pages.get(self.loaded)
        {
            if !self.query.load_cached(&part.page, place) {
                self.query.read_ahead();
                return;
            }
            self.loaded += 1;
        }
    }

    /// Goes to the next page that has a sample of the range.
    fn open_page(&mut self) -> bool {
        self.page = None;
        let query = Arc::clone(&self.query);
        let plan = query.plan();
        while let Some((part, _)) = plan.pages.get(self.next_page) {
            let (first, last) = (part.first.max(self.after), part.last);
            let data = self.query.take(self.next_page);
            self.next_page += 1;
            self.query.taken.store(self.next_page, Ordering::Relaxed);
            if self.reads_ahead {
                self.look_ahead();
            }
            let Some(data) = data else {
                continue;
            };
            let step = Seconds::from(data.update_every);
            let position = if step == 0 {
                0
            } else {
                (first - data.start)
                    .max(0)
                    .unsigned_abs()
                    .div_ceil(step.unsigned_abs())
            };
            let position = u32::try_from(position).unwrap_or(u32::MAX);
            if position < data.slots() {
                let cursor = page::Cursor::new(&data.page, position, data.update_every);
                self.page = Some(OpenPage { data, cursor, last });
                return true;
            }
        }
        false
    }

    /// Fills `out` from the open page.
    fn read_page(&mut self, out: &mut [StoragePoint]) -> usize {
        let Some(OpenPage { data, cursor, last }) = &mut self.page else {
            return 0;
        };
        // a page with one sample may not know its frequency
        let step = Seconds::from(data.update_every.max(1));
        let mut count = 0;
        for place in out {
            let position = cursor.position();
            let time = data.start + Seconds::from(position) * step;
            if position >= data.slots() || time > self.end.min(*last) {
                break;
            }
            let Some(point) = cursor.next(&data.page) else {
                break;
            };
            *place = StoragePoint {
                start_time: time - step,
                end_time: time,
                ..if point.count == 0 {
                    StoragePoint::GAP
                } else {
                    point
                }
            };
            count += 1;
        }
        count
    }
}

impl Query {
    /// Whether the plan needs no file. Then it is made at once, and there is nothing to read ahead.
    fn is_in_memory(&self) -> bool {
        self.metric.state().times.on_disk().last() < self.after
    }
}

impl Cursor for QueryCursor {
    fn next(&mut self) -> Option<StoragePoint> {
        let mut point = [StoragePoint::GAP];
        (self.next_batch(&mut point) == 1).then_some(point[0])
    }

    fn next_batch(&mut self, out: &mut [StoragePoint]) -> usize {
        let mut count = 0;
        while count < out.len() {
            let read = self.read_page(&mut out[count..]);
            count += read;
            if read == 0 && !self.open_page() {
                break;
            }
        }
        count
    }

    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.end = self.end.max(self.query.plan().optimal_end);
        self.end
    }
}

impl Drop for QueryCursor {
    fn drop(&mut self) {
        self.query.dropped.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{Page, PageType};

    /// In the order in which they were written.
    fn pages(list: &[(Seconds, Seconds, u32)]) -> Vec<PageRef> {
        let page = |(&(start, end, update_every), number)| {
            let data = PageData {
                start,
                end,
                update_every,
                entries: 1,
                page: Arc::new(Page::new(PageType::Array32, 1)),
            };
            PageRef::in_memory(data, number)
        };
        let mut pages: Vec<_> = list.iter().zip(0..).map(page).collect();
        pages.sort_by_key(|page| page.start);
        pages
    }

    /// The start of each page, and what is served of it.
    fn chosen(
        list: &[(Seconds, Seconds, u32)],
        first: Seconds,
        last: Seconds,
    ) -> Vec<(Seconds, Seconds, Seconds)> {
        let parts = choose(pages(list), first, last, After::Second);
        let part = |part: &Part| (part.page.start, part.first, part.last);
        parts.iter().map(part).collect()
    }

    #[test]
    fn pages_that_follow_each_other_are_all_used() {
        let list = [(1, 10, 1), (11, 20, 1), (31, 40, 1)];
        let whole = |start| (start, start, start + 9);
        assert_eq!(chosen(&list, 1, 100), [1, 11, 31].map(whole));
        assert_eq!(chosen(&list, 5, 11), [1, 11].map(whole));
        assert_eq!(chosen(&list, 21, 30), []);
        assert_eq!(chosen(&list, 21, 31), [31].map(whole));
    }

    #[test]
    fn the_page_written_later_wins_and_the_others_go_on_after_it() {
        for step in [1, 10, 60] {
            let at = |slot: Seconds| slot * Seconds::from(step);
            let list = [(at(1), at(600), step), (at(100), at(400), step)];
            let expected = [(1, 1, 99), (100, 100, 400), (1, 401, 600)];
            let expected = expected.map(|(page, first, last)| (at(page), at(first), at(last)));
            assert_eq!(chosen(&list, 1, at(600)), expected);
            // from the middle of it, and written the other way round
            assert_eq!(chosen(&list, at(200), at(600)), expected[1..]);
            let list = [list[1], list[0]];
            assert_eq!(chosen(&list, 1, at(600)), [(at(1), at(1), at(600))]);
        }
        // of different steps: the sample at 110 stands for 101 to 110
        let list = [(10, 200, 10), (105, 155, 1)];
        let expected = [(10, 10, 100), (105, 105, 155), (10, 160, 200)];
        assert_eq!(chosen(&list, 1, 200), expected);
        // between two later pages nothing comes through
        let list = [(1, 300, 1), (60, 120, 60), (180, 240, 60)];
        let expected = [(60, 60, 120), (180, 180, 240), (1, 241, 300)];
        assert_eq!(chosen(&list, 1, 300), expected);
    }
}
