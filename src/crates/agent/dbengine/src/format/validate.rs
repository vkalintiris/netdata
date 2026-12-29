// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether a stored page can be used, and the repair of its times (C: `validate_page`, pdc.c).

use nd_base::Seconds;

use super::{BLOCK_SIZE, PageDescriptor};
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
pub fn entries_by_time(start_time_s: Seconds, end_time_s: Seconds, update_every_s: u32) -> u64 {
    if update_every_s == 0 {
        return 1;
    }
    let step = i64::from(update_every_s);
    (end_time_s.wrapping_sub(start_time_s.wrapping_sub(step)) / step) as u64
}

/// The latest end time believed at the current time `now_s`. Collection may stamp a sample up to a second ahead
/// (C: `max_acceptable_collected_time`).
pub fn latest_acceptable_time_s(now_s: Seconds) -> Seconds {
    now_s.saturating_add(1)
}

/// Validates a stored descriptor. `known_update_every_s` is the metric's frequency, or 0 when unknown.
/// `latest_end_s` bounds the end time and is usually [`latest_acceptable_time_s`]; 0 disables the check.
/// `None` means the page must not be used.
pub fn validate(
    descriptor: &PageDescriptor,
    known_update_every_s: u32,
    latest_end_s: Seconds,
) -> Option<ValidPage> {
    let kind = PageType::from_u8(descriptor.page_type)?;
    let start = (descriptor.start_time_ut / USEC_PER_SEC) as Seconds;
    let length = descriptor.page_length as usize;

    let (mut end, entries, max_length) = match kind {
        PageType::Gorilla32 => (
            start + Seconds::from(descriptor.gorilla_delta_s()),
            u64::from(descriptor.gorilla_entries()),
            // gorilla pages grow by whole buffers and may need more than a block
            BLOCK_SIZE + 2 * gorilla::BUFFER_BYTES,
        ),
        _ => (
            (descriptor.tail / USEC_PER_SEC) as Seconds,
            (length / kind.point_size()) as u64,
            BLOCK_SIZE,
        ),
    };

    // the frequency is not stored: it follows from the times and the count
    let mut update_every = if entries > 1 {
        (u64::from(end.wrapping_sub(start) as u32) / (entries - 1)) as u32
    } else {
        known_update_every_s
    };

    if length == 0
        || length > max_length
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
