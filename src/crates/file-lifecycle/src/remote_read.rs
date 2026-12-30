//! Reading evicted files back from remote storage.
//!
//! The read-back side of the retention handoff: local retention may evict an
//! SFST once its catalog entry is confirmed on the remote, and a query that
//! needs the data fetches it back through here. [`RemoteRead::fetch`] is
//! signal-neutral: it takes the remote-only catalog entries a
//! [`crate::query::RemotePlan`] has selected, downloads their objects into
//! the process's shared download cache (`file_cache::FileCache`) and
//! returns them as `file_registry::SelectedFile`s (path = the cache pin's
//! path; summary = the catalog's stored one — `file-registry`'s
//! `selection.rs` documents the type), the entries it could not obtain, and
//! the pins that keep the downloaded files from being evicted while a query
//! reads them.
//!
//! One download cache serves every signal; otel-ledger opens it at
//! `{base_dir}/remote-read` and hands a clone to each signal's query
//! handler. Its contracts — whole-object fetches, all-or-nothing admission,
//! single flight, pin lifetime, degrade-on-failure — belong to the
//! file-cache crate (`file-cache/src/lib.rs`) and are not restated here.
//!
//! Lock discipline: callers snapshot under the registry read lock
//! (`Registry::remote_plan_input`), drop it, then plan and call
//! [`RemoteRead::fetch`] off it — the drop-the-lock-before-file-I/O model
//! the registry module docs carry. `fetch` itself holds no lock and touches
//! no registry state.
//!
//! Async context: [`RemoteRead::fetch`] runs on the async runtime; each
//! download is awaited network I/O, not a blocking call, and the cache's
//! durable write runs under `spawn_blocking` inside file-cache.
//! [`migrate_read_cache`] is blocking std-fs work, run once at startup.
//!
//! Downloads of a fetch are sequential unless the handle was made with
//! [`RemoteRead::with_downloads_at_once`], and each runs under its own
//! deadline (`download_deadline`): the storage client's retry layer alone can
//! spend minutes on one object, and a query should not wait that out. Every
//! object gets its own attempt: a failure of any kind — missing object,
//! storage error, timeout, size mismatch, failed cache write — costs only that
//! object, so the query still answers from the others. An object another query
//! is already downloading is awaited until that query finishes with it; if it
//! vanishes, the awaiter retries it as a fresh download, bounded by the
//! cache's retry limit, each attempt under its own deadline.
//!
//! The step before a fetch, [`RemoteRead::complete_plan`], is that of
//! [`crate::catalog_fetch`]: it downloads the catalogs that name the files.
//!
//! Consumers (grep-verified, all `otel-ledger/src/ledger/`): `pipeline.rs`
//! and `traces_pipeline.rs` build each signal's handler a `RemoteRead` when
//! remote storage is enabled; `rpc/logs/handler.rs`,
//! `rpc/logs/ops/fileset.rs` (in batches a share of the cache's size) and
//! `rpc/traces/sources.rs` call [`RemoteRead::fetch`] — the traces capture
//! also reads [`RemoteRead::cache`]'s capacity to bound planning via
//! `RemotePlanInput::plan_within` — and hold the returned pins across their
//! blocking query runs; `mod.rs` runs [`migrate_read_cache`] before opening
//! the cache; `rpc/traces/fixtures.rs` builds one over an `fs://` backend
//! in tests.

use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use file_cache::{CacheError, CachedFile, FileCache, Want};
use file_registry::SelectedFile;
use otel_catalog::CatalogEntry;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::catalog_fetch::CatalogFetch;
use crate::query::RemotePlanInput;
use crate::remote_keys::SFST_EXT;
use crate::storage::{OpendalStorage, Storage, StorageError};

/// Every download may take this long regardless of its size.
const DEADLINE_BASE: Duration = Duration::from_secs(30);
/// On top of the base, a download may take its size at this rate.
const DEADLINE_MIN_RATE_BYTES_PER_S: u64 = 1024 * 1024;
/// No download may take longer than this.
const DEADLINE_CAP: Duration = Duration::from_secs(300);

/// Pieces read at once by a handle and its clones: a wait on the network, not
/// work, so far more than there are processors.
const PIECES_AT_ONCE: usize = 256;

/// The deadline of one object's download: 30 s plus its size at 1 MiB/s,
/// capped at 5 minutes.
pub(crate) fn download_deadline(size: u64) -> Duration {
    let transfer = Duration::from_secs(size.div_ceil(DEADLINE_MIN_RATE_BYTES_PER_S));
    DEADLINE_BASE.saturating_add(transfer).min(DEADLINE_CAP)
}

/// The outcome of one [`RemoteRead::fetch`].
pub struct RemoteFetch {
    /// The entries obtained, in request order, as
    /// `file_registry::SelectedFile`s: identity and summary from the
    /// catalog entry, path = the cache pin's path (that type's remote-origin
    /// contract, documented in `file-registry`'s `selection.rs`).
    pub files: Vec<SelectedFile>,
    /// The requested entries that could not be obtained: the download
    /// failed or timed out, the object's size mismatched its catalog entry,
    /// the cache could not store it, or the cache gave up on it after its
    /// bounded retries. In request order.
    pub failed: Vec<CatalogEntry>,
    /// Pins keeping `files` in the cache, one per file in `files`. Hold
    /// them until every file has been read; dropping them lets the cache
    /// evict the files.
    pub pins: Vec<CachedFile>,
    pub downloads: Downloads,
}

/// The downloads a fetch made; what the cache held is none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Downloads {
    pub made: usize,
    /// Of `made`, those that ran out of their time.
    pub timed_out: usize,
    /// The store hung, and the fetch did not ask for the rest.
    pub stopped: bool,
}

impl Downloads {
    /// The store hung at the end: the same again would too.
    pub fn hung(&self) -> bool {
        self.stopped || self.made > 0 && self.timed_out == self.made
    }
}

/// Why [`RemoteRead::read_pieces`] failed.
#[derive(Debug)]
pub struct PiecesError {
    /// For the journal; without credentials.
    pub text: String,
    /// The store does not answer, or says that it cannot now: another object
    /// would fare the same.
    pub unavailable: bool,
}

/// The query path's handle to remote storage: the storage client and the
/// download cache that materializes evicted files back to local disk. Cheap
/// to clone (both halves are `Arc`-backed); generic over [`Storage`] so
/// tests can drive a mock.
#[derive(Clone)]
pub struct RemoteRead<S: Storage = OpendalStorage> {
    storage: S,
    cache: FileCache,
    /// The downloads the handle and its clones may run at once, and how many
    /// those are; `None`: each fetch downloads one object at a time.
    downloads: Option<(Arc<Semaphore>, usize)>,
    /// The pieces the handle and its clones may read at once.
    pieces: Arc<Semaphore>,
    /// `None`: catalogs that only the remote has are not downloaded.
    catalogs: Option<CatalogFetch<S>>,
}

impl<S: Storage> RemoteRead<S> {
    pub fn new(storage: S, cache: FileCache) -> Self {
        Self {
            storage,
            cache,
            downloads: None,
            pieces: Arc::new(Semaphore::new(PIECES_AT_ONCE)),
            catalogs: None,
        }
    }

    /// The handle with the downloads of catalogs that
    /// [`complete_plan`](Self::complete_plan) makes.
    pub fn with_catalogs(mut self, catalogs: CatalogFetch<S>) -> Self {
        self.catalogs = Some(catalogs);
        self
    }

    /// Get the catalogs that a plan needs and only the remote has, before
    /// [`RemotePlanInput::plan`] reads them ([`CatalogFetch::complete`]).
    pub async fn complete_plan(
        &self,
        input: RemotePlanInput,
        cancel: &CancellationToken,
    ) -> RemotePlanInput {
        match &self.catalogs {
            Some(catalogs) => catalogs.complete(input, cancel).await,
            None => input,
        }
    }

    /// The handle with up to `at_once` downloads together, over every fetch
    /// of it and of its clones: an object is whole in memory until it is
    /// written, so the limit is on all of them and not per fetch.
    ///
    /// A fetch of such a handle stops at a store that hangs: once as many of
    /// its downloads in a row as may run at once ran out of their time, it
    /// fails the rest without asking for them.
    pub fn with_downloads_at_once(mut self, at_once: usize) -> Self {
        let at_once = at_once.max(1);
        self.downloads = Some((Arc::new(Semaphore::new(at_once)), at_once));
        self
    }

    /// The download cache (its capacity is the largest remote footprint one
    /// query can have — all-or-nothing admission — which the traces caller
    /// reads to bound planning via `RemotePlanInput::plan_within`).
    pub fn cache(&self) -> &FileCache {
        &self.cache
    }

    /// Whether the download cache holds the whole file of `entry`.
    pub fn is_cached(&self, entry: &CatalogEntry) -> bool {
        self.cache.is_cached(&entry.id.to_filename(SFST_EXT))
    }

    /// Read the pieces `ranges` of the object of `entry`, together, each with
    /// its start; the download cache is not involved. The ranges MUST lie
    /// within the entry's size. Each piece has the time that a download of its
    /// size has; the error is that of the first that failed.
    pub async fn read_pieces(
        &self,
        entry: &CatalogEntry,
        ranges: Vec<Range<usize>>,
    ) -> Result<Vec<(usize, Vec<u8>)>, PiecesError> {
        let reads = ranges.into_iter().map(|range| async move {
            // The semaphore is never closed.
            let _permit = self.pieces.acquire().await.ok();
            let bytes = range.start as u64..range.end as u64;
            let deadline = download_deadline(range.len() as u64);
            let read = self.storage.read_range(&entry.remote_key, bytes);
            match tokio::time::timeout(deadline, read).await {
                Ok(Ok(bytes)) => Ok((range.start, bytes)),
                Ok(Err(e)) => Err(PiecesError {
                    text: e.to_string(),
                    unavailable: matches!(e, StorageError::Unavailable(_)),
                }),
                Err(_) => Err(PiecesError {
                    text: format!("not read within {} s", deadline.as_secs()),
                    unavailable: true,
                }),
            }
        });
        futures::future::try_join_all(reads).await
    }

    /// Materialize `entries` in the download cache and return the obtained
    /// files with their pins. The cache key is the entry's `FileId`
    /// data-file name with the `SFST_EXT` extension, so entries naming the
    /// same file are fetched once.
    ///
    /// `progress` ticks once per planned download, completed or failed; a
    /// cache hit downloads nothing and does not tick — the filename
    /// identifies immutable content, so a hit is served as-is (see the
    /// file-cache crate docs) — so a caller sizing its total by
    /// `entries.len()` gets an upper bound.
    ///
    /// Per-entry failures are reported in [`RemoteFetch::failed`]. The only
    /// errors are query-wide: `CacheError::TooLarge` (the planned files'
    /// total size exceeds the cache), `CacheError::EvictionFailed` (the
    /// cache directory cannot free room) and `CacheError::Cancelled`.
    ///
    /// Called off the registry read lock: the entries come from a remote
    /// plan built after the snapshot dropped the lock
    /// (`Registry::remote_plan_input` → `RemotePlan`, per the registry
    /// module docs' lock model). `fetch` itself holds no lock and touches
    /// no registry state.
    pub async fn fetch(
        &self,
        entries: Vec<CatalogEntry>,
        cancel: &CancellationToken,
        progress: Arc<AtomicUsize>,
    ) -> Result<RemoteFetch, CacheError> {
        let mut seen: HashSet<String> = HashSet::with_capacity(entries.len());
        let mut planned: Vec<(String, CatalogEntry)> = Vec::with_capacity(entries.len());
        for entry in entries {
            let filename = entry.id.to_filename(SFST_EXT);
            if seen.insert(filename.clone()) {
                planned.push((filename, entry));
            }
        }
        let wants: Vec<Want> = planned
            .iter()
            .map(|(filename, entry)| Want {
                filename: filename.clone(),
                size: entry.size.as_u64(),
            })
            .collect();
        let objects: HashMap<&str, (&str, u64)> = planned
            .iter()
            .map(|(filename, entry)| {
                (
                    filename.as_str(),
                    (entry.remote_key.as_str(), entry.size.as_u64()),
                )
            })
            .collect();

        let (downloads, stop_after) = match &self.downloads {
            Some((downloads, at_once)) => (Arc::clone(downloads), *at_once),
            None => (Arc::new(Semaphore::new(1)), usize::MAX),
        };
        let (made, timed_out) = (AtomicUsize::new(0), AtomicUsize::new(0));
        // Time-outs since a download last ended otherwise.
        let in_a_row = AtomicUsize::new(0);
        let stopped = AtomicBool::new(false);
        let pins = self
            .cache
            .acquire_with(
                &wants,
                &downloads,
                |filename| {
                    let object = objects.get(filename).copied();
                    // Captured by reference: `Storage` has no `Clone`
                    // bound, and the future lives only for this call.
                    let (storage, progress) = (&self.storage, &progress);
                    let (made, timed_out) = (&made, &timed_out);
                    let (in_a_row, stopped) = (&in_a_row, &stopped);
                    async move {
                        if in_a_row.load(Ordering::Relaxed) >= stop_after {
                            stopped.store(true, Ordering::Relaxed);
                            progress.fetch_add(1, Ordering::Relaxed);
                            return Err(anyhow::anyhow!("not asked for: the store hangs"));
                        }
                        // Unreachable arm: the cache only invokes this closure
                        // for names this call planned, and all of them are in
                        // `objects`.
                        let result = match object {
                            Some((key, size)) => {
                                download(storage, key, size, timed_out, in_a_row).await
                            }
                            None => Err(anyhow::anyhow!("no remote key for cache entry")),
                        };
                        made.fetch_add(1, Ordering::Relaxed);
                        progress.fetch_add(1, Ordering::Relaxed);
                        result
                    }
                },
                cancel,
            )
            .await?;

        // The pins come back unordered; correlate by filename and rebuild
        // `files` in request order, leaving each failed entry without a
        // pin.
        let cached: HashMap<&str, &CachedFile> =
            pins.iter().map(|pin| (pin.filename(), pin)).collect();
        let mut files = Vec::with_capacity(pins.len());
        let mut failed = Vec::new();
        for (filename, entry) in &planned {
            match cached.get(filename.as_str()) {
                Some(pin) => files.push(SelectedFile {
                    id: entry.id,
                    summary: entry.summary(),
                    path: pin.path().to_path_buf(),
                }),
                None => failed.push(entry.clone()),
            }
        }
        Ok(RemoteFetch {
            files,
            failed,
            pins,
            downloads: Downloads {
                made: made.into_inner(),
                timed_out: timed_out.into_inner(),
                stopped: stopped.into_inner(),
            },
        })
    }
}

/// Download one object under its deadline. `size` is the catalog's declared
/// size and only sets the deadline — the cache separately checks the
/// returned byte count against `Want::size`. One that runs out of its time is
/// counted in `timed_out` and in `in_a_row`, which any other end sets to 0.
async fn download<S: Storage>(
    storage: &S,
    key: &str,
    size: u64,
    timed_out: &AtomicUsize,
    in_a_row: &AtomicUsize,
) -> anyhow::Result<Vec<u8>> {
    let deadline = download_deadline(size);
    match tokio::time::timeout(deadline, storage.read(key)).await {
        Ok(read) => {
            in_a_row.store(0, Ordering::Relaxed);
            read.map_err(|e| read_error_to_anyhow(key, e))
        }
        Err(_) => {
            in_a_row.fetch_add(1, Ordering::Relaxed);
            timed_out.fetch_add(1, Ordering::Relaxed);
            Err(anyhow::anyhow!(
                "remote read of {key} timed out after {} s",
                deadline.as_secs()
            ))
        }
    }
}

/// Convert a remote-read failure into the `anyhow::Error` handed to the
/// file-cache — which logs it verbatim with `{e:#}`.
///
/// MUST flatten through `StorageError`'s `Display`, never extract the raw
/// inner error: `Display` renders the full source chain with URL query
/// strings redacted (`crate::redact`), and a raw chain would put request
/// credentials in the journal (AWS carries the STS web-identity JWT and
/// request signatures in URL queries). Nothing is lost by flattening —
/// `Display` already carries every chain level as text.
fn read_error_to_anyhow(key: &str, e: StorageError) -> anyhow::Error {
    match e {
        StorageError::NotFound => anyhow::anyhow!("remote object not found: {key}"),
        other => anyhow::anyhow!("remote read failed for {key}: {other}"),
    }
}

/// Move the download cache an earlier version kept at `old` (the logs-only
/// `{base_dir}/logs/remote-read`) to `new` (the shared `{base_dir}/remote-read`),
/// before the cache at `new` is opened. Never fails: every problem is logged
/// and the cache starts from whatever `new` holds (it is only a cache).
///
/// - `old` absent: nothing to do.
/// - `old` a symlink to a directory and `new` absent: `new` becomes a symlink to
///   the directory `old` resolves to (the disk the operator chose; moving a
///   relative link would change its target) and the old link is removed. Any
///   other symlink (dangling, non-directory target, `new` present,
///   non-Unix): only the link is removed.
/// - `old` not a directory: logged and left.
/// - `new` absent: `old` is renamed to `new`.
/// - `new` present, or the rename failed (another filesystem, permissions, a
///   mount point): `old`'s cached files and interrupted writes are removed,
///   then `old` itself when empty; anything else is logged and left.
pub fn migrate_read_cache(old: &Path, new: &Path) {
    migrate_read_cache_with(old, new, |from, to| std::fs::rename(from, to));
}

fn migrate_read_cache_with(
    old: &Path,
    new: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) {
    let old_meta = match std::fs::symlink_metadata(old) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!(
                "remote-read cache migration: cannot inspect {}: {e}; left in place",
                old.display()
            );
            return;
        }
    };
    // Anything other than a clean "absent" counts as present: never rename
    // over something that may exist.
    let new_absent = matches!(
        std::fs::symlink_metadata(new),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    );
    if old_meta.file_type().is_symlink() {
        migrate_symlink(old, new, new_absent);
        return;
    }
    if !old_meta.is_dir() {
        tracing::warn!(
            "remote-read cache migration: {} is not a directory; left in place",
            old.display()
        );
        return;
    }
    if new_absent {
        match rename(old, new) {
            Ok(()) => {
                tracing::info!(
                    "remote-read cache moved from {} to {}",
                    old.display(),
                    new.display()
                );
                return;
            }
            Err(e) => tracing::warn!(
                "remote-read cache migration: cannot move {} to {}: {e}; removing the old cache",
                old.display(),
                new.display()
            ),
        }
    }
    remove_old_cache(old);
}

/// The old cache location is a symlink: keep pointing at the operator's
/// directory from the new location when possible, and drop the old link.
fn migrate_symlink(old: &Path, new: &Path, new_absent: bool) {
    let target = std::fs::canonicalize(old);
    #[cfg(unix)]
    if new_absent
        && let Ok(target) = &target
        && target.is_dir()
    {
        match std::os::unix::fs::symlink(target, new) {
            Ok(()) => {
                if let Err(e) = std::fs::remove_file(old) {
                    tracing::warn!(
                        "remote-read cache migration: cannot remove the old link {}: {e}",
                        old.display()
                    );
                }
                tracing::info!(
                    "remote-read cache link moved from {} to {} (pointing to {})",
                    old.display(),
                    new.display(),
                    target.display()
                );
                return;
            }
            Err(e) => tracing::warn!(
                "remote-read cache migration: cannot create {} as a link to {}: {e}",
                new.display(),
                target.display()
            ),
        }
    }
    #[cfg(not(unix))]
    let _ = new_absent;
    let target = match &target {
        Ok(target) => target.display().to_string(),
        Err(e) => format!("an unresolvable target ({e})"),
    };
    match std::fs::remove_file(old) {
        Ok(()) => tracing::info!(
            "remote-read cache migration: removed the old link {} (it pointed to {target})",
            old.display()
        ),
        Err(e) => tracing::warn!(
            "remote-read cache migration: cannot remove the old link {} (pointing to {target}): {e}",
            old.display()
        ),
    }
}

/// Remove the old cache's own files — cached downloads and interrupted
/// writes — then the directory if nothing else is in it.
fn remove_old_cache(old: &Path) {
    let entries = match std::fs::read_dir(old) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(
                "remote-read cache migration: cannot read {}: {e}; left in place",
                old.display()
            );
            return;
        }
    };
    let mut kept: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_cache_file = entry.file_type().is_ok_and(|t| t.is_file())
            && (file_registry::durable::is_tmp(&path)
                || file_registry::FileDir::parse(&path, SFST_EXT).is_some());
        if !is_cache_file {
            kept.push(path);
            continue;
        }
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::warn!(
                "remote-read cache migration: cannot remove {}: {e}",
                path.display()
            );
            kept.push(path);
        }
    }
    if !kept.is_empty() {
        tracing::warn!(
            "remote-read cache migration: left {} in place; it holds entries the cache did not write: {kept:?}",
            old.display()
        );
        return;
    }
    match std::fs::remove_dir(old) {
        Ok(()) => tracing::info!(
            "remote-read cache migration: removed the old cache {}",
            old.display()
        ),
        Err(e) => tracing::warn!(
            "remote-read cache migration: cannot remove {}: {e}",
            old.display()
        ),
    }
}

#[cfg(test)]
mod tests;
