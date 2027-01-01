// SPDX-License-Identifier: GPL-3.0-or-later
//! The number of rows of each value of a field, in slots of time.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;

/// The slots that an answer has, more or less: their width is one that people know.
pub const HISTOGRAM_SLOTS: usize = 150;

const MAX_SLOTS: usize = 1001;

#[derive(Debug, Clone)]
pub struct HistogramBucket {
    pub start_realtime_usec: u64,
    pub end_realtime_usec: u64,
}

#[derive(Debug, Clone)]
pub struct Histogram {
    pub field: Vec<u8>,
    pub buckets: Vec<HistogramBucket>,
    /// The counts of each value that has any, one for each bucket.
    pub values: HashMap<Vec<u8>, Vec<u64>>,
}

/// The histograms have other slots, so they cannot be one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DifferentSlots;

impl fmt::Display for DifferentSlots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the histograms have different slots")
    }
}

impl std::error::Error for DifferentSlots {}

impl Histogram {
    /// A histogram without counts for a window of time.
    pub fn new(field: &[u8], after_usec: u64, before_usec: u64, target_slots: usize) -> Self {
        let mut width = bar_width_usec(after_usec, before_usec, target_slots.max(1));
        let start = slot_baseline_usec(after_usec, width);
        let mut end = slot_baseline_usec(before_usec, width).saturating_add(width);
        let mut count = end
            .saturating_sub(start)
            .checked_div(width)
            .unwrap_or(0)
            .saturating_add(1) as usize;
        if count > MAX_SLOTS {
            count = MAX_SLOTS;
            let widths = MAX_SLOTS as u64 - 1;
            width = (end.saturating_sub(start) / widths).max(1);
            end = start.saturating_add(width.saturating_mul(widths));
        }
        let buckets = (0..count)
            .map(|index| {
                let slot_start = start.saturating_add(width.saturating_mul(index as u64));
                HistogramBucket {
                    start_realtime_usec: slot_start,
                    end_realtime_usec: if index + 1 == count {
                        end.saturating_add(1)
                    } else {
                        slot_start.saturating_add(width)
                    },
                }
            })
            .collect();
        Self {
            field: field.to_vec(),
            buckets,
            values: HashMap::new(),
        }
    }

    /// The slot of a time. Times outside the window are in the slot that is next to them.
    #[inline]
    pub fn bucket_index(&self, realtime_usec: u64) -> Option<usize> {
        let first = self.buckets.first()?;
        let width = first
            .end_realtime_usec
            .saturating_sub(first.start_realtime_usec)
            .max(1);
        bucket_index_from_bounds(
            realtime_usec,
            first.start_realtime_usec,
            width,
            self.buckets.len(),
        )
    }

    pub fn add(&mut self, value: &[u8], bucket_index: usize, count: u64) {
        if !self.values.contains_key(value) {
            self.values
                .insert(value.to_vec(), vec![0; self.buckets.len()]);
        }
        if let Some(total) = self
            .values
            .get_mut(value)
            .and_then(|counts| counts.get_mut(bucket_index))
        {
            *total = total.saturating_add(count);
        }
    }

    pub fn add_counts(&mut self, value: Vec<u8>, counts: Vec<u64>) {
        match self.values.entry(value) {
            Entry::Vacant(entry) => {
                entry.insert(counts);
            }
            Entry::Occupied(mut entry) => {
                for (total, count) in entry.get_mut().iter_mut().zip(counts) {
                    *total = total.saturating_add(count);
                }
            }
        }
    }

    /// Adds the counts of `source` to `target`, which is empty at first.
    pub fn merge(target: &mut Option<Self>, source: Self) -> Result<(), DifferentSlots> {
        let Some(target) = target else {
            *target = Some(source);
            return Ok(());
        };
        if target.field != source.field
            || target.buckets.len() != source.buckets.len()
            || target.buckets.iter().zip(source.buckets.iter()).any(
                |(target_bucket, source_bucket)| {
                    target_bucket.start_realtime_usec != source_bucket.start_realtime_usec
                        || target_bucket.end_realtime_usec != source_bucket.end_realtime_usec
                },
            )
        {
            return Err(DifferentSlots);
        }
        for (value, counts) in source.values {
            target.add_counts(value, counts);
        }
        Ok(())
    }

    pub(crate) fn after_seconds(&self) -> u64 {
        self.buckets
            .first()
            .map(|bucket| bucket.start_realtime_usec / 1_000_000)
            .unwrap_or(0)
    }

    pub(crate) fn before_seconds(&self) -> u64 {
        self.buckets
            .last()
            .map(|bucket| bucket.end_realtime_usec / 1_000_000)
            .unwrap_or(0)
    }

    pub(crate) fn slot_seconds(&self) -> u64 {
        self.buckets
            .first()
            .map(|bucket| {
                bucket
                    .end_realtime_usec
                    .saturating_sub(bucket.start_realtime_usec)
                    .checked_div(1_000_000)
                    .unwrap_or(1)
                    .max(1)
            })
            .unwrap_or(1)
    }
}

#[inline]
pub fn bucket_index_from_bounds(
    realtime_usec: u64,
    start_realtime_usec: u64,
    bucket_width_usec: u64,
    bucket_count: usize,
) -> Option<usize> {
    if bucket_count == 0 {
        return None;
    }
    realtime_usec
        .saturating_sub(start_realtime_usec)
        .checked_div(bucket_width_usec.max(1))
        .map(|index| (index as usize).min(bucket_count - 1))
}

fn bar_width_usec(after: u64, before: u64, target_buckets: usize) -> u64 {
    const USEC_PER_SEC: u64 = 1_000_000;
    const VALID_DURATIONS_SECONDS: &[u64] = &[
        1, 2, 5, 10, 15, 30, 60, 120, 180, 300, 600, 900, 1800, 3600, 7200, 21600, 28800, 43200,
        86400, 172800, 259200, 432000, 604800, 1209600, 2592000,
    ];
    let duration = before.saturating_sub(after);
    for seconds in VALID_DURATIONS_SECONDS.iter().rev() {
        let width = seconds.saturating_mul(USEC_PER_SEC);
        if width != 0 && duration / width >= target_buckets as u64 {
            return width;
        }
    }
    USEC_PER_SEC
}

fn slot_baseline_usec(value: u64, width: u64) -> u64 {
    value.saturating_sub(value % width.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_have_a_width_that_people_know() {
        let hour = Histogram::new(b"F", 3_600_000_000, 7_200_000_000, HISTOGRAM_SLOTS);
        assert_eq!(hour.slot_seconds(), 15);
        assert_eq!(hour.after_seconds(), 3600);
        assert_eq!(hour.bucket_index(3_600_000_000), Some(0));
        assert_eq!(hour.bucket_index(3_615_000_000), Some(1));
        assert_eq!(hour.bucket_index(u64::MAX), Some(hour.buckets.len() - 1));
    }

    #[test]
    fn a_long_window_has_a_limit_of_slots() {
        let ages = Histogram::new(b"F", 0, 4_000_000_000_000_000, HISTOGRAM_SLOTS);
        assert_eq!(ages.buckets.len(), MAX_SLOTS);
    }

    #[test]
    fn only_histograms_with_the_same_slots_are_added() {
        let mut one = Histogram::new(b"F", 0, 60_000_000, 10);
        one.add(b"a", 1, 2);
        let mut target = None;
        Histogram::merge(&mut target, one.clone()).unwrap();
        Histogram::merge(&mut target, one).unwrap();
        assert_eq!(target.as_ref().unwrap().values[b"a".as_slice()][1], 4);
        let other = Histogram::new(b"F", 0, 600_000_000, 10);
        assert_eq!(Histogram::merge(&mut target, other), Err(DifferentSlots));
    }
}
