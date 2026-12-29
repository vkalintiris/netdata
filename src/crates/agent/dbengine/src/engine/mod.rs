// SPDX-License-Identifier: GPL-3.0-or-later
//! The living engine: collection, caching, writing, rotation and queries of all tiers.
//!
//! - [`Engine`] owns the tiers, the cache, the threads that read ahead, and the clock of the maintenance.
//! - A tier has one writer thread; nobody else changes its files.
//! - Pages do not change once they are shared, and files stay readable while someone holds them. So readers take no locks
//!   while they read, and nobody waits for them.
//!
//! Locks are taken in this order: the index of a file or a read group, a shard of the registry, a metric, the queue of the
//! writer. All others are leaves.

mod cache;
mod collect;
mod error;
mod file;
mod live;
mod memory;
mod pool;
mod query;
mod series;
mod sync;
mod tier;
mod writer;

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::Tier;
use tracing::{info, warn};

pub use cache::CacheStatistics;
pub use error::{ReadCause, ReadError};
pub use memory::available_memory;
pub use series::{
    Cancelled, Counter, Found, MAX_SPANS, MemorySamples, ReadGroup, ReaderOptions, ReaderWork,
    Resolution, Series, SeriesReader, SeriesRequest, Slot, SlotError, SlotState, Span, Stretch,
};

use crate::Uuid;
use crate::format::files::remove_unfinished;
use crate::format::recovery::{self, Event, Options, Recovered, target_datafile_size};
use crate::format::{Compression, Datafile, Journal, MAX_PAGES_PER_EXTENT, TierDir, recover};
use crate::page::PageType;
use cache::Cache;
use file::{DataFile, FileParts};
use live::{MetricRef, Registry};
use pool::Pool;
use sync::{lock, wait_for};
use tier::{DbTier, TierState};
use writer::{Active, Writer};

/// The smallest disk quota that the daemon accepts, 0 aside. The engine itself takes any.
pub const MIN_DISK_BYTES: u64 = 25 << 20;
/// The smallest `dbengine page cache size`.
pub const MIN_PAGE_CACHE_BYTES: u64 = 8 << 20;

/// One tier. Zero and `None` mean without a limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierConfig {
    pub max_disk_bytes: u64,
    pub max_retention: Option<Seconds>,
}

/// The options of the engine; the names in backquotes are those of `[db]` in `netdata.conf`.
#[derive(Clone)]
pub struct EngineConfig {
    /// The directories of the tiers are created in it.
    pub cache_dir: PathBuf,
    /// Tier 0 first, at most [`STORAGE_TIERS`].
    pub tiers: Vec<TierConfig>,
    /// `dbengine page cache size`
    pub page_cache_bytes: u64,
    /// `dbengine extent cache size`: memory in addition to the page cache.
    pub extent_cache_bytes: u64,
    /// `dbengine use all ram for caches`
    pub use_all_ram: bool,
    /// `dbengine out of memory protection`: the memory of the system to leave free. 0 turns it off.
    pub memory_protection_bytes: u64,
    /// `dbengine use direct io`
    pub direct_io: bool,
    /// `dbengine pages per extent`, 1 to 109
    pub pages_per_extent: usize,
    /// `dbengine page type` is `raw` instead of `gorilla`.
    pub raw_pages: bool,
    pub compression: Compression,
    /// `dbengine enable journal integrity check`
    pub journal_integrity_check: bool,
    /// Threads that read ahead for queries.
    pub reader_threads: usize,
    /// How much memory the system has left; see [`available_memory`].
    pub available_memory: fn() -> Option<u64>,
    /// Called with the number of a tier after it has deleted a datafile, on its writer thread.
    pub on_rotation: Option<Arc<dyn Fn(usize) + Send + Sync>>,
}

impl EngineConfig {
    /// The defaults of the daemon.
    pub fn new(cache_dir: impl Into<PathBuf>, tiers: Vec<TierConfig>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            tiers,
            page_cache_bytes: 32 << 20,
            extent_cache_bytes: 0,
            use_all_ram: false,
            memory_protection_bytes: 0,
            direct_io: true,
            pages_per_extent: MAX_PAGES_PER_EXTENT,
            raw_pages: false,
            compression: Compression::default(),
            journal_integrity_check: false,
            reader_threads: thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8)),
            available_memory,
            on_rotation: None,
        }
    }
}

impl fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineConfig")
            .field("cache_dir", &self.cache_dir)
            .field("tiers", &self.tiers)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("the engine has 1 to {STORAGE_TIERS} tiers, not {0}")]
    Tiers(usize),
    #[error("tier {tier}: cannot use its directory: {error}")]
    Tier { tier: usize, error: io::Error },
    #[error("cannot start a thread: {0}")]
    Thread(io::Error),
}

/// What all tiers share.
pub(crate) struct Shared {
    config: EngineConfig,
    cache: Cache,
    pool: Pool,
    /// Memory of the pages being collected.
    hot_bytes: AtomicU64,
    /// Memory of the pages that wait for the writers.
    dirty_bytes: AtomicU64,
}

/// Totals of one tier since the start, beyond [`nd_storage::TierStatistics`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoStatistics {
    pub extents_written: u64,
    pub bytes_written: u64,
    pub bytes_read: u64,
    pub bytes_before_compression: u64,
    pub bytes_after_compression: u64,
    pub write_errors: u64,
    /// Pages that were lost because no file took them.
    pub pages_lost: u64,
    pub files_created: u64,
    pub files_deleted: u64,
    pub files: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineStatistics {
    /// Pages being collected.
    pub hot_bytes: u64,
    /// Pages that are not written yet.
    pub dirty_bytes: u64,
    pub cache: CacheStatistics,
    pub tiers: Vec<IoStatistics>,
}

struct Threads {
    writers: Vec<JoinHandle<()>>,
    maintenance: Option<JoinHandle<()>>,
}

/// The engine. Dropping it stores everything, as [`shutdown`](Self::shutdown) does.
pub struct Engine {
    shared: Arc<Shared>,
    tiers: Vec<Arc<TierState>>,
    threads: Mutex<Threads>,
    /// The maintenance ends when it is true.
    stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Engine {
    /// Opens all tiers, each in its own thread, and recovers what an earlier run has left.
    pub fn open(config: EngineConfig) -> Result<Self, OpenError> {
        let count = config.tiers.len();
        if !(1..=STORAGE_TIERS).contains(&count) {
            return Err(OpenError::Tiers(count));
        }
        let mut config = config;
        config.pages_per_extent = config.pages_per_extent.clamp(1, MAX_PAGES_PER_EXTENT);
        let shared = Arc::new(Shared {
            cache: Cache::new(cache_bytes(&config, 0, 0, 0, None)),
            pool: Pool::new(config.reader_threads).map_err(OpenError::Thread)?,
            hot_bytes: AtomicU64::new(0),
            dirty_bytes: AtomicU64::new(0),
            config,
        });

        let opened: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> = (0..count)
                .map(|tier| {
                    let shared = &shared;
                    scope.spawn(move || {
                        open_tier(shared, tier).map_err(|error| OpenError::Tier { tier, error })
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect::<Result<_, _>>()
        })?;

        let mut engine = Self {
            shared,
            tiers: Vec::with_capacity(count),
            threads: Mutex::new(Threads {
                writers: Vec::with_capacity(count),
                maintenance: None,
            }),
            stop: Arc::default(),
        };
        for writer in opened {
            engine.tiers.push(Arc::clone(&writer.tier));
            let thread = thread::Builder::new()
                .name(format!("DBENGINE-W{}", writer.tier.number))
                .spawn(move || writer.run())
                .map_err(OpenError::Thread)?;
            lock(&engine.threads).writers.push(thread);
        }
        let maintenance = Maintenance {
            shared: Arc::clone(&engine.shared),
            tiers: engine.tiers.clone(),
            stop: Arc::clone(&engine.stop),
        };
        let thread = thread::Builder::new()
            .name("DBENGINE".into())
            .spawn(move || maintenance.run())
            .map_err(OpenError::Thread)?;
        lock(&engine.threads).maintenance = Some(thread);
        Ok(engine)
    }

    pub fn tier_count(&self) -> usize {
        self.tiers.len()
    }

    pub fn tier(&self, number: usize) -> Option<Arc<dyn Tier>> {
        let tier = self.tiers.get(number)?;
        Some(Arc::new(DbTier(Arc::clone(tier))))
    }

    /// Opens the stored samples of a metric over all tiers. `finest` takes the place of tier 0, for a host whose tier 0 is
    /// in memory. `None`: there is no data in this range.
    pub fn series(
        &self,
        id: &uuid::Uuid,
        request: &SeriesRequest,
        finest: Option<MemorySamples>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Series>, ReadError> {
        let metrics = self
            .tiers
            .iter()
            .map(|tier| MetricRef::find(tier, id.as_bytes()))
            .collect();
        Series::open(metrics, request, finest, cancelled)
    }

    /// Writes all pages that are closed, also when they do not fill an extent.
    pub fn flush(&self) {
        for tier in &self.tiers {
            tier.flush();
        }
    }

    /// Looks for datafiles to index and to rotate now, instead of within a minute.
    pub fn check_files(&self) {
        for tier in &self.tiers {
            tier.ask_for_check();
        }
    }

    pub fn statistics(&self) -> EngineStatistics {
        EngineStatistics {
            hot_bytes: self.shared.hot_bytes.load(Relaxed),
            dirty_bytes: self.shared.dirty_bytes.load(Relaxed),
            cache: self.shared.cache.statistics(),
            tiers: self
                .tiers
                .iter()
                .map(|tier| {
                    let c = &tier.counters;
                    IoStatistics {
                        extents_written: c.extents_written.load(Relaxed),
                        bytes_written: c.bytes_written.load(Relaxed),
                        bytes_read: c.bytes_read.load(Relaxed),
                        bytes_before_compression: c.bytes_before_compression.load(Relaxed),
                        bytes_after_compression: c.bytes_after_compression.load(Relaxed),
                        write_errors: c.write_errors.load(Relaxed),
                        pages_lost: c.pages_lost.load(Relaxed),
                        files_created: c.files_created.load(Relaxed),
                        files_deleted: c.files_deleted.load(Relaxed),
                        files: tier.files().len() as u64,
                    }
                })
                .collect(),
        }
    }

    /// Stores all samples and ends the threads. Collectors that still exist store nothing more; queries still work.
    pub fn shutdown(&self) {
        let mut threads = lock(&self.threads);
        for tier in &self.tiers {
            tier.closing.store(true, Relaxed);
            // `closing` is read under the lock of each metric, so nothing is collected behind this loop
            tier.registry.for_each(|entry| {
                let mut state = entry.state();
                if state.live().is_some_and(|live| live.hot.is_some()) {
                    let metric = MetricRef::new(tier, entry);
                    TierState::close_page(&metric, &mut state);
                    drop(state);
                }
            });
            lock(&tier.queue).stop = true;
            tier.work.notify_all();
        }
        for writer in threads.writers.drain(..) {
            if writer.join().is_err() {
                warn!("DBENGINE: a writer has panicked; its last pages may be lost");
            }
        }
        *lock(&self.stop.0) = true;
        self.stop.1.notify_all();
        if let Some(maintenance) = threads.maintenance.take() {
            let _ = maintenance.join();
        }
        self.shared.pool.stop();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The time by the clock of the system.
pub(crate) fn now_s() -> Seconds {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as Seconds)
}

/// A damaged file can fail thousands of reads, so only some of them are logged.
pub(crate) fn warn_read(error: &ReadError) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = lock(&LAST);
    if last.is_none_or(|last| last.elapsed() >= Duration::from_secs(10)) {
        *last = Some(Instant::now());
        drop(last);
        warn!("DBENGINE: a query goes on without some samples: {error}");
    }
}

struct Maintenance {
    shared: Arc<Shared>,
    tiers: Vec<Arc<TierState>>,
    stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Maintenance {
    fn run(self) {
        let (stop, condition) = &*self.stop;
        let mut last_check = Instant::now();
        let mut stopped = lock(stop);
        while !*stopped {
            drop(stopped);
            let shared = &self.shared;
            shared.cache.set_capacity(cache_bytes(
                &shared.config,
                shared.hot_bytes.load(Relaxed),
                shared.dirty_bytes.load(Relaxed),
                shared.cache.bytes(),
                (shared.config.available_memory)(),
            ));
            if last_check.elapsed() >= Duration::from_secs(60) {
                last_check = Instant::now();
                self.tiers.iter().for_each(|tier| tier.ask_for_check());
            }
            stopped = lock(stop);
            if !*stopped {
                stopped = wait_for(condition, stopped, Duration::from_secs(1));
            }
        }
    }
}

/// The size of the cache. As in C, 70% of the configured size is for pages and 30% for extents, and both grow with the pages
/// that are being collected, up to about as much again: the more metrics, the more memory queries may use.
fn cache_bytes(
    config: &EngineConfig,
    hot: u64,
    dirty: u64,
    cached: u64,
    available: Option<u64>,
) -> u64 {
    const MIN_EXTENTS: u64 = 5 << 20;
    let collected = hot + dirty;
    let pages = (2 * hot)
        .min(hot + (2 * dirty).max(hot / 3 * 2))
        .saturating_sub(collected)
        .max(config.page_cache_bytes / 10 * 7);
    let of_configured = config.page_cache_bytes / 10 * 3;
    let of_collected = (collected + pages) / 10 * 3;
    let extents = of_configured.max(of_collected).max(MIN_EXTENTS) + config.extent_cache_bytes;
    let wanted = pages + extents;

    let protected = config.memory_protection_bytes;
    match available {
        Some(available) if protected != 0 && available < protected => {
            wanted.min(cached.saturating_sub(protected - available))
        }
        Some(available) if protected != 0 && config.use_all_ram => {
            wanted.max(cached + (available - protected))
        }
        _ => wanted,
    }
}

/// Fills the registry of a tier.
struct Recovering<'a>(&'a Registry);

impl recovery::Registry for Recovering<'_> {
    fn update_every_s(&self, uuid: &Uuid) -> u32 {
        self.0.update_every(uuid)
    }

    fn expand_retention(&mut self, uuid: &Uuid, first: Seconds, last: Seconds, update_every: u32) {
        self.0.expand(uuid, first, last, update_every);
    }
}

/// A file must become too old as a whole before it is deleted, and its index must fit 4 GiB.
const MAX_UNLIMITED_FILE_BYTES: u64 = 256 << 20;
const MAX_FILE_BYTES: u64 = 4 << 30;

fn target_file_bytes(max_disk_bytes: u64) -> u64 {
    let limit = if max_disk_bytes == 0 {
        MAX_UNLIMITED_FILE_BYTES
    } else {
        MAX_FILE_BYTES
    };
    target_datafile_size(max_disk_bytes).min(limit)
}

fn open_tier(shared: &Arc<Shared>, number: usize) -> io::Result<Writer> {
    let started = Instant::now();
    let config = shared.config.tiers.get(number).copied().unwrap_or_default();
    let dir = TierDir::of_tier(&shared.config.cache_dir, number, shared.config.direct_io);
    dir.create()?;
    remove_unfinished(&dir)?;
    let target_file_bytes = target_file_bytes(config.max_disk_bytes);
    let registry = Registry::default();
    let options = Options {
        tier: number,
        target_datafile_size: target_file_bytes,
        journal_integrity_check: shared.config.journal_integrity_check,
        now_s: now_s(),
    };
    let recovered = recover(&dir, options, &mut Recovering(&registry))?;
    for event in &recovered.events {
        log_event(number, event);
    }

    let Recovered {
        datafiles,
        last_fileno,
        next_transaction_id,
        ..
    } = recovered;
    // the newest pair goes on unless it is indexed
    let last = datafiles
        .last()
        .filter(|file| !file.is_sealed() && file.rejected_v2_size == 0)
        .map(|file| (file.position, file.journal_position));
    let files: Vec<_> = datafiles
        .into_iter()
        .map(|file| {
            let parts = FileParts {
                fileno: file.fileno,
                data_bytes: file.position,
                journal_bytes: file.journal_position,
                rejected_index_bytes: file.rejected_v2_size,
                sealed: file
                    .journal_v2
                    .map(|v2| (v2.size, v2.first_time_s, v2.last_time_s)),
                open_pages: file.open_pages,
                samples: file.samples,
            };
            Arc::new(DataFile::new(&dir, number, parts))
        })
        .collect();
    let active = files.last().zip(last).and_then(|(file, (data, journal))| {
        let opened = Datafile::open(&dir, file.fileno, data)
            .and_then(|data| Ok((data, Journal::open(&dir, file.fileno, journal)?)));
        match opened {
            Ok((data, journal)) => Some(Active {
                file: Arc::clone(file),
                data,
                journal,
            }),
            Err(e) => {
                warn!(
                    tier = number,
                    "DBENGINE: datafile {} takes no more samples: {e}", file.fileno
                );
                None
            }
        }
    });
    info!(
        tier = number,
        "DBENGINE: opened {} datafiles with {} metrics in {} ms",
        files.len(),
        registry.len(),
        started.elapsed().as_millis()
    );

    let page_type = match (number, shared.config.raw_pages) {
        (0, true) => PageType::Array32,
        (0, false) => PageType::Gorilla32,
        _ => PageType::ArrayTier1,
    };
    let tier = TierState::new(
        number,
        config,
        target_file_bytes,
        dir,
        page_type,
        Arc::clone(shared),
        registry,
        files,
    );
    Ok(Writer {
        tier: Arc::new(tier),
        active,
        last_fileno,
        next_transaction: next_transaction_id,
    })
}

fn log_event(tier: usize, event: &Event) {
    match event {
        Event::JournalV2Written(fileno) => {
            info!(tier, "DBENGINE: indexed datafile {fileno}");
        }
        event => warn!(tier, "DBENGINE: recovery: {event:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_of_the_cache() {
        const MB: u64 = 1_000_000;
        let mut config = EngineConfig::new("", vec![TierConfig::default()]);
        config.page_cache_bytes = 100 * MB;
        assert_eq!(cache_bytes(&config, 0, 0, 0, None), 100 * MB);
        config.extent_cache_bytes = 50 * MB;
        assert_eq!(cache_bytes(&config, 0, 0, 0, None), 150 * MB);
        config.extent_cache_bytes = 0;
        // many metrics: two thirds of their pages, and 30% of all for extents
        assert_eq!(cache_bytes(&config, 300 * MB, 0, 0, None), 350 * MB);

        config.memory_protection_bytes = 1000 * MB;
        assert_eq!(
            cache_bytes(&config, 0, 0, 80 * MB, Some(2000 * MB)),
            100 * MB
        );
        assert_eq!(cache_bytes(&config, 0, 0, 80 * MB, Some(970 * MB)), 50 * MB);
        assert_eq!(cache_bytes(&config, 0, 0, 80 * MB, Some(0)), 0);
        config.use_all_ram = true;
        assert_eq!(
            cache_bytes(&config, 0, 0, 80 * MB, Some(2000 * MB)),
            1080 * MB
        );
    }
}
