// SPDX-License-Identifier: GPL-3.0-or-later
//! The journal v2: the index of one sealed datafile, searched in place.
//!
//! In file order: a header block, the extent list, the metric list (sorted by UUID), one page list per metric,
//! an optional list of samples per metric, and the checksum of the header as the last 4 bytes. Every list is
//! followed by its CRC32.
//!
//! [`JournalV2`] works on any byte slice, so the caller chooses between reading and mapping the file.

use std::ops::Deref;

use nd_base::Seconds;

use super::validate::entries_by_time;
use super::{BLOCK_SIZE, crc_matches, put, put_crc, u16_at, u32_at, u64_at};
use crate::Uuid;

const MAGIC: u32 = 0x0123_0317;
const REBUILD_MAGIC: u32 = 0x0023_0317;
const SKIP_MAGIC: u32 = 0x0223_0317;
const SAMPLES_MAGIC: u32 = 0x3253_4d53;
/// The C header struct on amd64, padding included. The file trailer checksums exactly this.
pub(crate) const HEADER_BYTES: usize = 72;
const SAMPLES_DESCRIPTOR_AT: usize = 2048;
const SAMPLES_DESCRIPTOR_BYTES: usize = 24;
pub(crate) const CRC_BYTES: usize = 4;
pub(crate) const EXTENT_BYTES: usize = 16;
pub(crate) const METRIC_BYTES: usize = 36;
pub(crate) const PAGE_HEADER_BYTES: usize = 28;
pub(crate) const PAGE_BYTES: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Rejected {
    #[error("the file is invalid")]
    Invalid,
    #[error("the file asks to be rebuilt")]
    Rebuild,
    #[error("the file asks to be skipped")]
    Skip,
    #[error("the file indexes no metrics")]
    NoMetrics,
}

/// The header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub(crate) start_time_ut: u64,
    pub(crate) end_time_ut: u64,
    pub extent_count: u32,
    pub(crate) extent_offset: u32,
    pub metric_count: u32,
    pub(crate) metric_offset: u32,
    pub page_count: u32,
    pub(crate) page_offset: u32,
    pub(crate) extent_trailer_offset: u32,
    pub(crate) metric_trailer_offset: u32,
    pub(crate) journal_v1_file_size: u32,
    pub(crate) journal_v2_file_size: u32,
}

impl Header {
    /// From the first [`HEADER_BYTES`] of a file. Only the magic number is checked.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Rejected> {
        match u32_at(bytes, 0) {
            REBUILD_MAGIC => return Err(Rejected::Rebuild),
            SKIP_MAGIC => return Err(Rejected::Skip),
            MAGIC => {}
            _ => return Err(Rejected::Invalid),
        }
        let field = |at| u32_at(bytes, at);
        Ok(Self {
            start_time_ut: u64_at(bytes, 8),
            end_time_ut: u64_at(bytes, 16),
            extent_count: field(24),
            extent_offset: field(28),
            metric_count: field(32),
            metric_offset: field(36),
            page_count: field(40),
            page_offset: field(44),
            extent_trailer_offset: field(48),
            metric_trailer_offset: field(52),
            journal_v1_file_size: field(56),
            journal_v2_file_size: field(60),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtentEntry {
    pub datafile_offset: u64,
    /// Without padding.
    pub(crate) datafile_size: u32,
    pub(crate) file_index: u16,
    /// Pages of the extent that are indexed.
    pub(crate) pages: u8,
}

/// A metric of the file. Times are seconds after `Header::start_time_ut`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetricEntry {
    pub uuid: Uuid,
    pub(crate) entries: u32,
    pub(crate) page_offset: u32,
    pub(crate) delta_start_s: u32,
    pub(crate) delta_end_s: u32,
    pub(crate) update_every_s: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageEntry {
    pub(crate) delta_start_s: u32,
    pub(crate) delta_end_s: u32,
    pub(crate) extent_index: u32,
    pub(crate) update_every_s: u32,
    /// Written as 0, like the type: the extent has both.
    pub(crate) page_length: u16,
    pub(crate) page_type: u8,
}

/// A page a query must read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageLocation {
    pub(crate) start_time_s: Seconds,
    pub end_time_s: Seconds,
    pub update_every_s: u32,
    pub extent_offset: u64,
    pub extent_size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SamplesDescriptor {
    pub(crate) count: u32,
    pub(crate) samples: u64,
    pub(crate) offset: u32,
}

/// The bytes of a journal v2 whose header, size and extent list have been verified.
#[derive(Clone, Debug)]
pub struct JournalV2<B> {
    data: B,
    header: Header,
}

impl<B: Deref<Target = [u8]>> JournalV2<B> {
    /// `journal_v1_size` is the size of the matching journal v1, or 0 when there is none. With
    /// `check_everything` the metric list and every page list are verified too (C: "dbengine enable journal
    /// integrity check"); without it, call [`Self::metric_list_is_intact`] before trusting the metric list.
    pub fn parse(data: B, journal_v1_size: u64, check_everything: bool) -> Result<Self, Rejected> {
        let bytes: &[u8] = &data;
        if bytes.len() < HEADER_BYTES {
            return Err(Rejected::Invalid);
        }
        let header = Header::decode(bytes)?;
        // C keeps the size of the journal v1 in 32 bits
        let journal_v1_size = journal_v1_size as u32;
        if header.journal_v2_file_size as usize != bytes.len()
            || (journal_v1_size != 0 && header.journal_v1_file_size != journal_v1_size)
            || u32_at(bytes, bytes.len() - CRC_BYTES) != crc32fast::hash(&bytes[..HEADER_BYTES])
            || !list_is_intact(
                bytes,
                header.extent_offset,
                header.extent_count,
                EXTENT_BYTES,
                header.extent_trailer_offset,
            )
        {
            return Err(Rejected::Invalid);
        }
        let journal = Self { data, header };
        if check_everything && !(journal.metric_list_is_intact() && journal.page_lists_are_intact())
        {
            return Err(Rejected::Invalid);
        }
        if journal.header.metric_count == 0 {
            return Err(Rejected::NoMetrics);
        }
        Ok(journal)
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    pub fn first_time_s(&self) -> Seconds {
        (self.header.start_time_ut / 1_000_000) as Seconds
    }

    pub fn last_time_s(&self) -> Seconds {
        (self.header.end_time_ut / 1_000_000) as Seconds
    }

    /// The bounds and checksum of the metric list. The accessors of metrics are empty when the bounds are bad.
    pub fn metric_list_is_intact(&self) -> bool {
        let h = &self.header;
        list_is_intact(
            &self.data,
            h.metric_offset,
            h.metric_count,
            METRIC_BYTES,
            h.metric_trailer_offset,
        )
    }

    fn page_lists_are_intact(&self) -> bool {
        self.metrics().all(|metric| {
            let at = metric.page_offset as usize;
            let Some(list) = self.data.get(at..) else {
                return false;
            };
            list.get(..PAGE_HEADER_BYTES)
                .and_then(page_list_len)
                .and_then(|len| list.get(PAGE_HEADER_BYTES..len.checked_add(PAGE_HEADER_BYTES)?))
                .is_some_and(page_list_is_intact)
        })
    }

    /// `count` items of `size` bytes at `offset`, or nothing when they are not inside the file.
    fn list(&self, offset: u32, count: u32, size: usize) -> &[u8] {
        let start = offset as usize;
        let length = (count as usize).saturating_mul(size);
        self.data
            .get(start..start.saturating_add(length))
            .unwrap_or(&[])
    }

    fn metric_list(&self) -> &[u8] {
        self.list(
            self.header.metric_offset,
            self.header.metric_count,
            METRIC_BYTES,
        )
    }

    /// The metrics, in UUID order.
    pub fn metrics(&self) -> impl ExactSizeIterator<Item = MetricEntry> + '_ {
        self.metric_list()
            .as_chunks::<METRIC_BYTES>()
            .0
            .iter()
            .map(|m| metric_entry(m))
    }

    pub(crate) fn metric(&self, uuid: &Uuid) -> Option<MetricEntry> {
        let list = self.metric_list();
        let (mut low, mut high) = (0, list.len() / METRIC_BYTES);
        while low < high {
            let middle = low + (high - low) / 2;
            let entry = &list[middle * METRIC_BYTES..(middle + 1) * METRIC_BYTES];
            match entry[..16].cmp(&uuid[..]) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(metric_entry(entry)),
            }
        }
        None
    }

    pub fn extent(&self, index: u32) -> Option<ExtentEntry> {
        let list = self.list(
            self.header.extent_offset,
            self.header.extent_count,
            EXTENT_BYTES,
        );
        let start = (index as usize).checked_mul(EXTENT_BYTES)?;
        let entry = list.get(start..start.checked_add(EXTENT_BYTES)?)?;
        Some(extent_entry(entry))
    }

    /// The page list of a metric, in start time order. `None` when it is not inside the file.
    pub fn pages<'a>(
        &'a self,
        metric: &MetricEntry,
    ) -> Option<impl ExactSizeIterator<Item = PageEntry> + use<'a, B>> {
        let at = metric.page_offset as usize;
        let header = self.data.get(at..at.checked_add(PAGE_HEADER_BYTES)?)?;
        let start = at + PAGE_HEADER_BYTES;
        let size = (u32_at(header, 8) as usize).checked_mul(PAGE_BYTES)?;
        let list = self.data.get(start..start.checked_add(size)?)?;
        Some(page_entries(list))
    }

    /// The pages of a metric that overlap `start_s..=end_s` (C: `get_page_list_from_journal_v2`).
    pub fn find_pages(&self, uuid: &Uuid, start_s: Seconds, end_s: Seconds) -> Vec<PageLocation> {
        let mut found = Vec::new();
        let Some(pages) = self.metric(uuid).and_then(|m| self.pages(&m)) else {
            return found;
        };
        let base = self.first_time_s();
        for page in pages {
            let first = base.wrapping_add(Seconds::from(page.delta_start_s));
            let last = base.wrapping_add(Seconds::from(page.delta_end_s));
            if last < start_s {
                continue;
            }
            if first > end_s {
                break;
            }
            let Some(extent) = self.extent(page.extent_index) else {
                break;
            };
            found.push(PageLocation {
                start_time_s: first,
                end_time_s: last,
                update_every_s: page.update_every_s,
                extent_offset: extent.datafile_offset,
                extent_size: extent.datafile_size,
            });
        }
        found
    }

    /// The samples descriptor, when the file has a valid one.
    pub(crate) fn samples_descriptor(&self) -> Option<SamplesDescriptor> {
        let bytes: &[u8] = &self.data;
        if bytes.len() < BLOCK_SIZE {
            return None;
        }
        let raw = &bytes[SAMPLES_DESCRIPTOR_AT..SAMPLES_DESCRIPTOR_AT + SAMPLES_DESCRIPTOR_BYTES];
        if u32_at(raw, 0) != SAMPLES_MAGIC
            || !crc_matches(raw, 0, SAMPLES_DESCRIPTOR_BYTES - CRC_BYTES)
        {
            return None;
        }
        let descriptor = SamplesDescriptor {
            count: u32_at(raw, 4),
            samples: u64_at(raw, 8),
            offset: u32_at(raw, 16),
        };
        // one entry per metric, after the metric list, ending where the file trailer starts
        let offset = descriptor.offset as usize;
        let metrics_end = self.header.metric_trailer_offset as usize;
        if descriptor.count != self.header.metric_count
            || !offset.is_multiple_of(4)
            || offset < metrics_end
            || offset - metrics_end < CRC_BYTES
            || offset > bytes.len()
            || bytes.len() - offset < 2 * CRC_BYTES
        {
            return None;
        }
        let size = bytes.len() - offset - 2 * CRC_BYTES;
        (size.is_multiple_of(4)
            && size / 4 == descriptor.count as usize
            && descriptor.samples <= (size as u64 / 4) * u64::from(u32::MAX))
        .then_some(descriptor)
    }

    /// The samples of every metric, in metric order, when the whole section is valid.
    pub fn samples(&self) -> Option<Vec<u32>> {
        let descriptor = self.samples_descriptor()?;
        let start = descriptor.offset as usize;
        let end = start + descriptor.count as usize * 4;
        if !crc_matches(&self.data, start, end) {
            return None;
        }
        let samples: Vec<u32> = self.data[start..end]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        (samples.iter().map(|&s| u64::from(s)).sum::<u64>() == descriptor.samples)
            .then_some(samples)
    }

    /// The samples of the file: from its descriptor, or else estimated from the metric list. The flag is
    /// true for an estimate.
    pub fn total_samples(&self) -> (u64, bool) {
        match self.samples_descriptor() {
            Some(d) => (d.samples, false),
            None => (
                self.metrics()
                    .map(|m| estimated_samples(&m))
                    .fold(0, u64::saturating_add),
                true,
            ),
        }
    }
}

/// The slots a metric's time range would hold, and never fewer than its pages.
pub(crate) fn estimated_samples(metric: &MetricEntry) -> u64 {
    let entries = u64::from(metric.entries);
    if metric.update_every_s == 0 || metric.delta_end_s < metric.delta_start_s {
        return entries;
    }
    entries_by_time(
        Seconds::from(metric.delta_start_s),
        Seconds::from(metric.delta_end_s),
        metric.update_every_s,
    )
    .max(entries)
}

/// The bytes after the header of a page list, checksum included. `None` when the header is damaged.
pub(crate) fn page_list_len(header: &[u8]) -> Option<usize> {
    let mut unsigned = [0; PAGE_HEADER_BYTES];
    unsigned.copy_from_slice(header);
    put(&mut unsigned, 0, &MAGIC.to_le_bytes());
    if u32_at(header, 0) != crc32fast::hash(&unsigned) {
        return None;
    }
    (u32_at(header, 8) as usize)
        .checked_mul(PAGE_BYTES)?
        .checked_add(CRC_BYTES)
}

/// Checks the entries of a page list, which its checksum follows.
pub(crate) fn page_list_is_intact(list: &[u8]) -> bool {
    list.len() >= CRC_BYTES && crc_matches(list, 0, list.len() - CRC_BYTES)
}

/// Decodes whole entries; what remains at the end is left out.
pub(crate) fn page_entries(list: &[u8]) -> impl ExactSizeIterator<Item = PageEntry> {
    list.as_chunks::<PAGE_BYTES>().0.iter().map(|p| PageEntry {
        delta_start_s: u32_at(p, 0),
        delta_end_s: u32_at(p, 4),
        extent_index: u32_at(p, 8),
        update_every_s: u32_at(p, 12),
        page_length: u16_at(p, 16),
        page_type: p[18],
    })
}

pub(crate) fn extent_entry(entry: &[u8]) -> ExtentEntry {
    ExtentEntry {
        datafile_offset: u64_at(entry, 0),
        datafile_size: u32_at(entry, 8),
        file_index: u16_at(entry, 12),
        pages: entry[14],
    }
}

pub(crate) fn metric_entry(bytes: &[u8]) -> MetricEntry {
    MetricEntry {
        uuid: bytes[..16].try_into().expect("16 bytes"),
        entries: u32_at(bytes, 16),
        page_offset: u32_at(bytes, 20),
        delta_start_s: u32_at(bytes, 24),
        delta_end_s: u32_at(bytes, 28),
        update_every_s: u32_at(bytes, 32),
    }
}

/// A list must be inside the file, be followed directly by its trailer and match it.
fn list_is_intact(bytes: &[u8], offset: u32, count: u32, size: usize, trailer: u32) -> bool {
    let (offset, count, trailer) = (offset as usize, count as usize, trailer as usize);
    offset <= bytes.len()
        && count <= (bytes.len() - offset) / size
        && trailer <= bytes.len()
        && bytes.len() - trailer >= CRC_BYTES
        && trailer == offset + count * size
        && crc_matches(bytes, offset, trailer)
}

/// What a journal v2 is written from. [`super::index::IndexBuilder`] makes it.
#[derive(Clone, Debug, Default)]
pub struct Index {
    pub(crate) extents: Vec<ExtentEntry>,
    /// Sorted by UUID, pages by start time.
    pub(crate) metrics: Vec<(Uuid, Vec<IndexedPage>)>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct IndexedPage {
    pub(crate) start_time_s: Seconds,
    pub(crate) end_time_s: Seconds,
    pub(crate) update_every_s: u32,
    pub(crate) extent_index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a journal v2 cannot exceed 4GiB")]
pub struct TooLarge;

/// A serialized journal v2.
#[derive(Clone, Debug)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    /// The stored samples, when the file has a samples section.
    pub(crate) samples: Option<u64>,
}

impl Index {
    pub fn extent_count(&self) -> usize {
        self.extents.len()
    }
    pub fn metric_count(&self) -> usize {
        self.metrics.len()
    }
    pub fn page_count(&self) -> usize {
        self.metrics.iter().map(|(_, pages)| pages.len()).sum()
    }

    /// The file for a journal v1 of `journal_v1_size` bytes.
    pub fn encode(&self, journal_v1_size: u64) -> Result<Encoded, TooLarge> {
        let pages = self.page_count();
        let metrics = self.metrics.len();
        let extent_offset = BLOCK_SIZE;
        let extent_trailer = extent_offset + self.extents.len() * EXTENT_BYTES;
        let metric_offset = extent_trailer + CRC_BYTES;
        let metric_trailer = metric_offset + metrics * METRIC_BYTES;
        let page_offset = metric_trailer + CRC_BYTES;
        // C reserves a header and a trailer per page but writes them per metric
        let mut total = page_offset + pages * (PAGE_BYTES + PAGE_HEADER_BYTES + CRC_BYTES);

        let samples: Vec<u64> = self
            .metrics
            .iter()
            .map(|(_, pages)| {
                pages
                    .iter()
                    .map(|p| entries_by_time(p.start_time_s, p.end_time_s, p.update_every_s))
                    .fold(0, u64::wrapping_add)
            })
            .collect();
        let samples_size = metrics * 4 + CRC_BYTES;
        let with_samples = samples.iter().all(|&s| s <= u64::from(u32::MAX))
            && (total + samples_size + CRC_BYTES) as u64 <= u64::from(u32::MAX);
        let samples_offset = total;
        if with_samples {
            total += samples_size;
        }
        let trailer = total;
        total += CRC_BYTES;
        if total as u64 > u64::from(u32::MAX) {
            return Err(TooLarge);
        }

        let first = self
            .metrics
            .iter()
            .filter_map(|(_, p)| p.first())
            .map(|p| p.start_time_s)
            .min()
            .unwrap_or(0);
        let last = self
            .metrics
            .iter()
            .flat_map(|(_, p)| p.iter())
            .map(|p| p.end_time_s)
            .fold(0, Seconds::max);
        let delta = |time: Seconds| time.wrapping_sub(first) as u32;

        let mut out = vec![0; total];
        let word = |out: &mut [u8], at: usize, value: u32| put(out, at, &value.to_le_bytes());

        for (i, extent) in self.extents.iter().enumerate() {
            let at = extent_offset + i * EXTENT_BYTES;
            put(&mut out, at, &extent.datafile_offset.to_le_bytes());
            word(&mut out, at + 8, extent.datafile_size);
            out[at + 14] = extent.pages;
        }
        put_crc(&mut out, extent_offset, extent_trailer);

        let mut list_at = page_offset;
        for (i, (uuid, pages)) in self.metrics.iter().enumerate() {
            let at = metric_offset + i * METRIC_BYTES;
            put(&mut out, at, uuid);
            word(&mut out, at + 16, pages.len() as u32);
            word(&mut out, at + 20, list_at as u32);
            let metric_first = pages.first().map_or(0, |p| p.start_time_s);
            let metric_last = pages.iter().map(|p| p.end_time_s).fold(0, Seconds::max);
            word(&mut out, at + 24, delta(metric_first));
            word(&mut out, at + 28, delta(metric_last));
            word(
                &mut out,
                at + 32,
                pages.last().map_or(0, |p| p.update_every_s),
            );

            // the checksum of the header is taken with the magic in its place
            word(&mut out, list_at, MAGIC);
            word(&mut out, list_at + 4, at as u32);
            word(&mut out, list_at + 8, pages.len() as u32);
            put(&mut out, list_at + 12, uuid);
            let crc = crc32fast::hash(&out[list_at..list_at + PAGE_HEADER_BYTES]);
            word(&mut out, list_at, crc);

            let entries = list_at + PAGE_HEADER_BYTES;
            for (j, page) in pages.iter().enumerate() {
                let at = entries + j * PAGE_BYTES;
                word(&mut out, at, delta(page.start_time_s));
                word(&mut out, at + 4, delta(page.end_time_s));
                word(&mut out, at + 8, page.extent_index);
                word(&mut out, at + 12, page.update_every_s);
            }
            let end = entries + pages.len() * PAGE_BYTES;
            put_crc(&mut out, entries, end);
            list_at = end + CRC_BYTES;
        }
        put_crc(&mut out, metric_offset, metric_trailer);

        let mut total_samples = 0u64;
        if with_samples {
            for (i, &s) in samples.iter().enumerate() {
                word(&mut out, samples_offset + i * 4, s as u32);
                total_samples += s;
            }
            put_crc(&mut out, samples_offset, samples_offset + metrics * 4);

            let at = SAMPLES_DESCRIPTOR_AT;
            word(&mut out, at, SAMPLES_MAGIC);
            word(&mut out, at + 4, metrics as u32);
            put(&mut out, at + 8, &total_samples.to_le_bytes());
            word(&mut out, at + 16, samples_offset as u32);
            put_crc(&mut out, at, at + SAMPLES_DESCRIPTOR_BYTES - CRC_BYTES);
        }

        word(&mut out, 0, MAGIC);
        put(
            &mut out,
            8,
            &(first as u64).wrapping_mul(1_000_000).to_le_bytes(),
        );
        put(
            &mut out,
            16,
            &(last as u64).wrapping_mul(1_000_000).to_le_bytes(),
        );
        for (at, value) in [
            (24, self.extents.len()),
            (28, extent_offset),
            (32, metrics),
            (36, metric_offset),
            (40, pages),
            (44, page_offset),
            (48, extent_trailer),
            (52, metric_trailer),
            (56, journal_v1_size as u32 as usize),
            (60, total),
        ] {
            word(&mut out, at, value as u32);
        }
        let crc = crc32fast::hash(&out[..HEADER_BYTES]);
        word(&mut out, trailer, crc);

        Ok(Encoded {
            bytes: out,
            samples: with_samples.then_some(total_samples),
        })
    }
}
