// SPDX-License-Identifier: GPL-3.0-or-later
//! The samples of one metric. A sample has no time of its own: all of them are `update_every` apart and end at `last`,
//! so a collection gap is stored as empty slots.

use nd_base::{Seconds, SnFlags, StorageNumber, StoragePoint};
use nd_storage::Retention;

/// A copy adds up fewer slots than this to know the counter at its first sample, however large the ring is.
const TOTAL_SLOTS: usize = 1024;

/// The running total of the rates of a counter, the same sum that the disk engine keeps for its pages.
struct Totals {
    /// After the last sample.
    total: f64,
    /// Before the oldest sample of the counter that is in the ring.
    oldest: f64,
    /// Before every [`TOTAL_SLOTS`]-th slot.
    checkpoints: Box<[f64]>,
}

/// A copy of the samples of a metric, which collection cannot change any more.
#[derive(Clone, Debug, PartialEq)]
pub struct RingCopy {
    pub update_every: u32,
    /// The samples are the rates of a counter.
    pub counter: bool,
    /// The times of the first and last sample in the ring. Only the newest samples that are all of a counter, or all
    /// not, count as being in the ring.
    pub stored: Retention,
    /// The time of `samples[0]`; zero when the asked interval does not overlap `stored`, or samples were not asked for.
    pub first: Seconds,
    /// The counter before `samples[0]`; zero for other metrics.
    pub total: f64,
    pub samples: Vec<StorageNumber>,
}

/// What a query reads.
pub(crate) struct Window {
    pub(crate) samples: Vec<StorageNumber>,
    /// The time of the first of `samples`.
    pub(crate) first: Seconds,
    /// The time of the newest sample in the ring. Before `first` when there is nothing to read.
    pub(crate) last: Seconds,
}

pub(crate) struct Ring {
    /// The bits of storage numbers. Plain integers, so that a large ring is allocated as untouched zero pages. A slot
    /// is written before it is read.
    slots: Box<[u32]>,
    /// The next slot to write.
    head: usize,
    /// How many samples are in the ring.
    len: usize,
    /// How many of the newest ones are all of a counter, or all not.
    of_kind: usize,
    /// The time of the newest sample; zero when the ring is empty.
    last: Seconds,
    update_every: u32,
    counter: bool,
    /// Made by the first rate of a counter; it then lives as long as the ring.
    totals: Option<Box<Totals>>,
}

fn add(total: &mut f64, number: u32, update_every: u32) {
    let number = StorageNumber(number);
    let point = StoragePoint {
        sum: number.unpack(),
        count: 1,
        flags: number.flags(),
        ..StoragePoint::UNSET
    };
    // a total that cannot be followed stays as it was
    let _ = point.advance_counter(total, Seconds::from(update_every), true);
}

impl Ring {
    pub(crate) fn new(entries: u32, update_every: u32) -> Self {
        Self {
            slots: vec![0; entries.max(1) as usize].into_boxed_slice(),
            head: 0,
            len: 0,
            of_kind: 0,
            last: 0,
            update_every: update_every.max(1),
            counter: false,
            totals: None,
        }
    }

    pub(crate) fn update_every(&self) -> u32 {
        self.update_every
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn step(&self) -> Seconds {
        Seconds::from(self.update_every)
    }

    /// The time of the sample `age` samples before the newest one.
    fn time_of(&self, age: usize) -> Seconds {
        self.last
            .saturating_sub((age as Seconds).saturating_mul(self.step()))
    }

    /// The slot of the sample `age` samples before the newest one, for an age below `len`.
    fn slot_of(&self, age: usize) -> usize {
        let entries = self.slots.len();
        (self.head + entries - 1 - age) % entries
    }

    fn samples_from(&self, slot: usize, count: usize) -> Vec<StorageNumber> {
        let (wrapped, from) = self
            .slots
            .split_at_checked(slot)
            .unwrap_or((&self.slots, &[]));
        let from = from.get(..count).unwrap_or(from);
        let wrapped = wrapped.get(..count - from.len()).unwrap_or(wrapped);
        let mut samples = Vec::with_capacity(from.len() + wrapped.len());
        samples.extend(from.iter().map(|&n| StorageNumber(n)));
        samples.extend(wrapped.iter().map(|&n| StorageNumber(n)));
        samples
    }

    /// The first second is one interval before the oldest sample: that is where its interval starts.
    pub(crate) fn retention(&self) -> Option<Retention> {
        (self.len > 0).then(|| Retention {
            first: self.time_of(self.len),
            last: self.last,
        })
    }

    /// Forgets all samples. The counter goes on.
    pub(crate) fn flush(&mut self) {
        if let Some(totals) = &mut self.totals {
            totals.oldest = totals.total;
        }
        self.head = 0;
        self.len = 0;
        self.of_kind = 0;
        self.last = 0;
    }

    pub(crate) fn set_update_every(&mut self, update_every: u32) {
        self.flush();
        self.update_every = update_every.max(1);
    }

    fn append(&mut self, number: StorageNumber) {
        let entries = self.slots.len();
        let head = self.head;
        let update_every = self.update_every;
        let totals = self.counter.then(|| {
            self.totals.get_or_insert_with(|| {
                Box::new(Totals {
                    total: 0.0,
                    oldest: 0.0,
                    checkpoints: vec![0.0; entries.div_ceil(TOTAL_SLOTS)].into_boxed_slice(),
                })
            })
        });
        let Some(slot) = self.slots.get_mut(head) else {
            return;
        };
        if let Some(totals) = totals {
            if self.of_kind == entries {
                add(&mut totals.oldest, *slot, update_every);
            }
            if head.is_multiple_of(TOTAL_SLOTS)
                && let Some(checkpoint) = totals.checkpoints.get_mut(head / TOTAL_SLOTS)
            {
                *checkpoint = totals.total;
            }
            add(&mut totals.total, number.0, update_every);
        }
        *slot = number.0;
        self.head = if head + 1 >= entries { 0 } else { head + 1 };
        self.len = (self.len + 1).min(entries);
        self.of_kind = (self.of_kind + 1).min(entries);
    }

    /// Takes a sample of the second `at`. One that is not newer than the newest is dropped.
    pub(crate) fn store(&mut self, at: Seconds, value: f64, flags: SnFlags) {
        if at <= self.last {
            return;
        }
        let step = self.step();
        if self.last != 0 && at - self.last > step {
            if (at - self.last) / step >= self.slots.len() as Seconds {
                self.flush();
            } else {
                // only the missed intervals; the sample at `at` follows
                for _ in 0..(at - self.last - 1) / step {
                    self.append(StorageNumber::EMPTY);
                }
            }
        }

        let counter = flags.0 & SnFlags::SOURCE.0 == SnFlags::COUNTER_SOURCE.0;
        if counter != self.counter {
            self.counter = counter;
            self.of_kind = 0;
            if let Some(totals) = &mut self.totals {
                totals.oldest = totals.total;
            }
        }
        self.append(StorageNumber::pack(value, flags));
        self.last = at;
    }

    /// The samples that a query from `after` to `before` reads: from the first one at or after `after` to the first one
    /// at or after `before`, or the newest.
    pub(crate) fn window(&self, after: Seconds, before: Seconds) -> Window {
        if self.len == 0 || after > before {
            return Window {
                samples: Vec::new(),
                first: 0,
                last: -1,
            };
        }
        let age = |t: Seconds| {
            let age = self.last.saturating_sub(t).max(0) / self.step();
            usize::try_from(age).map_or(self.len - 1, |age| age.min(self.len - 1))
        };
        let (oldest, newest) = (age(after), age(before));
        Window {
            samples: self.samples_from(self.slot_of(oldest), oldest - newest + 1),
            first: self.time_of(oldest),
            last: self.last,
        }
    }

    /// The counter before `slot`, which is `skipped` samples after the oldest one of the counter.
    fn total_before(&self, totals: &Totals, slot: usize, skipped: usize) -> f64 {
        // the closest total before the slot, unless newer samples have overwritten the place that it is for
        let mut missing = slot % TOTAL_SLOTS;
        let mut total = totals
            .checkpoints
            .get(slot / TOTAL_SLOTS)
            .copied()
            .unwrap_or_default();
        if missing > skipped {
            missing = skipped;
            total = totals.oldest;
        }
        for &number in self.slots.iter().take(slot).skip(slot - missing) {
            add(&mut total, number, self.update_every);
        }
        total
    }

    /// The samples from `after` to `before`, both included. None when the ring has none at all.
    pub(crate) fn copy(
        &self,
        after: Seconds,
        before: Seconds,
        with_samples: bool,
    ) -> Option<RingCopy> {
        if after > before || self.of_kind == 0 {
            return None;
        }
        let step = self.step();
        let stored = Retention {
            first: self.time_of(self.of_kind - 1),
            last: self.last,
        };
        let mut copy = RingCopy {
            update_every: self.update_every,
            counter: self.counter,
            stored,
            first: 0,
            total: 0.0,
            samples: Vec::new(),
        };
        if with_samples && after <= stored.last && before >= stored.first {
            // both counts are within the stored samples, because the intervals overlap
            let skipped = (after.max(stored.first) - stored.first + step - 1) / step;
            let end = (before.min(stored.last) - stored.first) / step + 1;
            let slot = self.slot_of(self.of_kind - 1 - skipped as usize);
            copy.first = stored.first + skipped * step;
            if let Some(totals) = self.totals.as_deref().filter(|_| self.counter) {
                copy.total = self.total_before(totals, slot, skipped as usize);
            }
            copy.samples = self.samples_from(slot, (end - skipped).max(0) as usize);
        }
        Some(copy)
    }
}
