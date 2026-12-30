// SPDX-License-Identifier: GPL-3.0-or-later
//! The living engine: collection, caching, writing, rotation and queries of all tiers.
//!
//! - [`Engine`] owns the tiers, the cache, the threads that read ahead, and the clock of the maintenance.
//! - A tier has one writer thread; nobody else changes its files. Threads that all tiers share build the extents for it, and
//!   take what is written out of memory. Collection does not depend on it: see `queue`.
//! - Pages do not change once they are shared, and files stay readable while someone holds them. So readers take no locks
//!   while they read, and nobody waits for them.
//!
//! Locks are taken in this order: the index of a file or a read group, a shard of the registry, a metric, the queue of the
//! writer. All others are leaves.

mod aging;
mod cache;
mod charge;
#[cfg(test)]
mod clock_tests;
mod collect;
mod error;
#[cfg(all(test, target_os = "linux"))]
mod failures;
mod file;
mod guard;
mod live;
mod maintenance;
mod memory;
#[cfg(test)]
mod model_tests;
mod notifier;
mod open;
mod pool;
mod query;
mod queue;
mod series;
mod sync;
mod tier;
mod times;
mod writer;

use std::fmt;
use std::io;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::AtomicI64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::Tier;
use tracing::{error, warn};

pub use cache::CacheStatistics;
pub use error::{ReadCause, ReadError};
pub use memory::available_memory;
use queue::LEAST_ROOM;
pub use queue::WriterState;
pub use series::{
    Cancelled, Counter, Found, MAX_SPANS, MemorySamples, ReadGroup, ReaderOptions, ReaderWork,
    Resolution, Series, SeriesReader, SeriesRequest, Slot, SlotError, SlotState, Span, Stretch,
};

use crate::format::extent::free_compressors;
use crate::format::{Compression, MAX_PAGES_PER_EXTENT, TierDir};
use aging::Look;
use cache::Cache;
use guard::{RateLimit, contain};
use live::MetricRef;
use maintenance::{Maintenance, cache_bytes};
use notifier::Notifier;
use open::{lock_tier, open_tier};
use pool::{Pool, Rest};
use sync::{join_until, lock};
use tier::{DbTier, TierState};
use writer::Writer;

/// The smallest disk quota that the daemon accepts, 0 aside. The engine itself takes any.
pub const MIN_DISK_BYTES: u64 = 25 << 20;
/// The smallest `dbengine page cache size`.
pub const MIN_PAGE_CACHE_BYTES: u64 = 8 << 20;

/// One tier. Zero and `None` mean without a limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TierConfig {
    pub max_disk_bytes: u64,
    /// Older files go one by one, over some hours, and none in the first ten minutes after a start or a step of the clock.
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
    /// `dbengine out of memory protection`: the memory of the system to leave free. 0 turns it off, and `use_all_ram` too.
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
    /// Called with the number of a tier after it has deleted a datafile. It runs on a thread that the engine never waits for:
    /// it may use the engine, wait, or drop the last reference to it. A call can still run after a shutdown.
    pub on_rotation: Option<Arc<dyn Fn(usize) + Send + Sync>>,
    /// The time by the clock of a test, 0 for that of the system.
    #[cfg(test)]
    clock: Arc<AtomicI64>,
    /// Seconds that a test adds to the time since the start.
    #[cfg(test)]
    uptime: Arc<AtomicU64>,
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
            memory_protection_bytes: memory::default_protection(),
            direct_io: true,
            pages_per_extent: MAX_PAGES_PER_EXTENT,
            raw_pages: false,
            compression: Compression::default(),
            journal_integrity_check: false,
            reader_threads: thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8)),
            available_memory,
            on_rotation: None,
            #[cfg(test)]
            clock: Arc::default(),
            #[cfg(test)]
            uptime: Arc::default(),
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
    /// Tier 0 cannot be opened. The engine goes on without the higher tiers; see [`Engine::missing_tiers`].
    #[error("tier {tier}: cannot use its directory: {error}")]
    Tier { tier: usize, error: io::Error },
    /// Another engine, of this process or of another, uses the directory.
    #[error("tier {tier}: another daemon uses {}", path.display())]
    Locked { tier: usize, path: PathBuf },
    #[error("cannot start a thread: {0}")]
    Thread(io::Error),
}

/// What all tiers share.
pub(crate) struct Shared {
    opened: Instant,
    config: EngineConfig,
    cache: Cache,
    pool: Pool,
    /// Compresses what the writers write.
    builders: Pool,
    /// Memory of the pages being collected.
    hot_bytes: AtomicU64,
    /// The most that it was since the writers have last caught up.
    hot_peak: AtomicU64,
    /// Memory of the pages that wait for the writers, by tier.
    dirty_bytes: [AtomicU64; STORAGE_TIERS],
    /// The memory that these pages may always take.
    least_room: AtomicU64,
    notifier: Option<Notifier>,
    /// See [`Engine::hides_history`].
    hidden_history: AtomicBool,
}

/// A tier that was asked for, and that the engine has not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingTier {
    pub tier: usize,
    pub path: PathBuf,
    pub reason: String,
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
    /// Files that could not be opened or created: too many are open, wrong permissions, a full disk.
    pub open_errors: u64,
    /// Reads from the files that failed, and extents with a wrong checksum.
    pub read_errors: u64,
    pub extents_read: u64,
    /// Pages that were lost because no file took them.
    pub pages_lost: u64,
    /// The samples of these pages.
    pub samples_lost: u64,
    /// Whether the tier stores what it collects now.
    pub writer: WriterState,
    /// Memory of the pages that wait to be written.
    pub dirty_bytes: u64,
    /// Samples that waited because the disk is slower than collection, each up to a tenth of a second.
    pub collection_waits: u64,
    pub writer_panics: u64,
    /// Collectors that were started for a metric that had one.
    pub duplicate_collectors: u64,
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

/// How the first call that stops the engine gets on, for the others.
#[derive(Default)]
struct Ending {
    /// Pages that were lost before.
    lost_before: u64,
    /// What the end has cost, once it is over.
    lost: Option<u64>,
}

/// Tells the result also when the thread that stops the engine panics.
struct Ended<'a> {
    ending: &'a (Mutex<Ending>, Condvar),
    lost: u64,
}

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        lock(&self.ending.0).lost = Some(self.lost);
        self.ending.1.notify_all();
    }
}

/// The engine. Dropping it stores everything, as [`shutdown`](Self::shutdown) does, unless it was shut down before.
pub struct Engine {
    shared: Arc<Shared>,
    tiers: Vec<Arc<TierState>>,
    missing: Vec<MissingTier>,
    /// `None` after the shutdown.
    threads: Mutex<Option<Threads>>,
    ending: (Mutex<Ending>, Condvar),
    /// The maintenance ends when it is true.
    stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Engine {
    /// Opens all tiers, each in its own thread, and recovers what an earlier run has left. As in C, the engine goes on with the
    /// tiers below the first one that fails, and [`missing_tiers`](Self::missing_tiers) tells the others.
    ///
    /// A directory that another engine uses is an error for any tier: two engines destroy each other's data.
    pub fn open(config: EngineConfig) -> Result<Self, OpenError> {
        let count = config.tiers.len();
        if !(1..=STORAGE_TIERS).contains(&count) {
            return Err(OpenError::Tiers(count));
        }
        let mut config = config;
        config.pages_per_extent = config.pages_per_extent.clamp(1, MAX_PAGES_PER_EXTENT);
        // zero is no limit: taken as an age, it would delete all but the newest files
        for tier in &mut config.tiers {
            tier.max_retention = tier.max_retention.filter(|limit| *limit > 0);
        }
        let path_of = |tier| {
            let dir = TierDir::of_tier(&config.cache_dir, tier, false);
            dir.path().to_owned()
        };
        // In order: of two engines that start together, the one that has tier 0 gets all.
        let mut locked = Vec::with_capacity(count);
        for tier in 0..count {
            locked.push(match lock_tier(&config, tier) {
                Ok(None) => {
                    let path = path_of(tier);
                    return Err(OpenError::Locked { tier, path });
                }
                Ok(Some(locked)) => Ok(locked),
                Err(error) => Err(error),
            });
        }
        let paths: Vec<_> = (0..count).map(path_of).collect();

        // the thread of the callback is its only owner, so that it does not keep alive what it refers to
        let on_rotation = config.on_rotation.take();
        let shared = Arc::new(Shared {
            opened: Instant::now(),
            cache: Cache::new(cache_bytes(&config, 0, 0, 0, None)),
            pool: Pool::new("DBENGINE-R", config.reader_threads, None)
                .map_err(OpenError::Thread)?,
            builders: Pool::new("DBENGINE-C", builder_threads(), Some(BUILDERS_REST))
                .map_err(OpenError::Thread)?,
            hot_bytes: AtomicU64::new(0),
            hot_peak: AtomicU64::new(0),
            dirty_bytes: Default::default(),
            least_room: AtomicU64::new(LEAST_ROOM),
            notifier: on_rotation
                .map(Notifier::start)
                .transpose()
                .map_err(OpenError::Thread)?,
            config,
            hidden_history: AtomicBool::new(false),
        });
        let opened: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> = locked
                .into_iter()
                .enumerate()
                .map(|(tier, locked)| {
                    let shared = &shared;
                    scope.spawn(move || {
                        contain(|| open_tier(shared, tier, locked?))
                            .unwrap_or_else(|panic| Err(io::Error::other(panic)))
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    let panicked = |_| Err(io::Error::other("the thread that opened it panicked"));
                    thread.join().unwrap_or_else(panicked)
                })
                .collect()
        });

        let mut engine = Self {
            shared,
            tiers: Vec::with_capacity(count),
            missing: Vec::new(),
            threads: Mutex::new(Some(Threads {
                writers: Vec::with_capacity(count),
                maintenance: None,
            })),
            ending: Default::default(),
            stop: Arc::default(),
        };
        for ((tier, opened), path) in opened.into_iter().enumerate().zip(paths) {
            let reason = match opened {
                Ok(writer) if engine.missing.is_empty() => {
                    engine.start(writer)?;
                    continue;
                }
                Ok(_) => "a tier below it is missing".to_owned(),
                Err(error) if tier == 0 => return Err(OpenError::Tier { tier, error }),
                Err(error) => error.to_string(),
            };
            error!(
                "DBENGINE: going on without tier {tier} in {}: {reason}",
                path.display()
            );
            engine.missing.push(MissingTier { tier, path, reason });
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
        if let Some(threads) = &mut *lock(&engine.threads) {
            threads.maintenance = Some(thread);
        }
        Ok(engine)
    }

    fn start(&mut self, writer: Writer) -> Result<(), OpenError> {
        let tier = Arc::clone(&writer.tier);
        let thread = thread::Builder::new()
            .name(format!("DBENGINE-W{}", tier.number))
            .spawn(move || writer.run())
            .map_err(OpenError::Thread)?;
        self.tiers.push(tier);
        if let Some(threads) = &mut *lock(&self.threads) {
            threads.writers.push(thread);
        }
        Ok(())
    }

    /// The tiers that were asked for and could not be opened, with those above them. They hold no data for this run, and
    /// [`tier`](Self::tier) has none of them.
    pub fn missing_tiers(&self) -> &[MissingTier] {
        &self.missing
    }

    /// The tiers that work, from tier 0 on.
    pub fn tier_count(&self) -> usize {
        self.tiers.len()
    }

    /// Whether the start found samples on disk that it cannot serve. A metric that the engine does not know may then
    /// have samples all the same.
    pub fn hides_history(&self) -> bool {
        // a tier that was not asked for is not missing
        !self.missing.is_empty() || self.shared.hidden_history.load(Relaxed)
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

    /// Writes all pages that are closed when it is called, also when they do not fill an extent. It returns early from a disk
    /// that refuses them, and waits for one that does not answer.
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
            dirty_bytes: self.shared.dirty_total(),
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
                        open_errors: c.open_errors.load(Relaxed),
                        read_errors: c.read_errors.load(Relaxed),
                        extents_read: c.extents_read.load(Relaxed),
                        pages_lost: c.pages_lost.load(Relaxed),
                        samples_lost: c.samples_lost.load(Relaxed),
                        writer: lock(&tier.queue).state(),
                        dirty_bytes: tier.dirty_bytes().load(Relaxed),
                        collection_waits: c.collection_waits.load(Relaxed),
                        writer_panics: c.writer_panics.load(Relaxed),
                        duplicate_collectors: c.duplicate_collectors.load(Relaxed),
                        files_created: c.files_created.load(Relaxed),
                        files_deleted: c.files_deleted.load(Relaxed),
                        files: tier.files().len() as u64,
                    }
                })
                .collect(),
        }
    }

    /// Stores all samples and ends the threads. Collectors that still exist store nothing more; queries still work.
    ///
    /// A disk that refuses the samples gets three attempts. One that does not answer is waited for without end; see
    /// [`shutdown_within`](Self::shutdown_within).
    pub fn shutdown(&self) {
        self.stop(None, None);
    }

    /// As [`shutdown`](Self::shutdown), but it gives up after `limit`, and returns how many pages were not written. A thread
    /// that is stuck in the disk is left behind; it keeps the lock on the directory until it is free or the process ends.
    ///
    /// While another call stops the engine, or after it has, this one waits for its result, but not longer than `limit`. Then
    /// it returns how many pages are not written yet.
    pub fn shutdown_within(&self, limit: Duration) -> u64 {
        self.stop(Some(Instant::now() + limit), None)
    }

    /// As [`shutdown_within`](Self::shutdown_within), but it gives up earlier on a disk that takes nothing for `patience`. So
    /// `limit` can be all the time there is: only a disk that gets on takes it, when there is much to write.
    pub fn shutdown_while_writing(&self, patience: Duration, limit: Duration) -> u64 {
        self.stop(Some(Instant::now() + limit), Some(patience))
    }

    fn stop(&self, deadline: Option<Instant>, patience: Option<Duration>) -> u64 {
        let lost_before = self.pages_lost();
        let threads = {
            let mut threads = lock(&self.threads);
            if threads.is_some() {
                lock(&self.ending.0).lost_before = lost_before;
            }
            threads.take()
        };
        let Some(threads) = threads else {
            return self.wait_for_other_stop(deadline, patience);
        };
        let mut ended = Ended {
            ending: &self.ending,
            lost: 0,
        };
        let began = Instant::now();
        for tier in &self.tiers {
            tier.closing.store(true, Relaxed);
        }
        let mut total = 0;
        let mut given_up = 0;
        for tier in &self.tiers {
            total += lock(&tier.queue).unwritten();
            let (closed, left) = close_all(tier, deadline);
            total += closed + left;
            given_up += left;
            tier.stop_writer();
        }
        *lock(&self.stop.0) = true;
        self.stop.1.notify_all();
        if let Some(notifier) = &self.shared.notifier {
            notifier.stop();
        }
        let mut late = Vec::new();
        for (tier, writer) in self.tiers.iter().zip(threads.writers) {
            if tier.wait_for_end(deadline, patience) {
                // it does nothing more, but its end frees the lock on the directory
                join_until(writer, None);
            } else {
                late.push(tier.number);
                given_up += tier.abandon();
            }
        }
        // the other threads get no more time than the writers
        let deadline = match late.is_empty() {
            true => deadline,
            false => Some(Instant::now()),
        };
        if let Some(maintenance) = threads.maintenance {
            join_until(maintenance, deadline);
        }
        self.shared.builders.stop(deadline);
        self.shared.pool.stop(deadline);
        let given_up = given_up + self.pages_lost() - lost_before;
        ended.lost = given_up;
        if given_up > 0 {
            let seconds = began.elapsed().as_secs();
            let why = match late.is_empty() {
                true => "the disk refused them".to_owned(),
                false => format!("tiers {late:?} were not ready after {seconds} seconds"),
            };
            error!(
                "DBENGINE: the samples of {given_up} pages are lost, of {total} that were in memory at the end: {why}"
            );
        }
        given_up
    }

    fn pages_lost(&self) -> u64 {
        let lost = |tier: &Arc<TierState>| tier.counters.pages_lost.load(Relaxed);
        self.tiers.iter().map(lost).sum()
    }

    fn wait_for_other_stop(&self, deadline: Option<Instant>, patience: Option<Duration>) -> u64 {
        let in_time = |tier: &Arc<TierState>| tier.wait_for_end(deadline, patience);
        let is_ending = self.tiers.iter().all(in_time);
        let mut ending = lock(&self.ending.0);
        loop {
            if let Some(lost) = ending.lost {
                return lost;
            }
            let left = deadline.map(|at| at.saturating_duration_since(Instant::now()));
            if !is_ending || left.is_some_and(|left| left.is_zero()) {
                break;
            }
            ending = match left {
                Some(left) => sync::wait_for(&self.ending.1, ending, left),
                None => sync::wait(&self.ending.1, ending),
            };
        }
        let lost_before = ending.lost_before;
        drop(ending);
        let unwritten: u64 = self.tiers.iter().map(unwritten).sum();
        unwritten + self.pages_lost() - lost_before
    }
}

/// The pages of a tier that are not on disk, closed or not.
fn unwritten(tier: &Arc<TierState>) -> u64 {
    let mut open = 0;
    tier.registry.for_each(|entry| {
        let state = entry.state();
        open += u64::from(state.live().is_some_and(|live| live.hot.is_some()));
    });
    open + lock(&tier.queue).unwritten()
}

/// Closes the pages that a tier collects. Returns how many it has closed, and how many are left at the deadline.
fn close_all(tier: &Arc<TierState>, deadline: Option<Instant>) -> (u64, u64) {
    let (mut closed, mut left) = (0, 0);
    // `closing` is read under the lock of each metric, so nothing is collected behind this loop
    tier.registry.for_each(|entry| {
        let mut state = entry.state();
        if state.live().is_some_and(|live| live.hot.is_some()) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                left += 1;
                return;
            }
            closed += 1;
            let metric = MetricRef::new(tier, entry);
            TierState::close_page(&metric, &mut state);
            drop(state);
        }
    });
    (closed, left)
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Between two extents of a small daemon it is not worth it.
const BUILDERS_REST: Rest = Rest {
    after: Duration::from_secs(10),
    work: free_compressors,
};

/// Enough for any disk, together with what else the daemon does.
fn builder_threads() -> usize {
    thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8))
}

impl Shared {
    /// The clock, and the time since the engine was opened, which nobody can set.
    fn look(&self) -> Look {
        let uptime = self.opened.elapsed();
        #[cfg(test)]
        let uptime = uptime + Duration::from_secs(self.config.uptime.load(Relaxed));
        Look {
            uptime,
            clock: self.now_s(),
        }
    }

    /// The time by the clock of the engine.
    pub fn now_s(&self) -> Seconds {
        #[cfg(test)]
        if let now @ 1.. = self.config.clock.load(Relaxed) {
            return now;
        }
        now_s()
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
    static LIMIT: RateLimit = RateLimit::new(Duration::from_secs(10));
    if LIMIT.ready() {
        warn!("DBENGINE: a query goes on without some samples: {error}");
    }
}
