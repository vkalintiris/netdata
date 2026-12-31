// SPDX-License-Identifier: GPL-3.0-or-later
//! Extents of a datafile: up to 109 pages written together, compressed as one.
//!
//! `u32 payload_length, u8 compression, u8 pages`, the page descriptors, the payload, `u32 crc` of all before it.

use std::borrow::Cow;
use std::sync::{Mutex, MutexGuard, PoisonError};

use nd_base::Seconds;
use zstd::bulk::Compressor;

use super::descriptor::{DESCRIPTOR_BYTES, PageDescriptor};
use super::validate::{ValidPage, latest_acceptable_time_s, validate};
use super::{
    BLOCK_SIZE, MAX_EXTENT_PAYLOAD, MAX_PAGES_PER_EXTENT, block_ceil, crc_matches, put, put_crc,
    u32_at,
};
use crate::Uuid;
use crate::page::{Page, PageType, gorilla};

pub(crate) const HEADER_BYTES: usize = 6;
pub(crate) const TRAILER_BYTES: usize = 4;
const ZSTD_LEVEL: i32 = 3;

/// To set up its tables costs more than to compress an extent of short pages, and they take more than a megabyte. So there
/// are no more than were in use at the same time.
static COMPRESSORS: Mutex<Vec<Compressor<'static>>> = Mutex::new(Vec::new());

fn compressors() -> MutexGuard<'static, Vec<Compressor<'static>>> {
    COMPRESSORS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn zstd_compress(input: &[u8]) -> Option<Vec<u8>> {
    let last = compressors().pop();
    let mut compressor = match last {
        Some(compressor) => compressor,
        None => Compressor::new(ZSTD_LEVEL).ok()?,
    };
    let compressed = compressor.compress(input).ok();
    compressors().push(compressor);
    compressed
}

/// Frees what is kept to compress the next extent.
pub(crate) fn free_compressors() {
    let unused = std::mem::take(&mut *compressors());
    drop(unused);
}

/// The smallest and largest extent sizes a journal may name.
pub(crate) const MIN_EXTENT_SIZE: usize = HEADER_BYTES + DESCRIPTOR_BYTES + TRAILER_BYTES;
pub(crate) const MAX_EXTENT_SIZE: usize =
    HEADER_BYTES + DESCRIPTOR_BYTES * MAX_PAGES_PER_EXTENT + MAX_EXTENT_PAYLOAD + TRAILER_BYTES;

/// Whether a stored extent size is possible.
pub(crate) fn valid_extent_size(size: u64) -> bool {
    size >= MIN_EXTENT_SIZE as u64 && size <= MAX_EXTENT_SIZE as u64
}

/// How an extent payload is compressed. The numbers are stored on disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Compression {
    None = 0,
    /// The raw LZ4 block format.
    Lz4 = 1,
    /// A standard zstd frame. What the C daemon writes.
    #[default]
    Zstd = 2,
}

impl Compression {
    pub(crate) const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::None),
            1 => Some(Self::Lz4),
            2 => Some(Self::Zstd),
            _ => None,
        }
    }

    /// The compressed form, only when it is smaller than the input.
    fn compress(self, input: &[u8]) -> Option<Vec<u8>> {
        let output = match self {
            Self::None => return None,
            Self::Lz4 => lz4_flex::block::compress(input),
            Self::Zstd => zstd_compress(input)?,
        };
        (!output.is_empty() && output.len() < input.len()).then_some(output)
    }

    /// Fills `output` from the start and returns the bytes written; 0 on failure.
    fn decompress(self, input: &[u8], output: &mut [u8]) -> usize {
        match self {
            Self::None => 0,
            Self::Lz4 => lz4_flex::block::decompress_into(input, output).unwrap_or(0),
            Self::Zstd => zstd::bulk::decompress_to_buffer(input, output).unwrap_or(0),
        }
    }
}

/// A page to be stored.
#[derive(Clone, Copy, Debug)]
pub struct StoredPage<'a> {
    pub uuid: Uuid,
    /// Times of the first and last sample, on whole seconds.
    pub start_time_ut: u64,
    pub end_time_ut: u64,
    pub update_every_s: u32,
    pub page: &'a Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    #[error("an extent holds 1 to 109 pages, not {0}")]
    PageCount(usize),
    #[error("page {0} has no samples")]
    EmptyPage(usize),
    #[error("page {0} is longer than an extent allows")]
    PageTooLong(usize),
}

/// A serialized extent.
#[derive(Clone, Debug)]
pub struct Extent {
    bytes: Vec<u8>,
    descriptors: Vec<PageDescriptor>,
}

impl Extent {
    pub fn build(pages: &[StoredPage<'_>], compression: Compression) -> Result<Self, BuildError> {
        if pages.is_empty() || pages.len() > MAX_PAGES_PER_EXTENT {
            return Err(BuildError::PageCount(pages.len()));
        }
        let mut descriptors = Vec::with_capacity(pages.len());
        let mut payload_length = 0;
        for (i, stored) in pages.iter().enumerate() {
            let length = stored.page.disk_len();
            if length == 0 {
                return Err(BuildError::EmptyPage(i));
            }
            let kind = stored.page.kind();
            if length > kind.max_disk_len() {
                return Err(BuildError::PageTooLong(i));
            }
            payload_length += length;
            let entries = u32::from(stored.page.used());
            let tail = match kind {
                _ if kind.is_counter() => {
                    PageDescriptor::counted_tail(entries, stored.update_every_s)
                }
                PageType::Gorilla32 => PageDescriptor::counted_tail(
                    entries,
                    (stored.end_time_ut.wrapping_sub(stored.start_time_ut) / 1_000_000) as u32,
                ),
                _ => stored.end_time_ut,
            };
            descriptors.push(PageDescriptor {
                page_type: kind as u8,
                uuid: stored.uuid,
                page_length: length as u32,
                start_time_ut: stored.start_time_ut,
                tail,
            });
        }

        let mut payload = vec![0; payload_length];
        let mut at = 0;
        for stored in pages {
            let length = stored.page.disk_len();
            stored.page.write_to(&mut payload[at..at + length]);
            at += length;
        }

        Ok(Self::assemble(descriptors, payload, compression))
    }

    fn assemble(
        descriptors: Vec<PageDescriptor>,
        payload: Vec<u8>,
        compression: Compression,
    ) -> Self {
        let (stored, compression) = match compression.compress(&payload) {
            Some(compressed) => (compressed, compression),
            None => (payload, Compression::None),
        };
        let start = HEADER_BYTES + DESCRIPTOR_BYTES * descriptors.len();
        let mut bytes = vec![0; start + stored.len() + TRAILER_BYTES];
        put(&mut bytes, 0, &(stored.len() as u32).to_le_bytes());
        bytes[4] = compression as u8;
        bytes[5] = descriptors.len() as u8;
        for (i, descriptor) in descriptors.iter().enumerate() {
            descriptor.encode(&mut bytes[HEADER_BYTES + i * DESCRIPTOR_BYTES..]);
        }
        put(&mut bytes, start, &stored);
        let end = bytes.len() - TRAILER_BYTES;
        put_crc(&mut bytes, 0, end);
        Self { bytes, descriptors }
    }

    /// The extent as journals record it, without the padding to a block.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The disk space and file position it takes.
    pub fn padded_len(&self) -> u64 {
        block_ceil(self.bytes.len() as u64)
    }

    pub fn descriptors(&self) -> &[PageDescriptor] {
        &self.descriptors
    }
}

impl AsRef<[u8]> for Extent {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExtentError {
    #[error("an extent cannot be {0} bytes")]
    Size(usize),
    #[error("CRC32 check failed")]
    Checksum,
    #[error("invalid header")]
    Header,
}

/// An extent read back, verified and uncompressed.
#[derive(Debug)]
pub struct DecodedExtent<'a> {
    descriptors: Vec<PageDescriptor>,
    compression: Compression,
    payload: Cow<'a, [u8]>,
    /// The payload could not be uncompressed: every page of the extent is invalid.
    damaged: bool,
}

/// A page of an extent. `page` is `None` when the stored page cannot be used; queries then see it as empty.
#[derive(Debug)]
pub struct LoadedPage {
    pub valid: Option<ValidPage>,
    pub page: Option<Page>,
}

impl<'a> DecodedExtent<'a> {
    /// Verifies and uncompresses an extent of exactly the size its journal names.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, ExtentError> {
        if !valid_extent_size(bytes.len() as u64) {
            return Err(ExtentError::Size(bytes.len()));
        }
        let end = bytes.len() - TRAILER_BYTES;
        if !crc_matches(bytes, 0, end) {
            return Err(ExtentError::Checksum);
        }
        let payload_length = u32_at(bytes, 0) as usize;
        let count = usize::from(bytes[5]);
        let start = HEADER_BYTES + DESCRIPTOR_BYTES * count;
        let compression = Compression::from_u8(bytes[4]).ok_or(ExtentError::Header)?;
        if count == 0
            || count > MAX_PAGES_PER_EXTENT
            || start > end
            || payload_length != end - start
        {
            return Err(ExtentError::Header);
        }
        let descriptors: Vec<_> = bytes[HEADER_BYTES..start]
            .as_chunks::<DESCRIPTOR_BYTES>()
            .0
            .iter()
            .map(|d| PageDescriptor::decode(d))
            .collect();
        let stored = &bytes[start..end];

        let (payload, damaged) = match compression {
            Compression::None => (Cow::Borrowed(stored), false),
            _ => match uncompressed_length(&descriptors) {
                Some(length) => {
                    let mut payload = vec![0; length];
                    let written = compression.decompress(stored, &mut payload);
                    // a short stream would leave zeros that read as samples
                    (Cow::Owned(payload), written != length)
                }
                None => (Cow::Owned(Vec::new()), true),
            },
        };
        Ok(Self {
            descriptors,
            compression,
            payload,
            damaged,
        })
    }

    /// The same extent without the bytes it was decoded from.
    pub(crate) fn into_owned(self) -> DecodedExtent<'static> {
        DecodedExtent {
            descriptors: self.descriptors,
            compression: self.compression,
            payload: Cow::Owned(self.payload.into_owned()),
            damaged: self.damaged,
        }
    }

    /// Bytes of memory it holds.
    pub(crate) fn memory_len(&self) -> usize {
        self.payload.len() + self.descriptors.len() * size_of::<PageDescriptor>()
    }

    pub fn descriptors(&self) -> &[PageDescriptor] {
        &self.descriptors
    }

    pub fn compression(&self) -> Compression {
        self.compression
    }

    /// The payload of a verified extent could not be uncompressed, so none of its pages loads. C logs this.
    pub fn is_damaged(&self) -> bool {
        self.damaged
    }

    /// Page `index`. `None` for an index past the end and for the entries C skips: no length or no start time.
    /// `known_update_every_s` is as in [`validate`]; `now_s` is the current time.
    pub fn load_page(
        &self,
        index: usize,
        known_update_every_s: u32,
        now_s: Seconds,
    ) -> Option<LoadedPage> {
        let descriptor = self.descriptors.get(index)?;
        let length = descriptor.page_length as usize;
        if length == 0 || descriptor.start_time_ut / 1_000_000 == 0 {
            return None;
        }
        // C adds the lengths in 32 bits, where the sum can come round to the bytes of another page
        let before = self.descriptors.iter().take(index);
        let offset: u64 = before.map(|d| u64::from(d.page_length)).sum();

        let latest = latest_acceptable_time_s(now_s);
        let valid = validate(descriptor, known_update_every_s, latest).filter(|_| !self.damaged);
        let page = valid.and_then(|_| {
            let offset = usize::try_from(offset).ok()?;
            let bytes = self.payload.get(offset..offset.checked_add(length)?)?;
            Page::from_disk(PageType::from_u8(descriptor.page_type)?, bytes)
        });
        Some(LoadedPage { valid, page })
    }
}

/// The size of a compressed payload is not stored: it is the sum of the page lengths, within C's limits.
fn uncompressed_length(descriptors: &[PageDescriptor]) -> Option<usize> {
    let mut total = 0usize;
    for d in descriptors {
        let length = d.page_length as usize;
        let kind = PageType::from_u8(d.page_type)?;
        let payload = length.checked_sub(kind.header_len())?;
        if length > BLOCK_SIZE
            && !(kind.is_gorilla() && payload.is_multiple_of(gorilla::BUFFER_BYTES))
        {
            return None;
        }
        total = total.checked_add(length)?;
    }
    (total <= MAX_EXTENT_PAYLOAD).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sum of page lengths that leaves 32 bits must not come round to the bytes of another page.
    #[test]
    fn a_page_behind_the_end_of_the_payload_is_not_loaded() {
        let descriptor = |page_length| PageDescriptor {
            page_type: PageType::Array32 as u8,
            uuid: [1; 16],
            page_length,
            start_time_ut: 100_000_000,
            tail: 100_000_000,
        };
        let descriptors = vec![descriptor(u32::MAX - 3), descriptor(8), descriptor(4)];
        let extent = Extent::assemble(descriptors, vec![7; 12], Compression::None);
        let decoded = DecodedExtent::decode(extent.bytes()).unwrap();
        let loaded = decoded.load_page(2, 1, 1000).unwrap();
        assert!(loaded.valid.is_some());
        assert!(loaded.page.is_none());
    }
}
