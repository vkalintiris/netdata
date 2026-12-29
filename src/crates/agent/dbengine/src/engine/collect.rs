// SPDX-License-Identifier: GPL-3.0-or-later
//! Collection: samples into the page of a metric.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use nd_base::{Seconds, SnFlags};
use nd_storage::{Collector, Sample};
use tracing::warn;

use super::live::{Hot, MetricRef, State};
use super::tier::TierState;
use crate::page::{self, Cursor, Page, PageType, TIER_PAGE_SIZE};

const USEC_PER_SEC: u64 = 1_000_000;

pub struct PageCollector {
    metric: MetricRef,
    update_every: u32,
    /// Decides when the pages of a chart are full.
    seed: u64,
    /// Older samples are not stored, also after the page that had this one was dropped.
    last: Seconds,
    /// The counter after the last sample, NAN when it is not known. `None` until the metric has a counter sample.
    counter: Option<f64>,
}

impl PageCollector {
    pub fn new(metric: MetricRef, update_every: u32, seed: u64) -> Self {
        let update_every = update_every.max(1);
        let last = {
            let mut state = metric.state();
            state.update_every = update_every;
            state.latest()
        };
        metric.tier.collected.fetch_add(1, Relaxed);
        Self {
            metric,
            update_every,
            seed,
            last,
            counter: None,
        }
    }

    fn close(&self) {
        TierState::close_page(&self.metric, &mut self.metric.state());
        self.metric.tier.wait_for_room();
    }
}

impl Collector for PageCollector {
    fn store(&mut self, sample: Sample) {
        let tier = &self.metric.tier;
        let time = Seconds::try_from(sample.end_time / USEC_PER_SEC).unwrap_or(Seconds::MAX);
        let is_counter = sample.flags.contains(SnFlags::COUNTER_SOURCE)
            && !sample.flags.contains(SnFlags::ORDINARY_SOURCE);
        if is_counter && self.counter.is_none() {
            // may read the disk, so not under the lock
            self.counter = Some(recover_counter(&self.metric));
        }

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
            let bytes = page.memory_len() as u64;
            tier.shared.hot_bytes.fetch_add(bytes, Relaxed);
            state.live_mut().hot = Some(Hot {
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
            self.metric.state().update_every = update_every;
        }
    }

    fn finish(self: Box<Self>) -> bool {
        self.close();
        self.metric.state().retention().is_some()
    }
}

impl Drop for PageCollector {
    fn drop(&mut self) {
        self.close();
        self.metric.tier.collected.fetch_sub(1, Relaxed);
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
        let shared = Arc::strong_count(&hot.page) > 1;
        let page = Arc::make_mut(&mut hot.page);
        let slot = u32::from(page.used());
        // a page that was copied for a reader has another capacity
        let before = if shared { page.memory_len() } else { 0 };
        let Ok(grown) = page.append(slot, sample) else {
            // the slot is the next one, and a full page is closed at once
            debug_assert!(false, "a page refused its next sample");
            return;
        };
        let grown = if shared {
            page.memory_len().saturating_sub(before)
        } else {
            grown
        };
        if grown > 0 {
            metric
                .tier
                .shared
                .hot_bytes
                .fetch_add(grown as u64, Relaxed);
        }
        hot.last += self.update_every;
        let (kind, start) = (page.kind(), hot.start);
        let (full, has_value) = (page.used() >= page.slots(), !page.is_empty());
        if let Some(counter) = self.counter {
            let mut point = kind.retained(&sample);
            if !kind.is_counter() {
                point.flags = without_unknown_count(point.flags);
            }
            if !point.advance_counter(counter, self.update_every, true) {
                *counter = f64::NAN;
            }
        }
        if has_value {
            state.lower_first(start);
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

/// The counter after the last stored sample of a metric, from its last page. Zero when that page cannot say it.
fn recover_counter(metric: &MetricRef) -> f64 {
    let tier = &metric.tier;
    let last = metric.state().latest();
    if last == 0 {
        return 0.0;
    }
    let (pages, _) = tier.pages(&metric.entry, last, last);
    let counter = pages.last().and_then(|page| {
        let data = tier.load(&metric.entry, page).ok()?;
        data.page.counter_anchor()?;
        let mut cursor = Cursor::new(&data.page, 0, data.update_every);
        for _ in 0..data.slots() {
            let point = cursor.next(&data.page)?;
            if point.flags.contains(SnFlags::COUNTER_INVALID) {
                return None;
            }
        }
        cursor.counter()
    });
    counter.unwrap_or_else(|| {
        warn!(
            tier = tier.number,
            metric = %uuid::Uuid::from_bytes(metric.entry.uuid),
            "DBENGINE: the last page does not say where the counter stands; it goes on from zero"
        );
        0.0
    })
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
