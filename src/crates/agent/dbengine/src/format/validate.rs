// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether a stored page can be used, and the repair of its times (C: `validate_page`, pdc.c).

use nd_base::Seconds;

use super::PageDescriptor;
use crate::page::{PageType, gorilla};

const USEC_PER_SEC: u64 = 1_000_000;

/// A descriptor after validation: what to trust about the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidPage {
    pub start_time_s: Seconds,
    pub end_time_s: Seconds,
    pub update_every_s: u32,
    /// Samples the page holds.
    pub entries: u64,
}

/// Samples a time range holds at a collection frequency (C: `page_entries_by_time`).
pub(crate) fn entries_by_time(
    start_time_s: Seconds,
    end_time_s: Seconds,
    update_every_s: u32,
) -> u64 {
    if update_every_s == 0 {
        return 1;
    }
    let step = i64::from(update_every_s);
    (end_time_s.wrapping_sub(start_time_s.wrapping_sub(step)) / step) as u64
}

/// The latest end time believed at the current time `now_s`. Collection may stamp a sample up to a second ahead
/// (C: `max_acceptable_collected_time`).
pub(crate) fn latest_acceptable_time_s(now_s: Seconds) -> Seconds {
    now_s.saturating_add(1)
}

/// Validates a stored descriptor. `known_update_every_s` is the metric's frequency, or 0 when unknown.
/// `latest_end_s` bounds the end time and is usually `latest_acceptable_time_s`; 0 disables the check.
/// `None` means the page must not be used. Counter pages store their frequency, so they are never repaired.
pub fn validate(
    descriptor: &PageDescriptor,
    known_update_every_s: u32,
    latest_end_s: Seconds,
) -> Option<ValidPage> {
    let kind = PageType::from_u8(descriptor.page_type)?;
    let start = (descriptor.start_time_ut / USEC_PER_SEC) as Seconds;
    let length = descriptor.page_length as usize;
    if length > kind.max_disk_len() {
        return None;
    }
    let payload = length.checked_sub(kind.header_len())?;
    if kind.is_gorilla()
        && (descriptor.tail_entries() == 0 || !payload.is_multiple_of(gorilla::BUFFER_BYTES))
    {
        return None;
    }

    if kind.is_counter() {
        let (entries, update_every_s) = (descriptor.tail_entries(), descriptor.tail_seconds());
        if entries == 0
            || update_every_s == 0
            || (!kind.is_gorilla()
                && payload as u64 != u64::from(entries) * kind.point_size() as u64)
        {
            return None;
        }
        // start is at most u64::MAX / 10^6 and the product is below 2^64
        let duration = u64::from(entries - 1) * u64::from(update_every_s);
        let end = start.checked_add(Seconds::try_from(duration).ok()?)?;
        if start == 0 || (latest_end_s != 0 && end > latest_end_s) {
            return None;
        }
        return Some(ValidPage {
            start_time_s: start,
            end_time_s: end,
            update_every_s,
            entries: u64::from(entries),
        });
    }

    let (mut end, entries) = if kind.is_gorilla() {
        (
            start + Seconds::from(descriptor.tail_seconds()),
            u64::from(descriptor.tail_entries()),
        )
    } else {
        (
            (descriptor.tail / USEC_PER_SEC) as Seconds,
            (length / kind.point_size()) as u64,
        )
    };

    // the frequency is not stored: it follows from the times and the count
    let mut update_every = if entries > 1 {
        (u64::from(end.wrapping_sub(start) as u32) / (entries - 1)) as u32
    } else {
        known_update_every_s
    };

    // without a whole point the repair below would put the end before the start
    if entries == 0
        || start > end
        || (latest_end_s != 0 && end > latest_end_s)
        || start <= 0
        || end <= 0
        || (start == end && entries > 1)
        || (update_every == 0 && entries > 1)
    {
        return None;
    }

    if update_every != 0 {
        if entries != entries_by_time(start, end, update_every) {
            if known_update_every_s < update_every {
                update_every = known_update_every_s;
            }
            let end_of = |step: u32| {
                (start as u64).wrapping_add(entries.wrapping_sub(1).wrapping_mul(u64::from(step)))
                    as Seconds
            };
            let new_end = end_of(update_every);
            if new_end <= end {
                end = new_end;
            } else {
                update_every = known_update_every_s;
                end = end_of(update_every);
            }
        }
    } else {
        update_every = known_update_every_s;
    }

    Some(ValidPage {
        start_time_s: start,
        end_time_s: end,
        update_every_s: update_every,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(page_type: PageType, page_length: u32, tail: u64) -> PageDescriptor {
        PageDescriptor {
            page_type: page_type as u8,
            uuid: [1; 16],
            page_length,
            start_time_ut: 100 * USEC_PER_SEC,
            tail,
        }
    }

    #[test]
    fn a_page_shorter_than_one_point_is_not_used() {
        for (kind, length) in [(PageType::Array32, 3), (PageType::ArrayTier1, 15)] {
            let short = descriptor(kind, length, 200 * USEC_PER_SEC);
            assert_eq!(validate(&short, 10, 1000), None, "{kind:?}");
        }
    }

    /// Where `usize` has 32 bits, this many entries of 4 bytes come round to 4 bytes.
    #[test]
    fn a_count_that_does_not_fit_the_length_is_not_used() {
        let tail = PageDescriptor::counted_tail((1 << 30) + 1, 1);
        let counter = descriptor(PageType::Array32Counter, 8 + 4, tail);
        assert_eq!(validate(&counter, 1, 0), None);
    }
}
