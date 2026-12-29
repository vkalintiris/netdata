// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed pages on their way from the collectors to the writer of a tier.
//!
//! Collection never depends on the disk. When the writer gets on but is too slow, collectors wait for it, each time for
//! [`MAX_WAIT`] at most. When it does not get on they do not wait. In both cases the oldest pages are dropped, and
//! counted, once they take more memory than allowed. A write that failed is tried again while the pages fit.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use tracing::{error, info, warn};

use super::Shared;
use super::charge::Charge;
use super::live::{Hot, MetricRef, State};
use super::sync::{lock, wait, wait_for};
use super::tier::TierState;
use crate::page::Page;

/// How long one call of a collector waits for the writer.
const MAX_WAIT: Duration = Duration::from_millis(100);
/// The pages that wait for the disk may always take this much, however small the cache is: several extents of each tier.
pub const LEAST_ROOM: u64 = 32 << 20;
/// A writer that is at one operation for this long hangs.
const STALL: Duration = Duration::from_secs(1);
/// Between two attempts to write to a disk that fails.
const FIRST_RETRY: Duration = Duration::from_millis(500);
const LAST_RETRY: Duration = Duration::from_secs(5);
/// While the engine stops nobody has the time for more.
const RETRY_AT_STOP: Duration = Duration::from_millis(300);
const ATTEMPTS_AT_STOP: u32 = 3;

/// A closed page that its metric still holds, unless it was deleted in the meantime.
pub struct Dirty {
    pub metric: MetricRef,
    pub page: Arc<Page>,
    charge: Charge,
    /// Counts from 1 in each tier.
    number: u64,
}

pub enum Work {
    /// Look at rotation, and at files that could not be indexed.
    Check(u64),
    Pages(Vec<Dirty>),
}

/// The pages of the disk's bad times stay in the queue.
struct Trouble {
    since: Instant,
    retry_at: Instant,
    pause: Duration,
}

/// Whether a tier stores what it collects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WriterState {
    #[default]
    Working,
    /// The disk refuses to write. The writer tries again every few seconds.
    Failing,
    /// The disk does not answer.
    Stalled,
    /// The engine was shut down.
    Ended,
}

#[derive(Default)]
pub struct Queue {
    pages: VecDeque<Dirty>,
    /// Pages that ever came in.
    closed: u64,
    /// The first number and the count of the pages that the writer has taken.
    in_flight: Option<(u64, usize)>,
    /// Since when the writer is at its current operation.
    busy_since: Option<Instant>,
    trouble: Option<Trouble>,
    /// Batches that could not be written.
    failures: u64,
    /// Try again now.
    retry: bool,
    /// Someone waits until everything is written, so extents need not be full.
    flushing: u32,
    checks_asked: u64,
    checks_done: u64,
    /// Write everything and end.
    stop: bool,
    attempts_at_stop: u32,
    /// The engine no longer waits for this writer.
    abandoned: bool,
    /// There is no writer.
    ended: bool,
}

impl Queue {
    pub fn with_check() -> Self {
        Self {
            checks_asked: 1,
            ..Self::default()
        }
    }

    pub fn state(&self) -> WriterState {
        if self.ended {
            WriterState::Ended
        } else if self.trouble.is_some() {
            WriterState::Failing
        } else if self
            .busy_since
            .is_some_and(|since| since.elapsed() >= STALL)
        {
            WriterState::Stalled
        } else {
            WriterState::Working
        }
    }

    #[cfg(test)]
    pub fn is_writing(&self) -> bool {
        self.in_flight.is_some()
    }

    #[cfg(test)]
    pub fn closed_pages(&self) -> u64 {
        self.closed
    }

    /// The number of the oldest page that is not written.
    pub fn oldest(&self) -> Option<u64> {
        let waiting = self.pages.front().map(|dirty| dirty.number);
        self.in_flight.map(|(number, _)| number).or(waiting)
    }
}

impl Shared {
    pub fn dirty_total(&self) -> u64 {
        self.dirty_bytes.iter().map(|tier| tier.load(Relaxed)).sum()
    }

    /// The memory for pages that wait for the disk: as much as the pages being collected or the page cache take.
    fn room(&self) -> u64 {
        let hot = self.hot_bytes.load(Relaxed);
        let least = self.least_room.load(Relaxed);
        hot.max(self.config.page_cache_bytes).max(least)
    }
}

/// For collectors and everyone else.
impl TierState {
    /// Closes the page being collected and gives it to the writer. A page with only gaps is dropped.
    pub fn close_page(metric: &MetricRef, state: &mut State) {
        if let Some(hot) = state.live_mut().hot.take() {
            Self::close(metric, state, hot);
        } else {
            state.tidy();
        }
    }

    pub fn close(metric: &MetricRef, state: &mut State, hot: Hot) {
        let tier = &metric.tier;
        let data = hot.data();
        hot.charge.end(&tier.shared.hot_bytes);
        if data.page.is_empty() {
            state.tidy();
            return;
        }
        let mut queue = lock(&tier.queue);
        if queue.ended {
            drop(queue);
            tier.count_lost(1, data.slots().into());
            state.tidy();
            return;
        }
        queue.closed += 1;
        let number = queue.closed;
        queue.pages.push_back(Dirty {
            metric: metric.clone(),
            page: Arc::clone(&data.page),
            charge: Charge::new(tier.dirty_bytes(), data.page.memory_len()),
            number,
        });
        state.live_mut().closed.push(data);
        let full = queue.pages.len() >= tier.shared.config.pages_per_extent;
        let ready = full && queue.trouble.is_none() || queue.flushing > 0;
        drop(queue);
        if ready {
            tier.work.notify_one();
        }
    }

    /// Makes collection wait a little for a writer that cannot keep up, and drops pages if that is not enough.
    pub fn wait_for_room(&self) {
        if self.shared.dirty_total() <= self.shared.room() {
            return;
        }
        let end = Instant::now() + MAX_WAIT;
        let mut queue = lock(&self.queue);
        // with little in this queue, the pages in excess are those of another tier
        while queue.pages.len() >= self.shared.config.pages_per_extent
            && queue.state() == WriterState::Working
            && self.shared.dirty_total() > self.shared.room()
        {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            queue = wait_for(&self.written, queue, left);
        }
        while self.is_over_the_limit()
            && let Some(dirty) = queue.pages.pop_front()
        {
            drop(queue);
            self.lose(dirty);
            queue = lock(&self.queue);
        }
    }

    /// Only the tier with the most pages drops some: the others get on.
    fn is_over_the_limit(&self) -> bool {
        let room = self.shared.room();
        let own = self.dirty_bytes().load(Relaxed);
        let tiers = &self.shared.dirty_bytes;
        self.shared.dirty_total() > room + room / 4
            && tiers.iter().all(|tier| tier.load(Relaxed) <= own)
    }

    fn lose(&self, dirty: Dirty) {
        let data = {
            let mut state = dirty.metric.state();
            let data = state.remove_closed(&dirty.page);
            state.tidy();
            data
        };
        if let Some(data) = data {
            self.count_lost(1, data.slots().into());
        }
        dirty.charge.end(self.dirty_bytes());
    }

    pub fn count_lost(&self, pages: u64, samples: u64) {
        let total = self.counters.pages_lost.fetch_add(pages, Relaxed) + pages;
        self.counters.samples_lost.fetch_add(samples, Relaxed);
        if pages > 0 && self.logs.losses.ready() {
            error!(
                tier = self.number,
                "DBENGINE: samples are lost because they cannot be stored: {total} pages so far"
            );
        }
    }

    /// Waits until all pages that are closed now are written, and all checks that were asked for are made. While the disk
    /// refuses to write, it returns after another attempt; the pages then stay in memory.
    pub fn flush(&self) {
        let mut queue = lock(&self.queue);
        let (last, checks, failures) = (queue.closed, queue.checks_asked, queue.failures);
        queue.flushing += 1;
        queue.retry |= queue.trouble.is_some();
        self.work.notify_one();
        while !queue.ended
            && queue.failures == failures
            && (queue.oldest().is_some_and(|oldest| oldest <= last) || queue.checks_done < checks)
        {
            queue = wait(&self.written, queue);
        }
        queue.flushing -= 1;
    }

    pub fn ask_for_check(&self) {
        let mut queue = lock(&self.queue);
        // one that has not started serves this wish too
        if queue.checks_asked == queue.checks_done || queue.busy_since.is_some() {
            queue.checks_asked += 1;
        }
        drop(queue);
        self.work.notify_one();
    }

    /// The writer ends when it has written everything.
    pub fn stop_writer(&self) {
        let mut queue = lock(&self.queue);
        queue.stop = true;
        queue.retry = true;
        drop(queue);
        self.work.notify_all();
    }

    /// Whether the writer has ended before `deadline`.
    pub fn wait_for_end(&self, deadline: Option<Instant>) -> bool {
        let mut queue = lock(&self.queue);
        while !queue.ended {
            let Some(deadline) = deadline else {
                queue = wait(&self.written, queue);
                continue;
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            queue = wait_for(&self.written, queue, left);
        }
        true
    }

    /// Gives up what is not written, and returns how many pages the writer still has in its hands. The metrics keep the
    /// pages: they can be read until the engine is gone.
    pub fn abandon(&self) -> u64 {
        let mut queue = lock(&self.queue);
        queue.abandoned = true;
        let pages = std::mem::take(&mut queue.pages);
        let in_flight = queue.in_flight.map_or(0, |(_, count)| count);
        drop(queue);
        let samples = pages.iter().map(|dirty| u64::from(dirty.page.used())).sum();
        self.count_lost(pages.len() as u64, samples);
        for dirty in pages {
            dirty.charge.end(self.dirty_bytes());
        }
        in_flight as u64
    }

    /// No writer is left.
    pub fn end(&self) {
        lock(&self.queue).ended = true;
        self.written.notify_all();
    }
}

/// For the writer.
impl TierState {
    /// Waits for something to do. `None` when the writer has to end.
    pub fn next_work(&self) -> Option<Work> {
        let batch = self.shared.config.pages_per_extent;
        let mut queue = lock(&self.queue);
        loop {
            let count = queue.pages.len();
            // first, so that much work cannot put it off for ever
            if queue.checks_asked > queue.checks_done && !queue.stop {
                queue.busy_since = Some(Instant::now());
                return Some(Work::Check(queue.checks_asked));
            }
            let retry_at = queue.trouble.as_ref().map(|trouble| trouble.retry_at);
            let now = Instant::now();
            let may_try = queue.retry || retry_at.is_none_or(|at| now >= at);
            let partial = queue.stop || queue.flushing > 0 || retry_at.is_some();
            if may_try && (count >= batch || (partial && count > 0)) {
                queue.retry = false;
                queue.busy_since = Some(now);
                let pages: Vec<_> = queue.pages.drain(..count.min(batch)).collect();
                queue.in_flight = pages.first().map(|first| (first.number, pages.len()));
                return Some(Work::Pages(pages));
            }
            if queue.stop && count == 0 {
                // rotation also when the engine did not live long
                if queue.checks_asked > queue.checks_done && !queue.abandoned {
                    queue.busy_since = Some(now);
                    return Some(Work::Check(queue.checks_asked));
                }
                return None;
            }
            queue = match retry_at.filter(|at| count > 0 && *at > now) {
                Some(at) => wait_for(&self.work, queue, at - now),
                None => wait(&self.work, queue),
            };
        }
    }

    /// The writer gets on.
    pub fn progress(&self) {
        let mut queue = lock(&self.queue);
        if queue.busy_since.is_some() {
            queue.busy_since = Some(Instant::now());
        }
    }

    pub fn checked(&self, check: u64) {
        let mut queue = lock(&self.queue);
        queue.checks_done = check;
        queue.busy_since = None;
        drop(queue);
        self.written.notify_all();
    }

    /// The memory of these pages is free, or belongs to others now.
    pub fn release(&self, pages: Vec<Dirty>) {
        for dirty in pages {
            dirty.charge.end(self.dirty_bytes());
        }
    }

    /// The writer is done with its batch.
    pub fn batch_done(&self, written: bool) {
        let mut queue = lock(&self.queue);
        queue.in_flight = None;
        queue.busy_since = None;
        let over = written.then(|| queue.trouble.take()).flatten();
        drop(queue);
        self.written.notify_all();
        if let Some(trouble) = over {
            info!(
                tier = self.number,
                "DBENGINE: the disk takes samples again, after {} seconds",
                trouble.since.elapsed().as_secs()
            );
        }
    }

    /// The disk refused these pages. They go back to the queue, unless the engine stops and cannot wait.
    pub fn batch_refused(&self, pages: Vec<Dirty>, error: &std::io::Error) {
        let now = Instant::now();
        let mut queue = lock(&self.queue);
        let (since, pause) = match &queue.trouble {
            Some(trouble) => (trouble.since, (trouble.pause * 2).min(LAST_RETRY)),
            None => (now, FIRST_RETRY),
        };
        let first = queue.trouble.is_none();
        let pause = if queue.stop { RETRY_AT_STOP } else { pause };
        queue.trouble = Some(Trouble {
            since,
            retry_at: now + pause,
            pause,
        });
        queue.failures += 1;
        queue.in_flight = None;
        queue.busy_since = None;
        queue.attempts_at_stop += u32::from(queue.stop);
        let mut lost = Vec::new();
        for dirty in pages.into_iter().rev() {
            queue.pages.push_front(dirty);
        }
        if queue.abandoned || queue.attempts_at_stop >= ATTEMPTS_AT_STOP {
            lost.extend(std::mem::take(&mut queue.pages));
        }
        let waiting = queue.pages.len();
        drop(queue);
        self.written.notify_all();
        if self.logs.writes.ready() || first {
            warn!(
                tier = self.number,
                "DBENGINE: cannot write to {}: {error}; {waiting} pages stay in memory, and the oldest are dropped when \
                 they are too many",
                self.dir.path().display()
            );
        }
        for dirty in lost {
            self.lose(dirty);
        }
    }

    /// These pages cannot be stored at all.
    pub fn batch_lost(&self, pages: Vec<Dirty>) {
        for dirty in pages {
            self.lose(dirty);
        }
        self.batch_done(false);
    }
}
