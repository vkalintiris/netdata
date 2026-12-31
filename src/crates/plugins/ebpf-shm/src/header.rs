// SPDX-License-Identifier: GPL-3.0-or-later

use crate::bytes::Bytes;

/// A writer that does not say its interval is gone after this many microseconds.
const STALE: u64 = 60_000_000;

/// What stands before the rows of both segments: `struct ebpfgo_shm_header`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// Which parts of the rows are filled.
    pub flags: u32,
    /// Seconds between two publications; zero when the writer does not say.
    pub update_every: u32,
    /// Microseconds of the monotonic clock; zero when no writer lives.
    pub published: u64,
    /// Rows that are filled.
    pub live: u32,
}

impl Header {
    pub(crate) const SIZE: usize = 24;

    pub(crate) fn read(from: Bytes<'_>) -> Self {
        Self {
            flags: from.u32(0),
            update_every: from.u32(4),
            published: from.u64(8),
            live: from.u32(16),
        }
    }

    pub fn has_page_cache(&self) -> bool {
        self.flags & 1 != 0
    }
    pub fn has_sockets(&self) -> bool {
        self.flags & 2 != 0
    }
    pub fn has_directory_cache(&self) -> bool {
        self.flags & 4 != 0
    }
    pub fn has_files(&self) -> bool {
        self.flags & 8 != 0
    }
    /// The writer counts failed calls on files too.
    pub fn has_file_errors(&self) -> bool {
        self.has_files() && self.flags & 16 != 0
    }

    /// Microseconds since the publication; None when its writer is gone. `now` is the monotonic clock.
    pub(crate) fn age(&self, now: u64) -> Option<u64> {
        let limit = match self.update_every {
            0 => STALE,
            every => (u64::from(every) * 2 + 5) * 1_000_000,
        };
        // a time that is still to come is from before the machine started
        let age = now.checked_sub(self.published)?;
        (self.published != 0 && age <= limit).then_some(age)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_writer_is_gone_after_two_intervals() {
        let mut header = Header {
            update_every: 10,
            published: 10_000_000,
            ..Header::default()
        };
        assert_eq!(header.age(35_000_000), Some(25_000_000));
        assert_eq!(header.age(35_000_001), None);
        assert_eq!(header.age(9_000_000), None);
        header.update_every = 0;
        assert_eq!(header.age(70_000_000), Some(60_000_000));
        header.published = 0;
        assert_eq!(header.age(1), None);
    }
}
