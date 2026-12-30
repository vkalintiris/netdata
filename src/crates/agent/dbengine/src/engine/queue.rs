// SPDX-License-Identifier: GPL-3.0-or-later
//! Closed pages on their way from the collectors to the writer of a tier.
//!
//! Collection never depends on the disk. What counts is the memory of all pages that are not on disk, collected or closed:
//! closing a page does not change it, so it costs no samples and never waits, whatever number of metrics ends at once. Only
//! a sample that starts a page takes more memory. While the writer gets on but is too slow, it waits, for [`MAX_WAIT`] at
//! most; while the writer does not get on, it does not wait. In both cases the oldest pages are dropped, and counted, once
//! there is too much. A write that failed is tried again while the pages fit.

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

/// How long a sample that starts a page waits for the writer.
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
    pub(crate) metric: MetricRef,
    pub(crate) page: Arc<Page>,
    charge: Charge,
    /// Counts from 1 in each tier.
    number: u64,
    /// It overlaps an earlier one of its metric, because the clock was set back. The place on disk must tell which is the
    /// later one, so it begins another extent.
    pub(crate) is_apart: bool,
}

/// Pages that the writer has taken for one extent: the number of the first one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchId(u64);

pub enum Work {
    /// Look at rotation, and at files that could not be indexed.
    Check(u64),
    /// The pages of an extent.
    Pages(BatchId, Vec<Dirty>),
    /// Nothing more for now: go on with the pages that were taken before.
    Nothing,
    End,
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
    /// What the writer has taken and not finished, with the count of the pages, oldest first.
    in_flight: VecDeque<(BatchId, usize)>,
    /// Since when the writer is at its current operation.
    busy_since: Option<Instant>,
    /// When the writer has last finished something, after the engine began to stop.
    progress_at_stop: Option<Instant>,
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
    /// Without success in between.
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
        !self.in_flight.is_empty()
    }

    #[cfg(test)]
    pub fn closed_pages(&self) -> u64 {
        self.closed
    }

    /// The number of the oldest page that is not written.
    pub fn oldest(&self) -> Option<u64> {
        let waiting = self.pages.front().map(|dirty| dirty.number);
        self.in_flight.front().map(|(batch, _)| batch.0).or(waiting)
    }

    /// Pages that are not written.
    pub fn unwritten(&self) -> u64 {
        let in_flight: usize = self.in_flight.iter().map(|(_, count)| count).sum();
        (self.pages.len() + in_flight) as u64
    }

    fn finish(&mut self, batch: BatchId) {
        self.in_flight.retain(|(other, _)| *other != batch);
        self.got_on();
    }

    fn got_on(&mut self) {
        let now = Instant::now();
        self.busy_since = (!self.in_flight.is_empty()).then_some(now);
        self.progress_at_stop = self.stop.then_some(now);
    }
}

impl Shared {
    pub fn dirty_total(&self) -> u64 {
        self.dirty_bytes.iter().map(|tier| tier.load(Relaxed)).sum()
    }

    /// The memory of all pages that are not on disk.
    pub fn unsaved(&self) -> u64 {
        self.hot_bytes.load(Relaxed) + self.dirty_total()
    }

    /// How much there may be of it before collection waits, and before pages are dropped: what the pages being collected
    /// take, and as much again for those that wait for the disk, or as much as the page cache if that is more.
    ///
    /// When collection ends, `hot_bytes` falls, and the same pages wait for the disk. So the most that it was counts until
    /// they are written.
    pub fn limits(&self) -> (u64, u64) {
        let collected = self
            .hot_bytes
            .load(Relaxed)
            .max(self.hot_peak.load(Relaxed));
        let least = self.least_room.load(Relaxed);
        let room = collected.max(self.config.page_cache_bytes).max(least);
        (collected + room, collected + room + room / 4)
    }

    /// Before pages stop being collected.
    fn remember_peak(&self) {
        let hot = self.hot_bytes.load(Relaxed);
        self.hot_peak.fetch_max(hot, Relaxed);
    }

    /// After pages were written or dropped. The peak follows the memory down but is never below it, so this alone cannot
    /// bring the memory over its limit.
    fn lower_peak(&self) {
        self.hot_peak.fetch_min(self.unsaved(), Relaxed);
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
        if data.page.is_empty() {
            hot.charge.end(&tier.shared.hot_bytes);
            state.tidy();
            return;
        }
        // the new charge first: the sum must not look smaller in between
        tier.shared.remember_peak();
        let charge = Charge::new(tier.dirty_bytes(), data.page.memory_len());
        hot.charge.end(&tier.shared.hot_bytes);
        let mut queue = lock(&tier.queue);
        if queue.ended {
            drop(queue);
            charge.end(tier.dirty_bytes());
            tier.count_lost(1, data.slots().into());
            state.tidy();
            return;
        }
        queue.closed += 1;
        let number = queue.closed;
        let closed = &mut state.live_mut().closed;
        let is_apart = closed.iter().any(|earlier| earlier.end >= data.start);
        queue.pages.push_back(Dirty {
            metric: metric.clone(),
            page: Arc::clone(&data.page),
            charge,
            number,
            is_apart,
        });
        closed.push(data);
        let ready = match queue.trouble {
            None => queue.pages.len() >= tier.shared.config.pages_per_extent,
            // the writer does not know when to try again while it has nothing to try with
            Some(_) => queue.pages.len() == 1,
        } || queue.flushing > 0;
        drop(queue);
        if ready {
            tier.work.notify_one();
        }
    }

    /// For a sample that has started a page: waits a little for a writer that cannot keep up, and drops pages if that is
    /// not enough.
    pub fn wait_for_room(&self) {
        let is_too_much = || self.shared.unsaved() > self.shared.limits().0;
        if !is_too_much() {
            return;
        }
        let end = Instant::now() + MAX_WAIT;
        let mut queue = lock(&self.queue);
        let mut waited = false;
        // with little in this queue, the pages in excess are those of another tier
        while queue.pages.len() >= self.shared.config.pages_per_extent
            && queue.state() == WriterState::Working
            && is_too_much()
        {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            waited = true;
            queue = wait_for(&self.written, queue, left);
        }
        let mut dropped = false;
        while self.is_over_the_limit()
            && let Some(dirty) = queue.pages.pop_front()
        {
            drop(queue);
            self.lose(dirty);
            dropped = true;
            queue = lock(&self.queue);
        }
        let state = queue.state();
        drop(queue);
        if waited {
            let waits = self.counters.collection_waits.fetch_add(1, Relaxed) + 1;
            if self.logs.waits.ready() {
                warn!(
                    tier = self.number,
                    "DBENGINE: the disk is slower than collection, which waits for it: {waits} times so far"
                );
            }
        }
        if dropped {
            self.tell_drops(state);
        }
    }

    /// Only the tier with the most pages drops some: the others get on.
    fn is_over_the_limit(&self) -> bool {
        let own = self.dirty_bytes().load(Relaxed);
        let tiers = &self.shared.dirty_bytes;
        self.shared.unsaved() > self.shared.limits().1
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
        self.release([dirty]);
    }

    pub fn count_lost(&self, pages: u64, samples: u64) {
        self.counters.pages_lost.fetch_add(pages, Relaxed);
        self.counters.samples_lost.fetch_add(samples, Relaxed);
    }

    /// While the engine lives. What its end costs is told once, by the engine.
    fn tell_drops(&self, state: WriterState) {
        if !self.logs.losses.ready() {
            return;
        }
        let why = match state {
            WriterState::Working => "is too slow",
            WriterState::Failing => "refuses to write",
            WriterState::Stalled => "does not answer",
            WriterState::Ended => return,
        };
        let total = self.counters.pages_lost.load(Relaxed);
        error!(
            tier = self.number,
            "DBENGINE: the disk {why}, and too many samples wait for it: the oldest are dropped, {total} pages so far"
        );
    }

    /// Waits until all pages that are closed now are written, and all checks that were asked for are made. While the disk
    /// refuses to write, it returns after another attempt; the pages then stay in memory. It also returns when the engine
    /// does not wait for the writer any more.
    pub fn flush(&self) {
        let mut queue = lock(&self.queue);
        let (last, checks, failures) = (queue.closed, queue.checks_asked, queue.failures);
        queue.flushing += 1;
        queue.retry |= queue.trouble.is_some();
        self.work.notify_one();
        while !queue.ended
            && !queue.abandoned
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
        queue.progress_at_stop = Some(Instant::now());
        drop(queue);
        self.work.notify_all();
        // for a second stop: from now on it can see progress
        self.written.notify_all();
    }

    /// Whether the writer has ended before `deadline`, and without a pause of `patience`. One that another stop has given up
    /// is not waited for.
    pub fn wait_for_end(&self, deadline: Option<Instant>, patience: Option<Duration>) -> bool {
        let mut queue = lock(&self.queue);
        while !queue.ended && !queue.abandoned {
            let stalled = queue
                .progress_at_stop
                .zip(patience)
                .map(|(at, for_)| at + for_);
            let Some(deadline) = deadline.into_iter().chain(stalled).min() else {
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
        let in_flight = queue.unwritten();
        drop(queue);
        let samples = pages.iter().map(|dirty| u64::from(dirty.page.used())).sum();
        self.count_lost(pages.len() as u64, samples);
        self.release(pages);
        // the writer may wait for others, who may have ended
        self.work.notify_all();
        self.written.notify_all();
        in_flight
    }

    /// No writer is left.
    pub fn end(&self) {
        lock(&self.queue).ended = true;
        self.written.notify_all();
    }
}

/// For the writer.
impl TierState {
    /// What to do next, for a writer that has `building` extents in its hands and wants at most `ahead` of them. It waits
    /// only when it has none.
    pub fn next_work(&self, building: usize, ahead: usize) -> Work {
        let batch = self.shared.config.pages_per_extent;
        let mut queue = lock(&self.queue);
        loop {
            let count = queue.pages.len();
            // first, so that much work cannot put it off for ever
            if queue.checks_asked > queue.checks_done && !queue.stop {
                queue.busy_since = Some(Instant::now());
                return Work::Check(queue.checks_asked);
            }
            // one extent is enough to try a disk that has failed
            if building >= ahead || (building > 0 && queue.trouble.is_some()) {
                return Work::Nothing;
            }
            let retry_at = queue.trouble.as_ref().map(|trouble| trouble.retry_at);
            let now = Instant::now();
            let may_try = queue.retry || retry_at.is_none_or(|at| now >= at);
            let partial = queue.stop || queue.flushing > 0 || retry_at.is_some();
            if may_try && (count >= batch || (partial && count > 0)) {
                queue.retry = false;
                queue.busy_since.get_or_insert(now);
                let together = queue.pages.iter().skip(1).take(batch - 1);
                let count = 1 + together.take_while(|dirty| !dirty.is_apart).count();
                let pages: Vec<_> = queue.pages.drain(..count).collect();
                let batch = BatchId(pages.first().map_or(0, |first| first.number));
                queue.in_flight.push_back((batch, pages.len()));
                return Work::Pages(batch, pages);
            }
            if building > 0 {
                return Work::Nothing;
            }
            if queue.stop && count == 0 && (queue.in_flight.is_empty() || queue.abandoned) {
                // rotation also when the engine did not live long
                if queue.checks_asked > queue.checks_done && !queue.abandoned {
                    queue.busy_since = Some(now);
                    return Work::Check(queue.checks_asked);
                }
                return Work::End;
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
            queue.got_on();
            // also when it checks the files, and has no pages
            queue.busy_since = Some(Instant::now());
        }
    }

    pub fn checked(&self, check: u64) {
        let mut queue = lock(&self.queue);
        queue.checks_done = check;
        queue.got_on();
        drop(queue);
        self.written.notify_all();
    }

    /// The memory of these pages is free, or belongs to others now.
    pub fn release(&self, pages: impl IntoIterator<Item = Dirty>) {
        for dirty in pages {
            dirty.charge.end(self.dirty_bytes());
        }
        self.shared.lower_peak();
    }

    /// Nothing is left to do for these pages.
    pub fn batch_done(&self, batch: BatchId) {
        let mut queue = lock(&self.queue);
        queue.finish(batch);
        let is_last = queue.in_flight.is_empty();
        drop(queue);
        self.written.notify_all();
        if is_last {
            // the writer may wait for it to end
            self.work.notify_all();
        }
    }

    /// Extents were written.
    pub fn disk_works(&self) {
        let mut queue = lock(&self.queue);
        queue.got_on();
        queue.attempts_at_stop = 0;
        let over = queue.trouble.take();
        drop(queue);
        if let Some(trouble) = over {
            info!(
                tier = self.number,
                "DBENGINE: the disk takes samples again, after {} seconds",
                trouble.since.elapsed().as_secs()
            );
        }
    }

    /// The disk refused these pages, which are all that the writer has. They go back to the queue, unless the engine stops
    /// and cannot wait.
    pub fn refused(&self, batches: Vec<(BatchId, Vec<Dirty>)>, error: &std::io::Error) {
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
        queue.attempts_at_stop += u32::from(queue.stop);
        let mut lost = Vec::new();
        for (batch, pages) in batches.into_iter().rev() {
            queue.finish(batch);
            for dirty in pages.into_iter().rev() {
                queue.pages.push_front(dirty);
            }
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

    /// These pages of an extent cannot be stored at all.
    pub fn lose_all(&self, batch: BatchId, pages: Vec<Dirty>) {
        for dirty in pages {
            self.lose(dirty);
        }
        self.batch_done(batch);
    }
}
