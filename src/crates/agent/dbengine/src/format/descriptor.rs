// SPDX-License-Identifier: GPL-3.0-or-later
//! The 37-byte description of a page, the same in extents and in journal v1.

use super::{put, u32_at, u64_at};
use crate::Uuid;

/// Bytes of an encoded descriptor.
pub(crate) const DESCRIPTOR_BYTES: usize = 37;

/// A page description as stored: nothing here is validated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageDescriptor {
    pub page_type: u8,
    pub uuid: Uuid,
    /// Bytes of the uncompressed page.
    pub page_length: u32,
    pub start_time_ut: u64,
    /// The last 8 bytes: the end time of ordinary array pages, or [`Self::counted_tail`].
    pub tail: u64,
}

impl PageDescriptor {
    /// The tail of gorilla and counter pages: the slots, then the seconds from the first to the last sample for
    /// ordinary gorilla pages, or the collection frequency for counter pages.
    pub fn counted_tail(entries: u32, seconds: u32) -> u64 {
        u64::from(entries) | u64::from(seconds) << 32
    }

    pub(crate) fn tail_entries(&self) -> u32 {
        self.tail as u32
    }

    pub(crate) fn tail_seconds(&self) -> u32 {
        (self.tail >> 32) as u32
    }

    /// Reads a descriptor from the first [`DESCRIPTOR_BYTES`] of `bytes`.
    pub(crate) fn decode(bytes: &[u8]) -> Self {
        Self {
            page_type: bytes[0],
            uuid: bytes[1..17].try_into().expect("16 bytes"),
            page_length: u32_at(bytes, 17),
            start_time_ut: u64_at(bytes, 21),
            tail: u64_at(bytes, 29),
        }
    }

    pub(crate) fn encode(&self, bytes: &mut [u8]) {
        bytes[0] = self.page_type;
        put(bytes, 1, &self.uuid);
        put(bytes, 17, &self.page_length.to_le_bytes());
        put(bytes, 21, &self.start_time_ut.to_le_bytes());
        put(bytes, 29, &self.tail.to_le_bytes());
    }
}
