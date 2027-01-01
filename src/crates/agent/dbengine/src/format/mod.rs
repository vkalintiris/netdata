// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of a tier directory, byte for byte as the C daemon writes and reads them.
//!
//! All integers are little endian and all checksums are CRC32 (IEEE). Readers treat file contents as
//! untrusted: they neither panic on them nor allocate beyond the bounds C enforces.

pub mod descriptor;
pub mod extent;
pub mod files;
pub mod index;
pub mod journal_v1;
pub mod journal_v2;
pub mod recovery;
pub mod validate;

pub use descriptor::PageDescriptor;
pub use extent::{Compression, Extent};
pub use files::{Datafile, Extents, FileKind, Journal, TierDir};
pub use journal_v2::JournalV2;
pub use recovery::{MetricTable, Registry, recover};

/// Alignment of extents, superblocks and journal transactions.
pub(crate) const BLOCK_SIZE: usize = 4096;
/// Pages one extent can hold: more would not fit the one block of its journal transaction.
pub(crate) const MAX_PAGES_PER_EXTENT: usize = 109;
/// Bytes of the largest extent payload, uncompressed.
pub(crate) const MAX_EXTENT_PAYLOAD: usize =
    MAX_PAGES_PER_EXTENT * crate::page::PageType::Gorilla32Counter.max_disk_len();
/// Files a tier can hold.
pub(crate) const MAX_DATAFILES: usize = 65536 * 4;

/// Rounds up to a multiple of [`BLOCK_SIZE`].
pub(crate) const fn block_ceil(bytes: u64) -> u64 {
    bytes.div_ceil(BLOCK_SIZE as u64) * BLOCK_SIZE as u64
}

/// Rounds down to a multiple of [`BLOCK_SIZE`].
pub(crate) const fn block_floor(bytes: u64) -> u64 {
    bytes / BLOCK_SIZE as u64 * BLOCK_SIZE as u64
}

// Little-endian fields at fixed offsets; callers have checked the length.
pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().expect("2 bytes"))
}
pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}
pub(crate) fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}
pub(crate) fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
    bytes[at..at + value.len()].copy_from_slice(value);
}
/// Stores after `bytes[from..to]` the checksum of that range.
pub(crate) fn put_crc(bytes: &mut [u8], from: usize, to: usize) {
    let crc = crc32fast::hash(&bytes[from..to]);
    put(bytes, to, &crc.to_le_bytes());
}
/// Whether the checksum stored after `bytes[from..to]` matches it.
pub(crate) fn crc_matches(bytes: &[u8], from: usize, to: usize) -> bool {
    u32_at(bytes, to) == crc32fast::hash(&bytes[from..to])
}
