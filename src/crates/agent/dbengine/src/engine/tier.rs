// SPDX-License-Identifier: GPL-3.0-or-later
//! One tier: what its collectors, its writer and its readers share.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use nd_base::{DbMode, Seconds};
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Tier, TierStatistics,
};

use super::cache::{Key, SharedExtent, Value};
use super::collect::PageCollector;
use super::error::{ReadCause, ReadError};
use super::file::{Blocks, DataFile, PageRef, Place};
use super::guard::RateLimit;
use super::live::{Entry, MetricRef, PageData, Registry};
use super::query::QueryCursor;
use super::queue::Queue;
use super::sync::{lock, read, write};
use super::times::Period;
use super::{Shared, TierConfig};
use crate::Uuid;
use crate::format::TierDir;
use crate::format::extent::DecodedExtent;
use crate::page::PageType;

/// Counters since the start.
#[derive(Debug, Default)]
pub struct Counters {
    pub(crate) extents_written: AtomicU64,
    pub(crate) bytes_written: AtomicU64,
    pub(crate) bytes_read: AtomicU64,
    pub(crate) bytes_before_compression: AtomicU64,
    pub(crate) bytes_after_compression: AtomicU64,
    pub(crate) write_errors: AtomicU64,
    pub(crate) open_errors: AtomicU64,
    pub(crate) read_errors: AtomicU64,
    pub(crate) extents_read: AtomicU64,
    /// Pages that could not be written anywhere, and their samples.
    pub(crate) pages_lost: AtomicU64,
    pub(crate) samples_lost: AtomicU64,
    /// Samples that waited for the disk.
    pub(crate) collection_waits: AtomicU64,
    /// Panics in the writer.
    pub(crate) writer_panics: AtomicU64,
    /// Collectors for a metric that had one.
    pub(crate) duplicate_collectors: AtomicU64,
    pub(crate) files_created: AtomicU64,
    pub(crate) files_deleted: AtomicU64,
}

/// What may go wrong again and again.
#[derive(Debug)]
pub struct Logs {
    pub(crate) writes: RateLimit,
    pub(crate) losses: RateLimit,
    pub(crate) waits: RateLimit,
    pub(crate) duplicates: RateLimit,
    pub(crate) counters: RateLimit,
    pub(crate) index: RateLimit,
}

impl Default for Logs {
    fn default() -> Self {
        let limit = || RateLimit::new(Duration::from_secs(60));
        Self {
            writes: limit(),
            losses: limit(),
            waits: limit(),
            duplicates: limit(),
            counters: limit(),
            index: limit(),
        }
    }
}

pub struct TierState {
    pub(crate) number: usize,
    pub(crate) config: TierConfig,
    /// The size that a datafile is filled to.
    pub(crate) target_file_bytes: u64,
    pub(crate) dir: TierDir,
    pub(crate) page_type: PageType,
    pub(crate) shared: Arc<Shared>,
    pub(crate) registry: Registry,
    /// In file number order. Replaced as a whole, so that readers need no lock.
    files: RwLock<Arc<Vec<Arc<DataFile>>>>,
    /// Held while the times of metrics are set to what the files have. Taken before all other locks.
    pub(crate) settling_times: Mutex<()>,
    pub(crate) queue: Mutex<Queue>,
    /// For the writer: there is something to do.
    pub(crate) work: Condvar,
    /// For everyone else: the writer has finished something.
    pub(crate) written: Condvar,
    /// No sample is accepted any more.
    pub(crate) closing: AtomicBool,
    pub(crate) collected: AtomicU64,
    pub(crate) opened_at: Seconds,
    pub(crate) counters: Arc<Counters>,
    /// The disk was slow to tell where a counter stands.
    pub(crate) slow_counters: AtomicBool,
    pub(crate) logs: Logs,
}

impl TierState {
    #[expect(clippy::too_many_arguments, reason = "it is only called by the engine")]
    pub fn new(
        number: usize,
        config: TierConfig,
        target_file_bytes: u64,
        dir: TierDir,
        page_type: PageType,
        shared: Arc<Shared>,
        registry: Registry,
        files: Vec<Arc<DataFile>>,
        counters: Arc<Counters>,
    ) -> Self {
        Self {
            number,
            config,
            target_file_bytes,
            dir,
            page_type,
            opened_at: shared.now_s(),
            shared,
            registry,
            files: RwLock::new(Arc::new(files)),
            settling_times: Mutex::default(),
            // the writer starts with a look at the files
            queue: Mutex::new(Queue::with_check()),
            work: Condvar::new(),
            written: Condvar::new(),
            closing: AtomicBool::new(false),
            collected: AtomicU64::new(0),
            counters,
            slow_counters: AtomicBool::new(false),
            logs: Logs::default(),
        }
    }

    pub fn files(&self) -> Arc<Vec<Arc<DataFile>>> {
        Arc::clone(&read(&self.files))
    }

    /// Only the writer calls it.
    pub fn change_files(&self, change: impl FnOnce(&mut Vec<Arc<DataFile>>)) {
        let mut files = Vec::clone(&self.files());
        change(&mut files);
        *write(&self.files) = Arc::new(files);
    }

    /// Memory of the pages of this tier that wait for the writer.
    pub fn dirty_bytes(&self) -> &AtomicU64 {
        &self.shared.dirty_bytes[self.number]
    }

    /// What a reader sees of a metric now.
    pub fn retention(&self, entry: &Entry) -> Option<Retention> {
        self.retention_at(entry, self.shared.now_s())
    }

    fn retention_at(&self, entry: &Entry, clock: Seconds) -> Option<Retention> {
        let seen = entry.state().seen(clock);
        if !seen.is_unsure {
            return seen.retention;
        }
        let guard = lock(&self.settling_times);
        self.settle_times(entry, &self.files(), clock, None);
        drop(guard);
        entry.state().seen(clock).retention
    }

    /// Asks the files what is on which side of the limit, from the time that `from` tells for the limit. When a file cannot be
    /// read, or the metric has changed meanwhile, the times stay as they are. The caller holds `settling_times`.
    pub fn settle_times(
        &self,
        entry: &Entry,
        files: &[Arc<DataFile>],
        clock: Seconds,
        from: Option<Seconds>,
    ) {
        let before = entry.state().times;
        let limit = before.limit(clock);
        let Some(from) = from.or_else(|| before.unsure_from(limit)) else {
            return;
        };
        let to = Seconds::from(u32::MAX);
        let mut pages = Vec::new();
        for file in files {
            let cache = &self.shared.cache;
            let blocks = Blocks { cache, read: true };
            let found = file.find_pages(blocks, &entry.uuid, from, to, &mut pages);
            if found.is_err() {
                return;
            }
        }
        let mut state = entry.state();
        if state.times.has_same_periods(&before) {
            let split =
                |page: &PageRef| Period::new(page.start, page.end).split(page.update_every, limit);
            state.times.settle(from, pages.iter().map(split));
        }
    }

    /// The pages of a metric that overlap `first..=last`, by their start. They can overlap each other, and one that was just
    /// written is there twice. An index that cannot be read is left out and reported.
    pub fn pages(
        &self,
        entry: &Entry,
        first: Seconds,
        last: Seconds,
    ) -> (Vec<PageRef>, Option<ReadError>) {
        self.search(entry, first, last, true)
    }

    /// As [`pages`](Self::pages), but `None` when a file would have to be read for it.
    pub fn cached_pages(
        &self,
        entry: &Entry,
        first: Seconds,
        last: Seconds,
    ) -> Option<Vec<PageRef>> {
        let (pages, error) = self.search(entry, first, last, false);
        error.is_none().then_some(pages)
    }

    fn search(
        &self,
        entry: &Entry,
        first: Seconds,
        last: Seconds,
        read: bool,
    ) -> (Vec<PageRef>, Option<ReadError>) {
        let overlaps = |page: &PageRef| page.end >= first && page.start <= last;
        let mut pages: Vec<PageRef> = Vec::new();
        // The memory comes before the files: the writer publishes a page in a file before it takes it out of here.
        let state = entry.state();
        if let Some(live) = state.live() {
            let hot = live.hot.as_ref().map(|hot| hot.data());
            let live = live.closed.iter().cloned().chain(hot);
            pages.extend(
                live.zip(0..)
                    .map(|(data, number)| PageRef::in_memory(data, number))
                    .filter(overlaps),
            );
        }
        let is_on_disk = state.times.on_disk().last() >= first;
        drop(state);
        let mut error = None;
        let files = is_on_disk.then(|| self.files());
        let cache = &self.shared.cache;
        for file in files.iter().flat_map(|files| files.iter()) {
            let from = Blocks { cache, read };
            let found = file.find_pages(from, &entry.uuid, first, last, &mut pages);
            if let Err(e) = found {
                error.get_or_insert(e);
                // the caller looks again with `read`
                if !read {
                    break;
                }
            }
        }
        pages.sort_by_key(|page| page.start);
        (pages, error)
    }

    /// The samples of a page.
    pub fn load(&self, entry: &Entry, page: &PageRef) -> Result<PageData, ReadError> {
        match &page.place {
            Place::Memory(data) => Ok(data.clone()),
            Place::Disk { file, offset, size } => {
                let key = file.key(entry.uuid, page.start);
                if let Some(data) = self.shared.cache.page(&key) {
                    return Ok(data);
                }
                let extent = self.extent(file, *offset, *size)?;
                self.keep_page(entry, page, &extent, key)
                    .map_err(|e| e.at(file.fileno, Some(*offset)))
            }
        }
    }

    /// The samples of a page, if no file has to be read and no extent uncompressed for them.
    pub fn cached_page(&self, entry: &Entry, page: &PageRef) -> Option<PageData> {
        match &page.place {
            Place::Memory(data) => Some(data.clone()),
            Place::Disk { file, offset, .. } => {
                let key = file.key(entry.uuid, page.start);
                if let Some(Value::Page(data)) = self.shared.cache.find(&key) {
                    return Some(data);
                }
                let extent = file.cached_extent(&self.shared.cache, *offset)?;
                self.shared.cache.count_miss(&key);
                // `load` reports what is wrong with it
                self.keep_page(entry, page, &extent, key).ok()
            }
        }
    }

    /// Takes a page out of its extent, and caches it.
    fn keep_page(
        &self,
        entry: &Entry,
        page: &PageRef,
        extent: &DecodedExtent<'_>,
        key: Key,
    ) -> Result<PageData, ReadError> {
        let known = entry.state().update_every;
        let data = self.page_of_extent(extent, &entry.uuid, page.start, known)?;
        self.shared.cache.insert(key, Value::Page(data.clone()));
        Ok(data)
    }

    pub fn extent(
        &self,
        file: &DataFile,
        offset: u64,
        size: u32,
    ) -> Result<SharedExtent, ReadError> {
        file.extent(&self.shared.cache, offset, size)
    }

    pub fn page_of_extent(
        &self,
        extent: &DecodedExtent<'_>,
        uuid: &Uuid,
        start: Seconds,
        known_update_every: u32,
    ) -> Result<PageData, ReadError> {
        let wrong = |cause| ReadError::new(cause, self.number);
        let index = extent
            .descriptors()
            .iter()
            .position(|d| d.uuid == *uuid && (d.start_time_ut / 1_000_000) as Seconds == start)
            .ok_or_else(|| wrong(ReadCause::Descriptor))?;
        let loaded = extent
            // times ahead of the clock are kept: the query ends at what the retention says
            .load_page(index, known_update_every, Seconds::from(u32::MAX))
            .ok_or_else(|| wrong(ReadCause::Descriptor))?;
        let valid = loaded.valid.ok_or_else(|| wrong(ReadCause::Descriptor))?;
        let page = loaded.page.ok_or_else(|| wrong(ReadCause::Payload))?;
        Ok(PageData::from_disk(&valid, page))
    }

    pub fn disk_used(&self) -> u64 {
        self.files().iter().map(|file| file.disk_bytes()).sum()
    }
}

/// The group of a chart. Its metrics close their pages together, at another time than those of other charts.
struct Group {
    seed: u64,
}

impl MetricGroup for Group {}

/// A tier of the engine for the rest of the daemon.
pub struct DbTier(pub(super) Arc<TierState>);

impl Tier for DbTier {
    fn mode(&self) -> DbMode {
        DbMode::DbEngine
    }

    fn metric(&self, id: &uuid::Uuid) -> Option<Arc<dyn Metric>> {
        let metric = MetricRef::find(&self.0, id.as_bytes())?;
        Some(Arc::new(DbMetric(metric)))
    }

    fn metric_or_create(
        &self,
        id: &uuid::Uuid,
        update_every: u32,
        _entries: u32,
    ) -> Arc<dyn Metric> {
        let metric = MetricRef::find_or_create(&self.0, id.as_bytes());
        metric.state().expand(Period::default(), update_every, 0);
        Arc::new(DbMetric(metric))
    }

    fn retention(&self, id: &uuid::Uuid) -> Option<Retention> {
        let entry = self.0.registry.get(id.as_bytes())?;
        self.0.retention(&entry)
    }

    fn delete_retention(&self, id: &uuid::Uuid) {
        let Some(metric) = MetricRef::find(&self.0, id.as_bytes()) else {
            return;
        };
        let hot = metric.state().delete();
        if let Some(hot) = hot {
            hot.charge.end(&self.0.shared.hot_bytes);
        }
    }

    fn group(&self, seed: u64) -> Arc<dyn MetricGroup> {
        Arc::new(Group { seed })
    }

    fn statistics(&self) -> TierStatistics {
        let tier = &self.0;
        let files = tier.files();
        let disk_free = nix::sys::statvfs::statvfs(tier.dir.path())
            .map_or(0, |fs| fs.blocks_available() * fs.fragment_size());
        TierStatistics {
            metrics: tier.registry.len(),
            samples: files.iter().map(|file| file.samples()).sum(),
            collected_metrics: tier.collected.load(Relaxed),
            disk_used: files.iter().map(|file| file.disk_bytes()).sum(),
            disk_max: tier.config.max_disk_bytes,
            disk_free,
            max_retention: tier.config.max_retention,
            first_time: files
                .iter()
                .filter_map(|file| file.first_time())
                .min()
                .or(Some(tier.opened_at)),
        }
    }
}

struct DbMetric(MetricRef);

impl Metric for DbMetric {
    fn id(&self) -> uuid::Uuid {
        uuid::Uuid::from_bytes(self.0.entry.uuid)
    }

    fn retention(&self) -> Option<Retention> {
        self.0.retention()
    }

    fn retention_at(&self, clock: Seconds) -> Option<Retention> {
        self.0.tier.retention_at(&self.0.entry, clock)
    }

    fn update_every(&self) -> u32 {
        self.0.state().update_every
    }

    fn collect(&self, update_every: u32, group: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        let group: &dyn Any = &**group;
        let seed = group.downcast_ref::<Group>().map_or(0, |group| group.seed);
        Box::new(PageCollector::new(self.0.clone(), update_every, seed))
    }

    fn query(&self, after: Seconds, before: Seconds, priority: Priority) -> Box<dyn Cursor> {
        Box::new(QueryCursor::new(self.0.clone(), after, before, priority))
    }

    fn page_time_to_close(&self) -> Option<Seconds> {
        let state = self.0.state();
        let hot = state.live()?.hot.as_ref()?;
        let slots = Seconds::from(hot.page.slots()) - 1;
        Some(hot.start + slots * Seconds::from(hot.update_every) - hot.last)
    }
}
