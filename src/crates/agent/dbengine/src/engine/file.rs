// SPDX-License-Identifier: GPL-3.0-or-later
//! A datafile of the running engine: where the pages of a metric are, and reading them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use nd_base::Seconds;

use super::cache::{Cache, Key, SharedExtent, Value};
use super::error::{ReadCause, ReadError};
use super::live::PageData;
use super::sync::{lock, read, write};
use super::tier::Counters;
use crate::Uuid;
use crate::format::extent::{DecodedExtent, ExtentError};
use crate::format::index::{IndexBuilder, IndexPage};
use crate::format::journal_v2::{self as v2, Header, MetricEntry};
use crate::format::{BLOCK_SIZE, Extents, FileKind, TierDir};
use crate::system::SharedFile;

/// The blocks of journals v2 that a thread keeps at hand. A query searches the same few blocks for each of its
/// metrics: through the cache they would all wait for one lock and one reference count. At most 256 KiB a thread; the
/// number of a datafile in this process is never used again, so a block cannot be taken for one of another file.
const AT_HAND: usize = 64;

struct Block {
    file: u64,
    number: u32,
    bytes: Arc<[u8]>,
}

thread_local! {
    static BLOCKS: RefCell<[Option<Block>; AT_HAND]> = const { RefCell::new([const { None }; AT_HAND]) };
}

/// Where a page is. The files that are rotated away while someone holds this stay readable.
#[derive(Clone, Debug)]
pub enum Place {
    Memory(PageData),
    Disk {
        file: Arc<DataFile>,
        offset: u64,
        size: u32,
    },
}

/// Where a search takes the blocks of journals v2 from.
#[derive(Clone, Copy)]
pub struct Blocks<'a> {
    pub(crate) cache: &'a Cache,
    /// Without it, what is not in memory fails the search: its caller does not want to wait for a file.
    pub(crate) read: bool,
}

/// A page of a metric, found but maybe not read.
#[derive(Clone, Debug)]
pub struct PageRef {
    pub(crate) start: Seconds,
    pub end: Seconds,
    pub(crate) update_every: u32,
    /// The later a page was closed, the higher: the number of its file and its place there, or its number among those in
    /// memory.
    pub(crate) written: (u32, u64),
    pub(crate) place: Place,
}

impl PageRef {
    /// The pages of a metric in memory are numbered in the order in which they were closed.
    pub fn in_memory(data: PageData, number: u64) -> Self {
        Self {
            start: data.start,
            end: data.end,
            update_every: data.update_every,
            written: (u32::MAX, number),
            place: Place::Memory(data),
        }
    }

    /// Of a page in memory.
    pub fn data(&self) -> Option<&PageData> {
        match &self.place {
            Place::Memory(data) => Some(data),
            Place::Disk { .. } => None,
        }
    }

    /// The number of the datafile, and where the extent is in it.
    pub fn file(&self) -> Option<(u32, u64)> {
        match &self.place {
            Place::Memory(_) => None,
            Place::Disk { file, offset, .. } => Some((file.fileno, *offset)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct OpenPage {
    end: Seconds,
    update_every: u32,
    size: u32,
    offset: u64,
}

/// Which pages a datafile has.
#[derive(Debug)]
enum Index {
    /// Everything in memory: the file is being written, or could not be indexed.
    Open(BTreeMap<(Uuid, Seconds), OpenPage>),
    /// The journal v2 on disk.
    Sealed,
}

#[derive(Debug)]
struct Pages {
    index: Index,
    first: Seconds,
    last: Seconds,
    samples: u64,
    /// The bytes of the journal v2.
    index_bytes: u64,
}

/// The journal v2, open for reading.
#[derive(Debug)]
struct IndexFile {
    file: SharedFile,
    header: Header,
}

#[derive(Debug)]
pub struct DataFile {
    /// Unique in this process.
    id: u64,
    pub(crate) fileno: u32,
    tier: usize,
    dir: TierDir,
    /// Those of the tier.
    counters: Arc<Counters>,
    data: Mutex<Option<Arc<Extents>>>,
    index_file: Mutex<Option<Arc<IndexFile>>>,
    pages: RwLock<Pages>,
    /// The bytes of the datafile.
    pub(crate) data_bytes: AtomicU64,
    /// The bytes of its journal v1.
    pub(crate) journal_bytes: AtomicU64,
    /// Bytes of a journal v2 that cannot be used and could not be set aside.
    pub(crate) rejected_index_bytes: u64,
    /// False when an index is in the way, or when the pages that are known are not all.
    pub(crate) may_index: bool,
    /// Rotation has removed it.
    retired: AtomicBool,
}

/// What a file is made of.
pub struct FileParts {
    pub(crate) fileno: u32,
    pub(crate) data_bytes: u64,
    pub(crate) journal_bytes: u64,
    pub(crate) rejected_index_bytes: u64,
    pub(crate) may_index: bool,
    /// Size, first and last time of the journal v2.
    pub(crate) sealed: Option<(u64, Seconds, Seconds)>,
    pub(crate) open_pages: Vec<IndexPage>,
    pub(crate) samples: u64,
}

impl DataFile {
    pub fn new(dir: &TierDir, tier: usize, counters: &Arc<Counters>, parts: FileParts) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let (index, (index_bytes, first, last)) = match parts.sealed {
            Some(sealed) => (Index::Sealed, sealed),
            None => (Index::Open(BTreeMap::new()), (0, 0, 0)),
        };
        let file = Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            fileno: parts.fileno,
            tier,
            dir: dir.clone(),
            counters: Arc::clone(counters),
            data: Mutex::default(),
            index_file: Mutex::default(),
            pages: RwLock::new(Pages {
                index,
                first,
                last,
                samples: 0,
                index_bytes,
            }),
            data_bytes: AtomicU64::new(parts.data_bytes),
            journal_bytes: AtomicU64::new(parts.journal_bytes),
            rejected_index_bytes: parts.rejected_index_bytes,
            may_index: parts.may_index,
            retired: AtomicBool::new(false),
        };
        file.add(&parts.open_pages, parts.samples);
        file
    }

    /// Publishes pages that were just written.
    pub fn add(&self, new: &[IndexPage], samples: u64) {
        let mut pages = write(&self.pages);
        pages.samples += samples;
        for page in new {
            if pages.first == 0 || page.start_time_s < pages.first {
                pages.first = page.start_time_s;
            }
            pages.last = pages.last.max(page.end_time_s);
            let Index::Open(open) = &mut pages.index else {
                continue;
            };
            let new = OpenPage {
                end: page.end_time_s,
                update_every: page.update_every_s,
                size: page.extent_size,
                offset: page.extent_offset,
            };
            let place = open.entry((page.uuid, page.start_time_s)).or_insert(new);
            if place.end < new.end {
                *place = new;
            }
        }
    }

    /// Whether one of these metrics has a page with this start. Only of a file that is not indexed yet.
    pub fn has_any(&self, mut starts: impl Iterator<Item = (Uuid, Seconds)>) -> bool {
        match &read(&self.pages).index {
            Index::Open(open) => starts.any(|page| open.contains_key(&page)),
            Index::Sealed => false,
        }
    }

    pub fn key(&self, uuid: Uuid, start: Seconds) -> Key {
        self.key_maker()(uuid, start)
    }

    /// Makes the keys of pages without the file.
    pub fn key_maker(&self) -> impl Fn(Uuid, Seconds) -> Key + use<> {
        let file = self.id;
        move |uuid, start| Key::Page { file, uuid, start }
    }

    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }

    pub fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    pub fn is_sealed(&self) -> bool {
        matches!(read(&self.pages).index, Index::Sealed)
    }

    /// The journal v2 on disk takes the place of the index in memory.
    pub fn seal(&self, index_bytes: u64, samples: Option<u64>) {
        let mut pages = write(&self.pages);
        pages.index = Index::Sealed;
        pages.index_bytes = index_bytes;
        if let Some(samples) = samples {
            pages.samples = samples;
        }
    }

    pub fn first_time(&self) -> Option<Seconds> {
        Some(read(&self.pages).first).filter(|&time| time > 0)
    }

    pub fn last_time(&self) -> Seconds {
        read(&self.pages).last
    }

    pub fn samples(&self) -> u64 {
        read(&self.pages).samples
    }

    pub fn disk_bytes(&self) -> u64 {
        self.data_bytes.load(Ordering::Relaxed)
            + self.journal_bytes.load(Ordering::Relaxed)
            + self.rejected_index_bytes
            + read(&self.pages).index_bytes
    }

    /// The pages in memory of the metrics that `keep` wants, for the journal v2.
    pub fn index_builder(&self, mut keep: impl FnMut(&Uuid) -> bool) -> IndexBuilder {
        let mut builder = IndexBuilder::new();
        if let Index::Open(open) = &read(&self.pages).index {
            let mut last: Option<(Uuid, bool)> = None;
            for (&(uuid, start), page) in open {
                let kept = match last {
                    Some((same, kept)) if same == uuid => kept,
                    _ => keep(&uuid),
                };
                last = Some((uuid, kept));
                if kept {
                    builder.add(IndexPage {
                        uuid,
                        start_time_s: start,
                        end_time_s: page.end,
                        update_every_s: page.update_every,
                        extent_offset: page.offset,
                        extent_size: page.size,
                    });
                }
            }
        }
        builder
    }

    /// Every metric of the file in UUID order, with the start of its first page.
    pub fn metrics(&self) -> Result<Vec<(Uuid, Seconds)>, ReadError> {
        if let Index::Open(open) = &read(&self.pages).index {
            let mut metrics: Vec<_> = open.keys().copied().collect();
            metrics.dedup_by_key(|(uuid, _)| *uuid);
            return Ok(metrics);
        }
        let index = self.index_file()?;
        let header = &index.header;
        let mut list = vec![0; header.metric_count as usize * v2::METRIC_BYTES];
        read_exact(&index.file, &mut list, header.metric_offset.into())
            .map_err(|e| self.not_read(&e))?;
        let base = index.first_time();
        Ok(list
            .as_chunks::<{ v2::METRIC_BYTES }>()
            .0
            .iter()
            .map(|entry| {
                let metric = v2::metric_entry(entry);
                (metric.uuid, base + Seconds::from(metric.delta_start_s))
            })
            .collect())
    }

    /// Adds the pages of a metric that overlap `first..=last`.
    pub fn find_pages(
        self: &Arc<Self>,
        from: Blocks<'_>,
        uuid: &Uuid,
        first: Seconds,
        last: Seconds,
        out: &mut Vec<PageRef>,
    ) -> Result<(), ReadError> {
        let found = |start, end, update_every, offset, size| PageRef {
            start,
            end,
            update_every,
            written: (self.fileno, offset),
            place: Place::Disk {
                file: Arc::clone(self),
                offset,
                size,
            },
        };
        {
            let pages = read(&self.pages);
            if pages.last < first || pages.first > last {
                return Ok(());
            }
            if let Index::Open(open) = &pages.index {
                let of_metric = open.range((*uuid, Seconds::MIN)..=(*uuid, last));
                out.extend(
                    of_metric
                        .filter(|(_, page)| page.end >= first)
                        .map(|(&(_, start), p)| {
                            found(start, p.end, p.update_every, p.offset, p.size)
                        }),
                );
                return Ok(());
            }
        }

        let index = match from.read {
            true => self.index_file()?,
            false => self
                .open_index_file()
                .ok_or_else(|| self.error(ReadCause::NotCached))?,
        };
        let Some(metric) = self.find_metric(from, &index, uuid)? else {
            return Ok(());
        };
        let base = index.first_time();
        let time = |delta: u32| base + Seconds::from(delta);
        if time(metric.delta_end_s) < first || time(metric.delta_start_s) > last {
            return Ok(());
        }
        let list = self.page_list(from, &index, &metric)?;
        for page in v2::page_entries(&list) {
            let (start, end) = (time(page.delta_start_s), time(page.delta_end_s));
            if end < first || start > last {
                continue;
            }
            if page.extent_index >= index.header.extent_count {
                return Err(self.error(ReadCause::Descriptor));
            }
            let at =
                index.header.extent_offset as usize + page.extent_index as usize * v2::EXTENT_BYTES;
            let mut entry = [0; v2::EXTENT_BYTES];
            self.read_index(from, &index, at, &mut entry)?;
            let extent = v2::extent_entry(&entry);
            out.push(found(
                start,
                end,
                page.update_every_s,
                extent.datafile_offset,
                extent.datafile_size,
            ));
        }
        Ok(())
    }

    /// The list is sorted by UUID, and UUIDs are uniform: a guess from the value lands close. Bisection every other
    /// step keeps the search short for any file.
    fn find_metric(
        &self,
        from: Blocks<'_>,
        index: &IndexFile,
        uuid: &Uuid,
    ) -> Result<Option<MetricEntry>, ReadError> {
        let position = |uuid: &Uuid| {
            let (high, _) = uuid.split_first_chunk::<8>().unwrap_or((&[0; 8], &[]));
            u128::from(u64::from_be_bytes(*high))
        };
        let wanted = position(uuid);
        let (mut low, mut high) = (0, index.header.metric_count as usize);
        // of the metrics before `low` and at `high`
        let (mut low_value, mut high_value) = (0, u128::from(u64::MAX));
        let mut guess = true;
        while low < high {
            let size = high - low;
            let middle = if guess && high_value > low_value {
                let part = wanted.saturating_sub(low_value) * size as u128;
                low + ((part / (high_value - low_value)) as usize).min(size - 1)
            } else {
                low + size / 2
            };
            guess = !guess;
            let mut entry = [0; v2::METRIC_BYTES];
            let at = index.header.metric_offset as usize + middle * v2::METRIC_BYTES;
            self.read_index(from, index, at, &mut entry)?;
            let metric = v2::metric_entry(&entry);
            match metric.uuid.cmp(uuid) {
                std::cmp::Ordering::Equal => return Ok(Some(metric)),
                std::cmp::Ordering::Less => (low, low_value) = (middle + 1, position(&metric.uuid)),
                std::cmp::Ordering::Greater => {
                    (high, high_value) = (middle, position(&metric.uuid));
                }
            }
        }
        Ok(None)
    }

    /// The verified page list of a metric.
    fn page_list(
        &self,
        from: Blocks<'_>,
        index: &IndexFile,
        metric: &MetricEntry,
    ) -> Result<Vec<u8>, ReadError> {
        let at = metric.page_offset as usize;
        let mut header = [0; v2::PAGE_HEADER_BYTES];
        self.read_index(from, index, at, &mut header)?;
        let start = at + v2::PAGE_HEADER_BYTES;
        let length = v2::page_list_len(&header)
            .filter(|&length| length <= index.header.journal_v2_file_size as usize)
            .ok_or_else(|| self.error(ReadCause::Checksum))?;
        let mut list = vec![0; length];
        self.read_index(from, index, start, &mut list)?;
        if !v2::page_list_is_intact(&list) {
            return Err(self.error(ReadCause::Checksum));
        }
        list.truncate(length - v2::CRC_BYTES);
        Ok(list)
    }

    /// Reads from the journal v2, through the blocks at hand and the cache.
    fn read_index(
        &self,
        from: Blocks<'_>,
        index: &IndexFile,
        at: usize,
        out: &mut [u8],
    ) -> Result<(), ReadError> {
        let (mut at, mut out) = (at, out);
        while !out.is_empty() {
            let number = (at / BLOCK_SIZE) as u32;
            let length = self.with_block(from, index, number, |block| {
                // an offset past the end can only come from a damaged file
                let part = block
                    .get(at % BLOCK_SIZE..)
                    .filter(|part| !part.is_empty())?;
                let length = part.len().min(out.len());
                out.get_mut(..length)?.copy_from_slice(part.get(..length)?);
                Some(length)
            })?;
            let length = length.ok_or_else(|| self.error(ReadCause::Descriptor))?;
            out = out.get_mut(length..).unwrap_or_default();
            at += length;
        }
        Ok(())
    }

    /// Gives a block of the journal v2 to `look`: one at hand, else from the cache or the disk.
    fn with_block<R>(
        &self,
        from: Blocks<'_>,
        index: &IndexFile,
        number: u32,
        look: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, ReadError> {
        BLOCKS.with_borrow_mut(|blocks| {
            // files follow each other in their numbers, and so do blocks
            let at = (self.id as usize)
                .wrapping_mul(7)
                .wrapping_add(number as usize);
            let Some(place) = blocks.get_mut(at % AT_HAND) else {
                return Err(self.error(ReadCause::Descriptor));
            };
            match place {
                Some(block) if block.file == self.id && block.number == number => {
                    Ok(look(&block.bytes))
                }
                _ => {
                    let bytes = self.index_block(from, index, number)?;
                    let block = place.insert(Block {
                        file: self.id,
                        number,
                        bytes,
                    });
                    Ok(look(&block.bytes))
                }
            }
        })
    }

    fn index_block(
        &self,
        from: Blocks<'_>,
        index: &IndexFile,
        number: u32,
    ) -> Result<Arc<[u8]>, ReadError> {
        let key = Key::Index {
            file: self.id,
            block: number,
        };
        let cache = from.cache;
        let cached = match from.read {
            true => cache.get(&key),
            false => cache.find(&key),
        };
        if let Some(Value::Index(block)) = cached {
            return Ok(block);
        }
        if !from.read {
            return Err(self.error(ReadCause::NotCached));
        }
        let mut block = vec![0; BLOCK_SIZE];
        let offset = u64::from(number) * BLOCK_SIZE as u64;
        let length = read_up_to(&index.file, &mut block, offset).map_err(|e| self.not_read(&e))?;
        block.truncate(length);
        let block: Arc<[u8]> = block.into();
        cache.insert(key, Value::Index(Arc::clone(&block)));
        Ok(block)
    }

    /// Opens what is not open, so that a query which has found pages here can read them after rotation. What cannot be opened
    /// is an error of that query.
    pub fn keep_readable(&self) {
        let _ = self.data();
        if self.is_sealed() {
            let _ = self.index_file();
        }
    }

    /// The journal v2 for whoever does not want to wait. None when it is not open, or another thread is opening it now.
    fn open_index_file(&self) -> Option<Arc<IndexFile>> {
        self.index_file.try_lock().ok()?.clone()
    }

    fn index_file(&self) -> Result<Arc<IndexFile>, ReadError> {
        let mut place = lock(&self.index_file);
        if let Some(index) = &*place {
            return Ok(Arc::clone(index));
        }
        let path = self.dir.file(FileKind::JournalV2, self.fileno);
        // through the cache of the system: what is read is no whole blocks
        let file = SharedFile::open(OpenOptions::new().read(true), &path, false)
            .map_err(|e| self.not_opened(&e))?;
        let check = || -> io::Result<Option<IndexFile>> {
            let mut header = [0; v2::HEADER_BYTES];
            read_exact(&file, &mut header, 0)?;
            let size = file.file().metadata()?.len();
            Ok(Header::decode(&header)
                .ok()
                .filter(|header| {
                    // recovery has checked the lists; this is against a file that changed since
                    let end = |offset: u32, count: u32, bytes: usize| {
                        u64::from(offset) + u64::from(count) * bytes as u64
                    };
                    u64::from(header.journal_v2_file_size) == size
                        && end(header.metric_offset, header.metric_count, v2::METRIC_BYTES) <= size
                        && end(header.extent_offset, header.extent_count, v2::EXTENT_BYTES) <= size
                })
                .map(|header| IndexFile { file, header }))
        };
        let index = check()
            .map_err(|e| self.not_read(&e))?
            .map(Arc::new)
            .ok_or_else(|| self.error(ReadCause::Descriptor))?;
        *place = Some(Arc::clone(&index));
        Ok(index)
    }

    fn data(&self) -> Result<Arc<Extents>, ReadError> {
        let mut place = lock(&self.data);
        if let Some(data) = &*place {
            return Ok(Arc::clone(data));
        }
        let data = Extents::open(&self.dir, self.fileno).map_err(|e| self.not_opened(&e))?;
        let data = Arc::new(data);
        *place = Some(Arc::clone(&data));
        Ok(data)
    }

    /// The extent, if it is in the cache.
    pub fn cached_extent(&self, cache: &Cache, offset: u64) -> Option<SharedExtent> {
        let file = self.id;
        match cache.find(&Key::Extent { file, offset })? {
            Value::Extent(extent) => Some(extent),
            _ => None,
        }
    }

    /// Reads an extent, from the cache if it is there.
    pub fn extent(
        &self,
        cache: &Cache,
        offset: u64,
        size: u32,
    ) -> Result<Arc<DecodedExtent<'static>>, ReadError> {
        let key = Key::Extent {
            file: self.id,
            offset,
        };
        let wrong = |cause| self.error(cause).at(self.fileno, Some(offset));
        cache.extent(key, || {
            let bytes = self
                .data()?
                .read(offset, size)
                .map_err(|e| self.not_read(&e).at(self.fileno, Some(offset)))?;
            let counters = &self.counters;
            counters.extents_read.fetch_add(1, Ordering::Relaxed);
            counters
                .bytes_read
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            let extent = DecodedExtent::decode(&bytes).map_err(|e| {
                wrong(match e {
                    ExtentError::Checksum => {
                        self.count(&counters.read_errors);
                        ReadCause::Checksum
                    }
                    ExtentError::Size(_) | ExtentError::Header => ReadCause::Extent,
                })
            })?;
            if extent.is_damaged() {
                return Err(wrong(ReadCause::Decompression));
            }
            Ok(extent.into_owned())
        })
    }

    fn error(&self, cause: ReadCause) -> ReadError {
        // the files of a rotated pair are gone: that is no damage
        let cause = if self.is_retired() {
            ReadCause::Expired
        } else {
            cause
        };
        ReadError::new(cause, self.tier).at(self.fileno, None)
    }

    /// That the files of a rotated pair are gone is no failure.
    fn count(&self, failures: &AtomicU64) {
        if !self.is_retired() {
            failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn not_opened(&self, error: &io::Error) -> ReadError {
        self.count(&self.counters.open_errors);
        self.io(error)
    }

    fn not_read(&self, error: &io::Error) -> ReadError {
        self.count(&self.counters.read_errors);
        self.io(error)
    }

    fn io(&self, error: &io::Error) -> ReadError {
        if self.is_retired() {
            return self.error(ReadCause::Expired);
        }
        ReadError::io(error, self.tier).at(self.fileno, None)
    }
}

impl IndexFile {
    fn first_time(&self) -> Seconds {
        (self.header.start_time_ut / 1_000_000) as Seconds
    }
}

fn read_exact(file: &SharedFile, out: &mut [u8], offset: u64) -> io::Result<()> {
    match read_up_to(file, out, offset)? == out.len() {
        true => Ok(()),
        false => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

fn read_up_to(file: &SharedFile, out: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < out.len() {
        match file.read_at(&mut out[done..], offset + done as u64) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}
