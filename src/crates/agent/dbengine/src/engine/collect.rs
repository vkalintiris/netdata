// SPDX-License-Identifier: GPL-3.0-or-later
//! Collection: samples into the page of a metric.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use nd_base::{Seconds, SnFlags};
use nd_storage::{Collector, Priority, Sample};
use tracing::{error, warn};

use super::charge::Charge;
use super::live::{Hot, MetricRef, State};
use super::now_s;
use super::tier::TierState;
use crate::page::{self, Cursor, Page, PageType, TIER_PAGE_SIZE};

const USEC_PER_SEC: u64 = 1_000_000;

/// How long a collector waits for its last page to be read.
const MAX_WAIT: Duration = Duration::from_millis(100);
/// Clocks that differ by less are not worth to lose samples for.
const MAX_AHEAD: Seconds = 60;

pub struct PageCollector {
    metric: MetricRef,
    /// False while another collector stores the samples of this metric. This one then does nothing.
    is_first: bool,
    update_every: u32,
    /// Decides when the pages of a chart are full.
    seed: u64,
    /// Older samples are not stored, also after the page that had this one was dropped.
    last: Seconds,
    /// The counter after the last sample, NAN when it is not known. `None` until the metric has a counter sample.
    counter: Option<f64>,
    /// The counter that `counter` starts from, while the disk is slow to tell it. Until then the samples go to ordinary
    /// pages, which say how much the counter grows but not where it stands.
    base: Option<Receiver<Option<f64>>>,
}

impl PageCollector {
    pub fn new(metric: MetricRef, update_every: u32, seed: u64) -> Self {
        let mut collector = Self {
            metric,
            is_first: false,
            update_every: update_every.max(1),
            seed,
            last: 0,
            counter: None,
            base: None,
        };
        if !collector.take_over() {
            let tier = &collector.metric.tier;
            tier.counters.duplicate_collectors.fetch_add(1, Relaxed);
            if tier.logs.duplicates.ready() {
                error!(
                    tier = tier.number,
                    metric = %uuid::Uuid::from_bytes(collector.metric.entry.uuid),
                    "DBENGINE: a metric is collected twice; the samples of the second collector are ignored until the \
                     first one ends"
                );
            }
        }
        collector
    }

    /// Becomes the collector of the metric if there is no other.
    fn take_over(&mut self) -> bool {
        let mut state = self.metric.state();
        if state.collected {
            return false;
        }
        state.collected = true;
        state.update_every = self.update_every;
        self.last = state.latest();
        drop(state);
        self.metric.tier.collected.fetch_add(1, Relaxed);
        self.is_first = true;
        true
    }

    fn close(&self) {
        if self.is_first {
            TierState::close_page(&self.metric, &mut self.metric.state());
            self.metric.tier.wait_for_room();
        }
    }

    /// Whether the counter is known. If not, the samples of this counter are stored as ordinary ones.
    fn has_counter(&mut self) -> bool {
        if self.counter.is_none() {
            self.counter = Some(0.0);
            self.base = recover_counter(&self.metric);
            if let Some(base) = &self.base {
                // once one collector has waited in vain, the others do not
                let slow = &self.metric.tier.slow_counters;
                let wait = match slow.load(Relaxed) {
                    true => Duration::ZERO,
                    false => MAX_WAIT,
                };
                let base = base.recv_timeout(wait);
                slow.store(base.is_err(), Relaxed);
                if let Ok(base) = base {
                    self.start_from(base);
                }
            }
        } else if let Some(base) = &self.base {
            match base.try_recv() {
                Ok(base) => self.start_from(base),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.start_from(None),
            }
        }
        self.base.is_none()
    }

    fn start_from(&mut self, base: Option<f64>) {
        self.base = None;
        if let (Some(counter), Some(base)) = (&mut self.counter, base) {
            *counter += base;
            return;
        }
        let tier = &self.metric.tier;
        if tier.logs.counters.ready() {
            warn!(
                tier = tier.number,
                metric = %uuid::Uuid::from_bytes(self.metric.entry.uuid),
                "DBENGINE: the last page does not say where the counter stands; it goes on from zero"
            );
        }
    }

    /// After a clock that was ahead was set back, no sample would be newer than the last one. So this forgets the samples of
    /// the future. False when the clock was not ahead.
    fn rewind(&mut self, time: Seconds) -> bool {
        let now = now_s();
        let tier = &self.metric.tier;
        let mut state = self.metric.state();
        let last = self.last.max(state.latest());
        if last <= now + MAX_AHEAD || time > now + 1 {
            return false;
        }
        let (hot, closed) = state.rewind(now, time);
        let mut lost = 0;
        // what was collected before the clock jumped can be on the same page
        for data in closed {
            lost += u64::from(data.slots());
            if let Some(hot) = Hot::until(&data, now, &tier.shared.hot_bytes) {
                lost -= u64::from(hot.page.used());
                TierState::close(&self.metric, &mut state, hot);
            }
        }
        if let Some(hot) = hot {
            let data = hot.data();
            hot.charge.end(&tier.shared.hot_bytes);
            lost += u64::from(data.slots());
            if let Some(hot) = Hot::until(&data, now, &tier.shared.hot_bytes) {
                lost -= u64::from(hot.page.used());
                TierState::close(&self.metric, &mut state, hot);
            }
        }
        state.tidy();
        self.last = state.latest();
        drop(state);
        tier.counters.samples_lost.fetch_add(lost, Relaxed);
        if tier.logs.clock.ready() {
            warn!(
                tier = tier.number,
                "DBENGINE: the clock was set back by {} seconds; samples of the future are dropped",
                last - time
            );
        }
        true
    }
}

impl Collector for PageCollector {
    fn store(&mut self, sample: Sample) {
        let time = Seconds::try_from(sample.end_time / USEC_PER_SEC).unwrap_or(Seconds::MAX);
        if !self.is_first && !self.take_over() {
            return;
        }
        let mut is_counter = sample.flags.contains(SnFlags::COUNTER_SOURCE)
            && !sample.flags.contains(SnFlags::ORDINARY_SOURCE);
        if is_counter && (self.counter.is_none() || self.base.is_some()) {
            if sample.flags.contains(SnFlags::RESET) {
                // whatever it was, it starts again
                self.base = None;
                self.counter.get_or_insert(0.0);
            }
            // may wait for the disk, so not under the lock
            is_counter = self.has_counter();
        }
        if time <= self.last && !self.rewind(time) {
            return;
        }

        let tier = &self.metric.tier;
        let kind = tier.page_type.for_counter(is_counter);
        let update_every = Seconds::from(self.update_every);
        let mut state = self.metric.state();
        if time <= self.last.max(state.latest()) || tier.closing.load(Relaxed) {
            return;
        }

        let mut writer = Writer {
            counter: &mut self.counter,
            update_every,
            closed: false,
        };
        // the page takes the sample only if its slot is the next one, or near enough to fill what lies between
        let mut gaps = 0;
        if let Some(hot) = state.live().and_then(|live| live.hot.as_ref()) {
            let distance = time - hot.last;
            let slots = distance / update_every;
            let room = Seconds::from(hot.page.slots() - hot.page.used());
            if hot.page.kind() != kind
                || distance % update_every != 0
                || (slots > 1 && slots >= room)
            {
                writer.close(&self.metric, &mut state);
            } else {
                gaps = slots - 1;
            }
        }
        if state.live().is_none_or(|live| live.hot.is_none()) {
            let slots = slots_of_new_page(kind, tier.number, self.seed, time, self.update_every);
            let page = match *writer.counter {
                Some(counter) if is_counter => Page::new_counter(kind, slots, counter),
                _ => Page::new(kind, slots),
            };
            state.live_mut().hot = Some(Hot {
                charge: Charge::new(&tier.shared.hot_bytes, page.memory_len()),
                page: Arc::new(page),
                start: time,
                last: time - update_every,
                update_every: self.update_every,
            });
        }
        for _ in 0..gaps {
            writer.append(&self.metric, &mut state, page::Sample::GAP);
        }
        writer.append(
            &self.metric,
            &mut state,
            page::Sample {
                value: sample.sum,
                min: sample.min,
                max: sample.max,
                count: sample.count,
                anomaly_count: sample.anomaly_count,
                flags: sample.flags,
            },
        );
        let closed = writer.closed;
        drop(state);
        self.last = time;
        if closed {
            self.metric.tier.wait_for_room();
        }
    }

    fn flush(&mut self) {
        self.close();
    }

    fn set_update_every(&mut self, update_every: u32) {
        let update_every = update_every.max(1);
        if update_every != self.update_every {
            self.close();
            self.update_every = update_every;
            if self.is_first {
                self.metric.state().update_every = update_every;
            }
        }
    }

    fn finish(self: Box<Self>) -> bool {
        self.close();
        self.metric.state().retention().is_some()
    }
}

impl Drop for PageCollector {
    fn drop(&mut self) {
        if self.is_first {
            self.close();
            self.metric.state().collected = false;
            self.metric.tier.collected.fetch_sub(1, Relaxed);
        }
    }
}

/// Appends to the hot page while the lock of the metric is held.
struct Writer<'a> {
    counter: &'a mut Option<f64>,
    update_every: Seconds,
    closed: bool,
}

/// The count of an ordinary page of a higher tier can be wrong when it is large. It is still the best that there is to make a
/// counter from.
pub fn without_unknown_count(flags: SnFlags) -> SnFlags {
    flags.without(SnFlags::COUNT_UNKNOWN)
}

impl Writer<'_> {
    fn append(&mut self, metric: &MetricRef, state: &mut State, sample: page::Sample) {
        let Some(hot) = &mut state.live_mut().hot else {
            return;
        };
        // a page that is copied because a reader shares it has another capacity, so its size is always looked at
        let page = Arc::make_mut(&mut hot.page);
        let slot = u32::from(page.used());
        if page.append(slot, sample).is_err() {
            // the slot is the next one, and a full page is closed at once
            debug_assert!(false, "a page refused its next sample");
            return;
        }
        let bytes = page.memory_len();
        hot.charge.set(&metric.tier.shared.hot_bytes, bytes);
        hot.last += self.update_every;
        let kind = page.kind();
        let full = page.used() >= page.slots();
        if let Some(counter) = self.counter {
            let mut point = kind.retained(&sample);
            if !kind.is_counter() {
                point.flags = without_unknown_count(point.flags);
            }
            if !point.advance_counter(counter, self.update_every, true) {
                *counter = f64::NAN;
            }
        }
        if full {
            self.close(metric, state);
        }
    }

    fn close(&mut self, metric: &MetricRef, state: &mut State) {
        TierState::close_page(metric, state);
        self.closed = true;
    }
}

/// The samples until the page of a chart is full, so that all its metrics fill their pages at the same time, and other
/// charts at other times. The writer then gets an even stream, with the pages of a chart in one extent.
fn slots_of_new_page(
    kind: PageType,
    tier: usize,
    seed: u64,
    time: Seconds,
    update_every: u32,
) -> u16 {
    let bytes = TIER_PAGE_SIZE.get(tier).copied().unwrap_or(384);
    let max = ((bytes - kind.header_len()) / kind.point_size()) as u64;
    let target = seed % max;
    let position = (time.unsigned_abs() / u64::from(update_every)) % max;
    let slots = match (target + max - position) % max {
        0 => max,
        slots => slots,
    };
    slots.max(max / 3).max(3) as u16
}

/// Finds the counter after the last stored sample of a metric. `None` when there is no sample, so that it starts from zero.
/// Another thread reads, because a disk that hangs must not stop collection.
fn recover_counter(metric: &MetricRef) -> Option<Receiver<Option<f64>>> {
    let (last, is_in_memory) = {
        let state = metric.state();
        let live = state.live();
        let last = state.latest();
        (
            last,
            live.is_some_and(|live| live.closed.last().is_some_and(|page| page.end == last)),
        )
    };
    if last == 0 {
        return None;
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    if is_in_memory {
        let _ = sender.send(counter_at(metric, last));
        return Some(receiver);
    }
    let metric = metric.clone();
    let pool = &Arc::clone(&metric.tier.shared).pool;
    pool.submit(Priority::Internal, move || {
        let _ = sender.send(counter_at(&metric, last));
    });
    Some(receiver)
}

/// The counter after the sample at `last`, if its page can say it.
fn counter_at(metric: &MetricRef, last: Seconds) -> Option<f64> {
    let tier = &metric.tier;
    let (pages, _) = tier.pages(&metric.entry, last, last);
    let data = tier.load(&metric.entry, pages.last()?).ok()?;
    data.page.counter_anchor()?;
    let mut cursor = Cursor::new(&data.page, 0, data.update_every);
    for _ in 0..data.slots() {
        let point = cursor.next(&data.page)?;
        if point.flags.contains(SnFlags::COUNTER_INVALID) {
            return None;
        }
    }
    cursor.counter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_of_a_chart_fill_their_pages_together() {
        let kind = PageType::Gorilla32;
        for time in [1_000_000, 1_000_100, 1_000_600] {
            // wherever a page starts, it ends at the same phase
            let slots = i64::from(slots_of_new_page(kind, 0, 77, time, 1));
            assert!((341..=1024).contains(&slots));
            if slots > 341 {
                assert_eq!((time + slots) % 1024, 77);
            }
        }
        assert_eq!(
            slots_of_new_page(kind, 0, 1_000_000 % 1024, 1_000_000, 1),
            1024
        );
        assert_eq!(
            slots_of_new_page(PageType::ArrayTier1Counter, 2, 0, 0, 3600),
            15
        );
    }
}
