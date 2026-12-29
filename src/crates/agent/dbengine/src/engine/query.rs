// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries of one tier: points in time order.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use nd_base::{Seconds, StoragePoint};
use nd_storage::{Cursor, Priority};

use super::file::{PageRef, Place};
use super::live::{MetricRef, PageData};
use super::sync::lock;
use super::warn_read;
use crate::page;

/// Pages that are read ahead of a query.
const AHEAD: usize = 8;

/// The pages that serve a range. Where pages overlap, the finest wins, then the one that starts first; the others go on
/// where it ends. The choice at a time is that of C, but here a page is also left when a finer one starts inside of it,
/// so that the points of a time do not depend on where the query starts.
fn parts(pages: Vec<PageRef>, first: Seconds, last: Seconds) -> Vec<Part> {
    choose(pages, first, last, false)
}

/// The same for a reader of whole pages, as in C: a page is read to its end. A page may start before the next sample of
/// the page before it is due.
pub fn select(pages: Vec<PageRef>, first: Seconds, last: Seconds) -> Vec<PageRef> {
    let parts = choose(pages, first, last, true);
    parts.into_iter().map(|part| part.page).collect()
}

/// A page, and the last second that it is read for if another one goes on inside of it.
struct Part {
    page: PageRef,
    until: Seconds,
}

fn choose(pages: Vec<PageRef>, first: Seconds, last: Seconds, whole: bool) -> Vec<Part> {
    let mut later: VecDeque<_> = pages.into();
    let mut covering: Vec<PageRef> = Vec::new();
    let mut selected = Vec::with_capacity(later.len());
    let mut now = first;
    // the one whose frequency is not known is the coarsest
    let fineness = |page: &PageRef| page.update_every.wrapping_sub(1);
    while now <= last {
        let started = later.iter().take_while(|page| page.start <= now).count();
        covering.extend(later.drain(..started));
        covering.retain(|page| page.end >= now);
        let best = (0..covering.len()).min_by_key(|&i| (fineness(&covering[i]), covering[i].start));
        let page = match best {
            Some(best) => covering.swap_remove(best),
            None => match later.pop_front() {
                Some(page) if page.start <= last => page,
                _ => break,
            },
        };
        let step = Seconds::from(page.update_every.max(1));
        let finer = later
            .iter()
            .take_while(|other| !whole && other.start <= page.end)
            .find(|other| fineness(other) < fineness(&page));
        // to the end of the sample in which the finer page starts, so that there is no hole between them
        let until = finer.map(|finer| {
            let missing = finer.start - Seconds::from(finer.update_every) - page.start;
            page.start + (missing + step - 1).div_euclid(step).max(0) * step
        });
        if let Some(until) = until.filter(|&until| until >= now && until < page.end) {
            covering.push(page.clone());
            now = until + 1;
            selected.push(Part { page, until });
            continue;
        }
        now = page.end + if whole { 1 } else { step };
        selected.push(Part {
            page,
            until: Seconds::MAX,
        });
    }
    selected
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
            let pages = parts(pages, self.after, self.before);
            Plan {
                optimal_end: pages.last().map_or(0, |part| part.page.end.min(part.until)),
                pages: pages
                    .into_iter()
                    .map(|page| (page, Mutex::new(Loaded::Waiting)))
                    .collect(),
            }
        })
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
    /// The end of the last point.
    now: Seconds,
    end: Seconds,
    next_page: usize,
    page: Option<OpenPage>,
}

struct OpenPage {
    data: PageData,
    cursor: page::Cursor,
    until: Seconds,
}

impl QueryCursor {
    pub fn new(metric: MetricRef, after: Seconds, before: Seconds, priority: Priority) -> Self {
        let retention = metric.state().retention();
        // without samples in the range, the range is empty
        let (after, before) =
            retention.map_or((1, 0), |r| (after.max(r.first), before.min(r.last)));
        let reads_ahead = priority != Priority::Synchronous && after <= before;
        let query = Arc::new(Query {
            metric,
            after,
            before,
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
        } else if reads_ahead && priority != Priority::SynchronousFirst && !query.is_in_memory() {
            query.read_ahead();
        }
        Self {
            query,
            reads_ahead,
            now: after,
            end: before,
            next_page: 0,
            page: None,
        }
    }

    /// Goes to the next page that has a sample at or after `now`.
    fn open_page(&mut self) -> bool {
        self.page = None;
        while self.now <= self.end {
            let plan = self.query.plan();
            if self.next_page >= plan.pages.len() {
                return false;
            }
            let until = plan
                .pages
                .get(self.next_page)
                .map_or(0, |(part, _)| part.until);
            let data = self.query.take(self.next_page);
            self.next_page += 1;
            self.query.taken.store(self.next_page, Ordering::Relaxed);
            let on_disk = plan
                .pages
                .get(self.next_page)
                .is_some_and(|(part, _)| matches!(part.page.place, Place::Disk { .. }));
            if self.reads_ahead && on_disk {
                self.query.read_ahead();
            }
            let Some(data) = data.filter(|data| data.end >= self.now) else {
                continue;
            };
            let step = Seconds::from(data.update_every);
            let position = if step == 0 {
                0
            } else {
                (self.now - data.start)
                    .max(0)
                    .unsigned_abs()
                    .div_ceil(step.unsigned_abs())
            };
            let position = u32::try_from(position).unwrap_or(u32::MAX);
            if position < data.slots() {
                let cursor = page::Cursor::new(&data.page, position, data.update_every);
                self.page = Some(OpenPage {
                    data,
                    cursor,
                    until,
                });
                return true;
            }
        }
        false
    }

    /// Fills `out` from the open page.
    fn read_page(&mut self, out: &mut [StoragePoint]) -> usize {
        let Some(OpenPage {
            data,
            cursor,
            until,
        }) = &mut self.page
        else {
            return 0;
        };
        // a page with one sample may not know its frequency
        let step = Seconds::from(data.update_every.max(1));
        let mut count = 0;
        for place in out {
            let position = cursor.position();
            let time = data.start + Seconds::from(position) * step;
            if position >= data.slots() || time > self.end.min(*until) {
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
            self.now = (time + step).min(until.saturating_add(1));
            count += 1;
        }
        count
    }
}

impl Query {
    /// Whether the plan needs no file. Then it is made at once, and there is nothing to read ahead.
    fn is_in_memory(&self) -> bool {
        let first = self.metric.state().live().and_then(|live| {
            let hot = live.hot.as_ref().map(|hot| hot.start);
            live.closed.first().map(|page| page.start).or(hot)
        });
        first.is_some_and(|first| first <= self.after)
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

    fn pages(list: &[(Seconds, Seconds, u32)]) -> Vec<PageRef> {
        list.iter()
            .map(|&(start, end, update_every)| {
                PageRef::from(PageData {
                    start,
                    end,
                    update_every,
                    entries: 1,
                    page: Arc::new(Page::new(PageType::Array32, 1)),
                })
            })
            .collect()
    }

    fn selected(list: &[(Seconds, Seconds, u32)], first: Seconds, last: Seconds) -> Vec<Seconds> {
        let parts = parts(pages(list), first, last);
        parts.iter().map(|part| part.page.start).collect()
    }

    #[test]
    fn pages_that_follow_each_other_are_all_used() {
        let list = [(1, 10, 1), (11, 20, 1), (31, 40, 1)];
        assert_eq!(selected(&list, 1, 100), [1, 11, 31]);
        assert_eq!(selected(&list, 5, 11), [1, 11]);
        assert_eq!(selected(&list, 21, 30), [] as [Seconds; 0]);
        assert_eq!(selected(&list, 21, 31), [31]);
    }

    #[test]
    fn the_finest_page_wins_and_the_others_go_on_after_it() {
        // a coarse page around a fine one
        assert_eq!(selected(&[(10, 100, 10), (50, 60, 1)], 55, 100), [50, 10]);
        // also from before the fine one
        let parts = parts(pages(&[(10, 100, 10), (50, 60, 1)]), 10, 100);
        let parts: Vec<_> = parts
            .iter()
            .map(|p| (p.page.start, p.until.min(100)))
            .collect();
        assert_eq!(parts, [(10, 50), (50, 100), (10, 100)]);
        // the frequency of a single sample may not be known
        assert_eq!(selected(&[(10, 10, 0), (10, 20, 1)], 10, 20), [10]);
        // of the same frequency, the first
        assert_eq!(selected(&[(10, 20, 1), (15, 30, 1)], 16, 30), [10, 15]);
    }
}
