// SPDX-License-Identifier: GPL-3.0-or-later
//! One tier: what its collectors, its writer and its readers share.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use nd_base::{DbMode, Seconds};
use nd_storage::{
    Collector, Cursor, Metric, MetricGroup, Priority, Retention, Tier, TierStatistics,
};

use super::cache::{SharedExtent, Value};
use super::collect::PageCollector;
use super::error::{ReadCause, ReadError};
use super::file::{DataFile, PageRef, Place};
use super::live::{Entry, MetricRef, PageData, Registry, State};
use super::query::QueryCursor;
use super::sync::{lock, read, wait, wait_for, write};
use super::{Shared, TierConfig, now_s};
use crate::Uuid;
use crate::format::TierDir;
use crate::format::extent::DecodedExtent;
use crate::page::PageType;

/// A closed page that the metric still holds.
pub struct Dirty {
    pub metric: MetricRef,
    pub start: Seconds,
    pub bytes: u64,
}

#[derive(Default)]
pub struct Queue {
    pub pages: VecDeque<Dirty>,
    /// The writer is at work: it has taken pages that are not on disk yet, or changes the files.
    pub busy: bool,
    /// Someone waits until everything is written, so extents need not be full.
    pub flushing: u32,
    /// Look at rotation, and at files that could not be indexed.
    pub check: bool,
    /// Write everything and end.
    pub stop: bool,
}

/// Counters since the start.
#[derive(Debug, Default)]
pub struct Counters {
    pub extents_written: AtomicU64,
    pub bytes_written: AtomicU64,
    pub bytes_read: AtomicU64,
    pub bytes_before_compression: AtomicU64,
    pub bytes_after_compression: AtomicU64,
    pub write_errors: AtomicU64,
    /// Pages that could not be written anywhere.
    pub pages_lost: AtomicU64,
    pub files_created: AtomicU64,
    pub files_deleted: AtomicU64,
}

pub struct TierState {
    pub number: usize,
    pub config: TierConfig,
    /// The size that a datafile is filled to.
    pub target_file_bytes: u64,
    pub dir: TierDir,
    pub page_type: PageType,
    pub shared: Arc<Shared>,
    pub registry: Registry,
    /// In file number order. Replaced as a whole, so that readers need no lock.
    files: RwLock<Arc<Vec<Arc<DataFile>>>>,
    pub queue: Mutex<Queue>,
    /// For the writer: there is something to do.
    pub work: Condvar,
    /// For everyone else: the writer has finished something.
    pub written: Condvar,
    /// No sample is accepted any more.
    pub closing: AtomicBool,
    pub collected: AtomicU64,
    pub opened_at: Seconds,
    pub counters: Counters,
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
    ) -> Self {
        Self {
            number,
            config,
            target_file_bytes,
            dir,
            page_type,
            shared,
            registry,
            files: RwLock::new(Arc::new(files)),
            // the writer starts with a look at the files
            queue: Mutex::new(Queue {
                check: true,
                ..Queue::default()
            }),
            work: Condvar::new(),
            written: Condvar::new(),
            closing: AtomicBool::new(false),
            collected: AtomicU64::new(0),
            opened_at: now_s(),
            counters: Counters::default(),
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

    /// Closes the page being collected and gives it to the writer. A page with only gaps is dropped.
    pub fn close_page(metric: &MetricRef, state: &mut State) {
        let tier = &metric.tier;
        let Some(hot) = state.live_mut().hot.take() else {
            state.tidy();
            return;
        };
        let bytes = hot.page.memory_len() as u64;
        tier.shared.hot_bytes.fetch_sub(bytes, Relaxed);
        let mut queue = lock(&tier.queue);
        // The writer stops after the last page is closed, unless it has panicked.
        if hot.page.is_empty() || queue.stop {
            state.tidy();
            return;
        }
        // counter pages with only gaps are kept, and have retention too
        state.lower_first(hot.start);
        state.raise_last(hot.last);
        let start = hot.start;
        state.live_mut().closed.push(hot.data());
        tier.shared.dirty_bytes.fetch_add(bytes, Relaxed);
        queue.pages.push_back(Dirty {
            metric: metric.clone(),
            start,
            bytes,
        });
        let ready = queue.pages.len() >= tier.shared.config.pages_per_extent || queue.flushing > 0;
        drop(queue);
        if ready {
            tier.work.notify_one();
        }
    }

    /// Makes collection wait for a disk that cannot keep up, instead of filling the memory.
    pub fn wait_for_room(&self) {
        let too_much = || {
            let dirty = self.shared.dirty_bytes.load(Relaxed);
            let hot = self.shared.hot_bytes.load(Relaxed);
            dirty > hot.max(self.shared.config.page_cache_bytes)
        };
        if !too_much() {
            return;
        }
        let mut queue = lock(&self.queue);
        while too_much() && queue.pages.len() >= self.shared.config.pages_per_extent && !queue.stop
        {
            // the pages in excess may be those of another tier
            queue = wait_for(&self.written, queue, Duration::from_millis(100));
        }
    }

    /// Waits until all closed pages are written, and the files are indexed and rotated.
    pub fn flush(&self) {
        let mut queue = lock(&self.queue);
        queue.flushing += 1;
        self.work.notify_one();
        while (queue.busy || queue.check || !queue.pages.is_empty()) && !queue.stop {
            queue = wait(&self.written, queue);
        }
        queue.flushing -= 1;
    }

    pub fn ask_for_check(&self) {
        lock(&self.queue).check = true;
        self.work.notify_one();
    }

    /// The pages of a metric that overlap `first..=last`: one for each start time, in order. An index that cannot be
    /// read is left out and reported.
    pub fn pages(
        &self,
        entry: &Entry,
        first: Seconds,
        last: Seconds,
    ) -> (Vec<PageRef>, Option<ReadError>) {
        let overlaps = |page: &PageRef| page.end >= first && page.start <= last;
        let mut pages: Vec<PageRef> = Vec::new();
        // The memory comes before the files: the writer publishes a page in a file before it takes it out of here.
        if let Some(live) = entry.state().live() {
            let hot = live.hot.as_ref().map(|hot| hot.data());
            pages.extend(
                live.closed
                    .iter()
                    .cloned()
                    .chain(hot)
                    .map(PageRef::from)
                    .filter(overlaps),
            );
        }
        // all of it is in memory
        if pages.first().is_some_and(|page| page.start <= first) {
            return (pages, None);
        }
        let mut error = None;
        for file in self.files().iter() {
            let found = file.find_pages(&self.shared.cache, &entry.uuid, first, last, &mut pages);
            if let Err(e) = found {
                error.get_or_insert(e);
            }
        }
        let rank = |page: &PageRef| (matches!(page.place, Place::Disk { .. }), -page.end);
        pages.sort_by_key(|page| (page.start, rank(page)));
        pages.dedup_by_key(|page| page.start);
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
                let known = entry.state().update_every;
                let data = self
                    .page_of_extent(&extent, &entry.uuid, page.start, known)
                    .map_err(|e| e.at(file.fileno, Some(*offset)))?;
                self.shared.cache.insert(key, Value::Page(data.clone()));
                Ok(data)
            }
        }
    }

    pub fn extent(
        &self,
        file: &DataFile,
        offset: u64,
        size: u32,
    ) -> Result<SharedExtent, ReadError> {
        file.extent(&self.shared.cache, offset, size, &self.counters.bytes_read)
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
            .load_page(index, known_update_every, now_s())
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
        metric.state().expand(0, 0, update_every);
        Arc::new(DbMetric(metric))
    }

    fn retention(&self, id: &uuid::Uuid) -> Option<Retention> {
        self.0.registry.retention(id.as_bytes())
    }

    fn delete_retention(&self, id: &uuid::Uuid) {
        let Some(metric) = MetricRef::find(&self.0, id.as_bytes()) else {
            return;
        };
        // the pages in the queue of the writer are not found any more, and so are not written
        let (hot, _closed) = metric.state().delete();
        if let Some(hot) = hot {
            let bytes = hot.page.memory_len() as u64;
            self.0.shared.hot_bytes.fetch_sub(bytes, Relaxed);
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
        self.0.state().retention()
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
