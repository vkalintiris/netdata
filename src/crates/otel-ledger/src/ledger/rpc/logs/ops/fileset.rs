//! The file set of a call, fed from the registries: what the operations
//! call before they read anything.
//!
//! Two steps, so that a call chooses its files before it pays for them:
//!
//! 1. [`FileSets::describe`]: every file of a tenant overlapping a window,
//!    narrowed by the conditions on the service name and namespace (a file
//!    holds one stream), as [`sfsq::logs::FileDesc`]s: sealed files and
//!    write-ahead files from the registries under a brief read lock, files
//!    only in remote storage from the catalogs read after it. Nothing is
//!    opened, downloaded or indexed.
//! 2. [`FileSets::open`]: the files a call takes
//!    ([`sfsq::logs::select_newest`]) made readable: a write-ahead file
//!    resolved into its indexed chunks (through the chunk cache the
//!    existing request shares) and its tail, a remote file fetched (or
//!    not, by the caller's policy). What cannot be made readable is said
//!    per file, never dropped silently.
//!
//! The download cache admits the files of one `open` all together or not at
//! all, so a call that fetches opens its files in the parts
//! [`FileSets::batches`] cuts: it can read more remote files than the cache
//! holds.
//!
//! The existing request's snapshot (`super::super::handler`) is not used:
//! it drops what these steps need (a file's size, a write-ahead file's
//! record-time range and stream, the full file identity of a chunk). The
//! registry rules are the same: a sealed file wins over the write-ahead file
//! of the same identity and sequence, and a write-ahead file without a
//! durable prefix is never read.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use file_lifecycle::chunk::ChunkCache;
use file_lifecycle::registry::{TenantRegistries, WalDesc};
use file_lifecycle::remote_read::{Downloads, RemoteRead};
use otel_catalog::CatalogEntry;
use otel_logs_identity::ServiceStream;
use tokio::sync::{RwLock, Semaphore};
use tokio_util::sync::CancellationToken;

use super::pieces;
use super::wire::{SERVICE_NAME, SERVICE_NAMESPACE};
use crate::ledger::wal_prefix::{ChunkIndexFn, index_chunk, index_permit};

const NS_PER_S: u64 = 1_000_000_000;

/// The share of the download cache one batch of remote files may take, as a
/// divisor: the batches of four calls fit together.
const BATCH_SHARE: u64 = 4;

/// Downloads running at once over every call of the operations. Each holds
/// its file whole in memory.
const DOWNLOADS_AT_ONCE: usize = 4;

/// How long the second attempt of [`FileSets::open`] may take to fetch its
/// files. It holds the files of the first attempt in the download cache, so
/// two such calls could wait for each other's room for ever.
const FETCH_WHILE_HOLDING: Duration = Duration::from_secs(30);

/// The remote file `file` as one that could not be read from the store.
pub(super) fn not_downloaded(file: usize) -> Unread {
    Unread {
        file,
        reason: UnreadReason::RemoteUnavailable("the download failed".to_string()),
    }
}

/// The remote files of a window that a call may miss without knowing which.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Unlisted {
    /// Catalogs of remote files that could not be read.
    pub(crate) catalogs: u64,
    /// Which catalogs the remote has is not known yet.
    pub(crate) no_list: bool,
}

impl Unlisted {
    /// Whether the call may miss any.
    pub(crate) fn any(&self) -> bool {
        self.catalogs > 0 || self.no_list
    }

    /// What to say of the window.
    pub(crate) fn detail(&self) -> String {
        match self {
            Self { no_list: true, .. } => {
                "the list of the files in remote storage is not known yet".to_string()
            }
            Self { catalogs, .. } => format!(
                "{catalogs} catalog(s) of remote files could not be read; the files they list \
                 are unknown"
            ),
        }
    }

    /// The file `file`, no longer local, as one that may be among them.
    fn unread(&self, file: usize) -> Unread {
        let why = match self.no_list {
            true => "the list of the files in remote storage is not known yet",
            false => "a catalog of remote files could not be read",
        };
        Unread {
            file,
            reason: UnreadReason::RemoteUnavailable(format!("no longer local, and {why}")),
        }
    }
}

/// Which part of a stream a condition is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamPart {
    Name,
    Namespace,
}

/// The conditions of a query that choose files: `in` and `not_in` on the
/// service name and namespace. Other conditions on them are evaluated on
/// the records and choose nothing here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StreamFilter {
    conditions: Vec<(StreamPart, bool, Vec<Option<String>>)>,
}

impl StreamFilter {
    pub(crate) fn from_conditions(conditions: &[sfsq::logs::Condition]) -> Self {
        let mut out = Vec::new();
        for c in conditions {
            let part = match c.key.as_str() {
                SERVICE_NAME => StreamPart::Name,
                SERVICE_NAMESPACE => StreamPart::Namespace,
                _ => continue,
            };
            match &c.operator {
                sfsq::logs::Operator::In(values) => out.push((part, false, values.clone())),
                sfsq::logs::Operator::NotIn(values) => out.push((part, true, values.clone())),
                _ => {}
            }
        }
        Self { conditions: out }
    }

    /// Whether a file of `stream` can hold a record the conditions select.
    ///
    /// A file whose stream names a service holds only records with that
    /// value. A file of the stream without a name (absent and empty are one
    /// stream) can hold records without the attribute, with it empty, or
    /// with a value that is not a string (a stream is named by a string
    /// only), so no condition rules it out.
    pub(crate) fn admits(&self, stream: &ServiceStream) -> bool {
        for (part, negated, values) in &self.conditions {
            let value = match part {
                StreamPart::Name => &stream.name,
                StreamPart::Namespace => &stream.namespace,
            };
            if value.is_empty() {
                continue;
            }
            let listed = values.iter().any(|v| v.as_deref() == Some(value.as_str()));
            if listed == *negated {
                return false;
            }
        }
        true
    }
}

/// Where a described file's bytes are.
#[derive(Debug)]
enum Origin {
    Sealed {
        path: PathBuf,
        summary: sfst::Summary,
    },
    Wal(WalDesc),
    Remote(CatalogEntry),
}

/// The files of a window, described.
#[derive(Debug)]
pub(crate) struct WindowFiles {
    /// The tenant they were described for: a file that changed stage is
    /// looked up again under it.
    tenant: file_registry::TenantId,
    /// What [`sfsq::logs::select_newest`] chooses from.
    pub(crate) files: Vec<sfsq::logs::FileDesc>,
    /// The stream of each file, parallel to `files`.
    pub(crate) streams: Vec<ServiceStream>,
    origins: Vec<Origin>,
    /// With any, every part of the window may miss remote data.
    pub(crate) unlisted: Unlisted,
}

/// A file a call took but could not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unread {
    /// The index of the file in [`WindowFiles::files`].
    pub(crate) file: usize,
    pub(crate) reason: UnreadReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UnreadReason {
    /// The file failed: a write-ahead file whose chunks would not index or
    /// whose prefix would not scan.
    Failed(String),
    /// A remote file not fetched: by policy, or its download failed.
    RemoteUnavailable(String),
}

/// The files a call took, readable.
pub(crate) struct Opened {
    /// The readable files, in the order taken, each with the index of its
    /// description.
    pub(crate) files: Vec<(usize, sfsq::logs::FileSource)>,
    pub(crate) unread: Vec<Unread>,
    /// Of `files`, those read by pieces, with their catalog entries.
    pub(crate) by_pieces: Vec<(usize, CatalogEntry)>,
    /// Files that left the registries since they were described (retention):
    /// their records no longer exist, so they are no issue.
    pub(crate) gone: Vec<usize>,
    /// Keep the fetched remote files in the download cache: hold them
    /// until the files are read.
    pub(crate) pins: Vec<file_cache::CachedFile>,
    /// What was downloaded for them.
    pub(crate) downloads: Downloads,
}

/// One attempt of [`FileSets::open`].
struct OpenOnce {
    files: Vec<(usize, sfsq::logs::FileSource)>,
    unread: Vec<Unread>,
    retry: Vec<Unread>,
    by_pieces: Vec<(usize, CatalogEntry)>,
    pins: Vec<file_cache::CachedFile>,
    downloads: Downloads,
}

/// What [`FileSets::open`] does with the remote files a call took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemotePolicy {
    /// Whole files, through the download cache.
    Fetch,
    /// Those the download cache holds are read from it, the others by pieces,
    /// of which none is fetched yet ([`pieces::RemotePieces`]).
    Pieces,
    /// The store did not answer this call: only those the download cache holds.
    Cached,
    Skip,
}

/// Why a file set could not be built at all.
#[derive(Debug)]
pub(crate) enum FileSetError {
    Planning(tokio::task::JoinError),
    EvictionFailed,
}

impl std::fmt::Display for FileSetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileSetError::Planning(e) => write!(f, "the remote planning task failed: {e}"),
            FileSetError::EvictionFailed => f.write_str(
                "the remote-read cache directory is unwritable (eviction failed); check its \
                 permissions and free space",
            ),
        }
    }
}

/// Tests: a change made to the registries between a call's `describe` and
/// its `open`.
#[cfg(test)]
pub(crate) type BetweenHook = Box<dyn FnOnce(&mut TenantRegistries) + Send>;

/// The registries and caches the file sets are built from; one per handler.
pub(crate) struct FileSets {
    registries: Arc<RwLock<TenantRegistries>>,
    chunk_cache: Arc<ChunkCache>,
    /// Minimum records per chunk: the existing request's, so both find the
    /// same chunks in the cache.
    min_entries: u64,
    pub(super) remote: Option<RemoteRead>,
    /// How much of a file read by pieces is fetched first.
    pub(super) first_piece: usize,
    index_range: ChunkIndexFn,
    /// Chunk indexing is CPU-bound work on the blocking pool: one permit per
    /// CPU, shared by every call of the operations.
    index_permits: Arc<Semaphore>,
    #[cfg(test)]
    between: std::sync::Mutex<Option<BetweenHook>>,
    /// Tests: the pieces asked of the remote store.
    #[cfg(test)]
    pieces_read: std::sync::atomic::AtomicUsize,
}

impl FileSets {
    pub(crate) fn new(
        registries: Arc<RwLock<TenantRegistries>>,
        chunk_cache: Arc<ChunkCache>,
        min_entries: u64,
        remote: Option<RemoteRead>,
    ) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        Self {
            registries,
            chunk_cache,
            min_entries,
            remote: remote.map(|read| read.with_downloads_at_once(DOWNLOADS_AT_ONCE)),
            first_piece: pieces::FIRST_PIECE,
            index_range: ng_index::index_logs_range,
            index_permits: Arc::new(Semaphore::new(cpus)),
            #[cfg(test)]
            between: std::sync::Mutex::new(None),
            #[cfg(test)]
            pieces_read: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Tests: run `hook` on the registries at the start of the next `open`.
    #[cfg(test)]
    pub(crate) fn between_describe_and_open(&self, hook: BetweenHook) {
        *self.between.lock().unwrap() = Some(hook);
    }

    /// Every file of `tenant` overlapping `window` that `streams` admits.
    /// Reads the catalogs of remote files (off the registry lock) when
    /// remote storage is on, after a download of those of the window that only
    /// the remote has, whatever the call's [`RemotePolicy`]; opens nothing
    /// else. A cancelled call returns without the downloads; the caller is
    /// about to discard it.
    pub(crate) async fn describe(
        &self,
        tenant: &file_registry::TenantId,
        window: Range<u32>,
        streams: &StreamFilter,
        cancel: &CancellationToken,
    ) -> Result<WindowFiles, FileSetError> {
        let query = file_registry::Query {
            time_range: window,
            partition_keys: Vec::new(),
        };
        let mut set = WindowFiles {
            tenant: tenant.clone(),
            files: Vec::new(),
            streams: Vec::new(),
            origins: Vec::new(),
            unlisted: Unlisted::default(),
        };
        let remote_input = {
            let guard = self.registries.read().await;
            if let Some(registry) = guard.tenants.get(tenant) {
                let mut sealed: HashSet<file_registry::SeqKey> = HashSet::new();
                for f in registry.sfst.candidates(&query) {
                    sealed.insert(file_registry::SeqKey::from(&f.id));
                    let stream =
                        otel_logs_identity::decode_content_meta_or_empty(&f.summary.content_meta);
                    if !streams.admits(&stream) {
                        continue;
                    }
                    set.push(
                        sfsq::logs::FileDesc {
                            id: f.id,
                            min_s: f.summary.min_timestamp_s,
                            max_s: f.summary.max_timestamp_s,
                            kind: sfsq::logs::FileKind::Sealed,
                        },
                        stream,
                        Origin::Sealed {
                            path: registry.sfst.file_path(f.id),
                            summary: f.summary.clone(),
                        },
                    );
                }
                for f in registry.wal.candidates(&query) {
                    let durable = f.valid_up_to.as_u64();
                    if sealed.contains(&file_registry::SeqKey::from(&f.id)) || durable == 0 {
                        continue;
                    }
                    let stream = otel_logs_identity::decode_content_meta_or_empty(&f.content_meta);
                    if !streams.admits(&stream) {
                        continue;
                    }
                    let (min_ns, max_ns) =
                        (f.min_timestamp_ns.as_u64(), f.max_timestamp_ns.as_u64());
                    set.push(
                        sfsq::logs::FileDesc {
                            id: f.id,
                            min_s: seconds(min_ns),
                            max_s: seconds(max_ns),
                            kind: sfsq::logs::FileKind::Wal,
                        },
                        stream,
                        Origin::Wal(WalDesc {
                            id: f.id,
                            path: registry.wal.file_path(f.id),
                            valid_up_to: durable,
                        }),
                    );
                }
            }
            self.remote
                .is_some()
                .then(|| guard.remote_plan_input(tenant, std::slice::from_ref(&query)))
        };

        if let (Some(remote), Some(input)) = (&self.remote, remote_input) {
            let input = remote.complete_plan(input, cancel).await;
            let plan = tokio::task::spawn_blocking(move || input.plan())
                .await
                .map_err(FileSetError::Planning)?;
            set.unlisted = Unlisted {
                catalogs: plan.unreadable.len() as u64,
                no_list: plan.not_listed,
            };
            for entry in plan.per_range.into_iter().flatten() {
                let stream = otel_logs_identity::decode_content_meta_or_empty(&entry.content_meta);
                if !streams.admits(&stream) {
                    continue;
                }
                set.push(
                    sfsq::logs::FileDesc {
                        id: entry.id,
                        min_s: entry.min_timestamp_s,
                        max_s: entry.max_timestamp_s,
                        kind: sfsq::logs::FileKind::Remote,
                    },
                    stream,
                    Origin::Remote(entry),
                );
            }
        }
        Ok(set)
    }

    /// Tests: how much of a file read by pieces is fetched first.
    #[cfg(test)]
    pub(crate) fn with_first_piece(mut self, bytes: usize) -> Self {
        self.first_piece = bytes;
        self
    }

    #[cfg(test)]
    pub(crate) fn pieces_read(&self) -> usize {
        self.pieces_read.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn count_pieces(&self, wants: &[(usize, Vec<Range<usize>>)]) {
        let pieces = wants.iter().map(|(_, want)| want.len()).sum();
        self.pieces_read
            .fetch_add(pieces, std::sync::atomic::Ordering::Relaxed);
    }

    /// `taken` in its order, cut into the parts a call opens one after
    /// another. The remote files of a part take at most a share of the
    /// download cache ([`BATCH_SHARE`]), or are one larger file; those read by
    /// pieces take no part of it.
    pub(crate) fn batches<'t>(
        &self,
        set: &WindowFiles,
        taken: &'t [usize],
        remote: RemotePolicy,
    ) -> Vec<&'t [usize]> {
        let (Some(read), RemotePolicy::Fetch) = (&self.remote, remote) else {
            return vec![taken];
        };
        let share = read.cache().capacity() / BATCH_SHARE;
        let mut batches = Vec::new();
        let mut start = 0;
        let mut used = 0u64;
        for (k, &i) in taken.iter().enumerate() {
            let Origin::Remote(entry) = &set.origins[i] else {
                continue;
            };
            let size = entry.size.as_u64();
            if used > 0 && used.saturating_add(size) > share {
                batches.push(&taken[start..k]);
                start = k;
                used = 0;
            }
            used = used.saturating_add(size);
        }
        batches.push(&taken[start..]);
        batches
    }

    /// Make the files at `taken` (indices into `set.files`) readable, in
    /// that order. A cancelled call returns what it had made readable; the
    /// caller is about to discard it.
    ///
    /// A file that cannot be opened as it was described (a write-ahead file
    /// sealed and unlinked since, a sealed file removed by retention or
    /// evicted to remote storage, a remote file no longer stored) is looked
    /// up again by its identity, once, and opened in its current form: its
    /// records and their identities are the same at every stage, so the call
    /// reads each of them once, under the file's description. A file no
    /// longer registered is `gone`, unless it may be among the remote files that
    /// are not known; that one and one still registered that cannot be read are
    /// `unread`. A write-ahead file's tail is opened here, so an
    /// unlink after `open` cannot fail its read.
    pub(crate) async fn open(
        &self,
        set: &WindowFiles,
        taken: &[usize],
        remote: RemotePolicy,
        cancel: &CancellationToken,
    ) -> Result<Opened, FileSetError> {
        #[cfg(test)]
        {
            let hook = self.between.lock().unwrap().take();
            if let Some(hook) = hook {
                hook(&mut *self.registries.write().await);
            }
        }

        let first = self.open_once(set, taken, remote, None, cancel).await?;
        let mut files = first.files;
        let mut unread = first.unread;
        let mut by_pieces = first.by_pieces;
        let mut pins = first.pins;
        if first.retry.is_empty() || cancel.is_cancelled() {
            unread.extend(first.retry);
            unread.sort_by_key(|u| u.file);
            return Ok(Opened {
                files,
                unread,
                by_pieces,
                gone: Vec::new(),
                pins,
                downloads: first.downloads,
            });
        }

        // Look the files up again, as they are now, over the seconds they
        // span; then open each current form once.
        let mut start = u32::MAX;
        let mut end = 0;
        for u in &first.retry {
            start = start.min(set.files[u.file].min_s);
            end = end.max(set.files[u.file].max_s.saturating_add(1));
        }
        let now = self
            .describe(&set.tenant, start..end, &StreamFilter::default(), cancel)
            .await?;
        let mut gone = Vec::new();
        let mut again = Vec::new();
        let mut original_of = HashMap::new();
        for u in first.retry {
            match now.files.iter().position(|f| f.id == set.files[u.file].id) {
                Some(j) => {
                    again.push(j);
                    original_of.insert(j, u);
                }
                None if now.unlisted.any() => unread.push(now.unlisted.unread(u.file)),
                None => gone.push(u.file),
            }
        }
        let limit = (!pins.is_empty()).then_some(FETCH_WHILE_HOLDING);
        let second = self.open_once(&now, &again, remote, limit, cancel).await?;
        for (j, mut source) in second.files {
            let u = &original_of[&j];
            source.file = set.files[u.file].clone();
            files.push((u.file, source));
        }
        for (j, entry) in second.by_pieces {
            by_pieces.push((original_of[&j].file, entry));
        }
        for failed in second.unread.into_iter().chain(second.retry) {
            unread.push(Unread {
                file: original_of[&failed.file].file,
                reason: failed.reason,
            });
        }
        pins.extend(second.pins);

        // In the order taken, as a first open gives them.
        let mut position = HashMap::new();
        for (k, &i) in taken.iter().enumerate() {
            position.insert(i, k);
        }
        files.sort_by_key(|(i, _)| position.get(i).copied().unwrap_or(usize::MAX));
        unread.sort_by_key(|u| u.file);
        gone.sort_unstable();
        Ok(Opened {
            files,
            unread,
            by_pieces,
            gone,
            pins,
            downloads: Downloads {
                made: first.downloads.made + second.downloads.made,
                timed_out: first.downloads.timed_out + second.downloads.timed_out,
                stopped: first.downloads.stopped || second.downloads.stopped,
            },
        })
    }

    /// The failures of reading files made readable by [`Self::open`] (a
    /// sealed file removed or evicted after `open`, whose path no longer
    /// opens), settled by looking each up again: one no longer registered
    /// is gone and dropped, unless it may be among the remote files that are
    /// not known; one now only in remote storage was not read and is
    /// `remote_unavailable`; any other stays a failure.
    pub(crate) async fn settle_failures(
        &self,
        set: &WindowFiles,
        failed: Vec<(usize, String)>,
        cancel: &CancellationToken,
    ) -> Result<(Vec<(usize, String)>, Vec<Unread>), FileSetError> {
        if failed.is_empty() {
            return Ok((failed, Vec::new()));
        }
        let mut start = u32::MAX;
        let mut end = 0;
        for (i, _) in &failed {
            start = start.min(set.files[*i].min_s);
            end = end.max(set.files[*i].max_s.saturating_add(1));
        }
        let now = self
            .describe(&set.tenant, start..end, &StreamFilter::default(), cancel)
            .await?;
        let mut kept = Vec::new();
        let mut moved = Vec::new();
        for (i, reason) in failed {
            let current = now.files.iter().find(|f| f.id == set.files[i].id);
            match current.map(|f| f.kind) {
                None if now.unlisted.any() => moved.push(now.unlisted.unread(i)),
                None => {}
                Some(sfsq::logs::FileKind::Remote)
                    if set.files[i].kind != sfsq::logs::FileKind::Remote =>
                {
                    moved.push(Unread {
                        file: i,
                        reason: UnreadReason::RemoteUnavailable(
                            "moved to remote storage during the call; not read".to_string(),
                        ),
                    })
                }
                Some(_) => kept.push((i, reason)),
            }
        }
        Ok((kept, moved))
    }

    /// One attempt of [`Self::open`]: the readable files, those that cannot
    /// be read for a reason that holds whatever their stage (`unread`), and
    /// those that could not be opened as described (`retry`). The remote
    /// files are given up when fetching them takes longer than
    /// `fetch_limit`.
    async fn open_once(
        &self,
        set: &WindowFiles,
        taken: &[usize],
        remote: RemotePolicy,
        fetch_limit: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<OpenOnce, FileSetError> {
        let mut unread = Vec::new();
        let mut retry = Vec::new();

        let mut wals = Vec::new();
        let mut remote_entries = Vec::new();
        let mut by_pieces: HashMap<usize, CatalogEntry> = HashMap::new();
        for &i in taken {
            match &set.origins[i] {
                Origin::Wal(wal) => wals.push((i, wal)),
                Origin::Remote(entry) => match &self.remote {
                    Some(read) if remote == RemotePolicy::Pieces && !read.is_cached(entry) => {
                        by_pieces.insert(i, entry.clone());
                    }
                    Some(read) if remote == RemotePolicy::Cached && !read.is_cached(entry) => {
                        unread.push(not_downloaded(i));
                    }
                    _ => remote_entries.push((i, entry.clone())),
                },
                Origin::Sealed { .. } => {}
            }
        }

        let resolved = futures::future::join_all(
            wals.iter()
                .map(|&(i, wal)| async move { (i, self.resolve_wal(wal, cancel).await) }),
        )
        .await;
        let mut wal_parts: HashMap<
            usize,
            (Vec<sfsq::logs::IndexedPart>, Option<sfsq::logs::TailPart>),
        > = HashMap::new();
        for (i, parts) in resolved {
            match parts {
                Ok(parts) => {
                    wal_parts.insert(i, parts);
                }
                Err(reason) => retry.push(Unread {
                    file: i,
                    reason: UnreadReason::Failed(reason),
                }),
            }
        }

        let mut fetched: HashMap<usize, (PathBuf, sfst::Summary)> = HashMap::new();
        let mut pins = Vec::new();
        let mut downloads = Downloads::default();
        match (&self.remote, remote) {
            (Some(read), RemotePolicy::Fetch | RemotePolicy::Pieces | RemotePolicy::Cached)
                if !remote_entries.is_empty() =>
            {
                let entries: Vec<CatalogEntry> =
                    remote_entries.iter().map(|(_, e)| e.clone()).collect();
                let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let fetch = read.fetch(entries, cancel, progress);
                let fetched_all = match fetch_limit {
                    Some(limit) => tokio::time::timeout(limit, fetch).await.ok(),
                    None => Some(fetch.await),
                };
                match fetched_all {
                    None => {
                        for (i, _) in &remote_entries {
                            unread.push(Unread {
                                file: *i,
                                reason: UnreadReason::RemoteUnavailable(format!(
                                    "not downloaded within {} s",
                                    FETCH_WHILE_HOLDING.as_secs()
                                )),
                            });
                        }
                    }
                    Some(Ok(fetch)) => {
                        let by_id: HashMap<file_registry::FileId, &file_registry::SelectedFile> =
                            fetch.files.iter().map(|f| (f.id, f)).collect();
                        for (i, entry) in &remote_entries {
                            match by_id.get(&entry.id) {
                                Some(file) => {
                                    fetched.insert(*i, (file.path.clone(), file.summary.clone()));
                                }
                                None if fetch.downloads.hung() => unread.push(not_downloaded(*i)),
                                None => retry.push(not_downloaded(*i)),
                            }
                        }
                        pins = fetch.pins;
                        downloads = fetch.downloads;
                    }
                    Some(Err(file_cache::CacheError::Cancelled)) => {}
                    Some(Err(file_cache::CacheError::TooLarge {
                        footprint,
                        capacity,
                    })) => {
                        for (i, _) in &remote_entries {
                            unread.push(Unread {
                                file: *i,
                                reason: UnreadReason::RemoteUnavailable(format!(
                                    "{footprint} bytes of remote files to read together exceed the read cache ({capacity} bytes)"
                                )),
                            });
                        }
                    }
                    Some(Err(file_cache::CacheError::EvictionFailed)) => {
                        return Err(FileSetError::EvictionFailed);
                    }
                }
            }
            _ => {
                for (i, _) in &remote_entries {
                    let reason = match self.remote {
                        Some(_) => "files in remote storage are not fetched for this operation",
                        None => "remote storage is not enabled",
                    };
                    unread.push(Unread {
                        file: *i,
                        reason: UnreadReason::RemoteUnavailable(reason.to_string()),
                    });
                }
            }
        }

        let mut files = Vec::with_capacity(taken.len());
        for &i in taken {
            let desc = set.files[i].clone();
            let source = match &set.origins[i] {
                Origin::Sealed { path, summary } => {
                    // Retention may have removed it since it was described.
                    if let Err(e) = std::fs::metadata(path) {
                        retry.push(Unread {
                            file: i,
                            reason: UnreadReason::Failed(format!(
                                "cannot open {}: {e}",
                                path.display()
                            )),
                        });
                        continue;
                    }
                    sfsq::logs::FileSource {
                        file: desc,
                        indexed: vec![sfsq::logs::IndexedPart {
                            summary: summary.clone(),
                            source: sfsq::Source::File(path.clone()),
                        }],
                        tail: None,
                    }
                }
                Origin::Wal(_) => match wal_parts.remove(&i) {
                    Some((indexed, tail)) => sfsq::logs::FileSource {
                        file: desc,
                        indexed,
                        tail,
                    },
                    None => continue,
                },
                Origin::Remote(_) => {
                    let (summary, source) = match (fetched.remove(&i), by_pieces.get(&i)) {
                        (Some((path, summary)), _) => (summary, sfsq::Source::File(path)),
                        (None, Some(entry)) => {
                            let len = usize::try_from(entry.size.as_u64()).unwrap_or(usize::MAX);
                            let name = entry.id.to_filename("sfst");
                            let held = Arc::new(chunk_file::Held::new(&name, len));
                            (entry.summary(), sfsq::Source::Held(held))
                        }
                        (None, None) => continue,
                    };
                    sfsq::logs::FileSource {
                        file: desc,
                        indexed: vec![sfsq::logs::IndexedPart { summary, source }],
                        tail: None,
                    }
                }
            };
            files.push((i, source));
        }
        Ok(OpenOnce {
            files,
            unread,
            retry,
            by_pieces: by_pieces.into_iter().collect(),
            pins,
            downloads,
        })
    }

    /// A write-ahead file's durable prefix as its indexed chunks, in order,
    /// and its tail; an error when a chunk would not index (the whole file
    /// is then unread, as the existing request refuses it) or the call was
    /// cancelled.
    async fn resolve_wal(
        &self,
        wal: &WalDesc,
        cancel: &CancellationToken,
    ) -> Result<(Vec<sfsq::logs::IndexedPart>, Option<sfsq::logs::TailPart>), String> {
        let header = wal::HEADER_SIZE as u64;
        let frames = {
            let permit = index_permit(&self.index_permits).await;
            let path = wal.path.clone();
            let range = wal::FrameRange::new(header, wal.valid_up_to);
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                wal::scan_frame_boundaries(&path, range)
            })
            .await
        };
        let frames = match frames {
            Ok(Ok(frames)) => frames,
            Ok(Err(e)) => return Err(format!("the frame scan failed: {e}")),
            Err(e) => return Err(format!("the frame scan task failed: {e}")),
        };

        let chunks = wal::prefix::chunk_boundaries(&frames, header, self.min_entries);
        let mut indexed = Vec::with_capacity(chunks.len());
        for chunk in &chunks {
            if cancel.is_cancelled() {
                return Err("the call was cancelled".to_string());
            }
            let permit = index_permit(&self.index_permits).await;
            let init = index_chunk(self.index_range, wal.path.clone(), *chunk, permit);
            match self
                .chunk_cache
                .get_or_index(wal.id.seq, chunk.index, init)
                .await
            {
                Ok(chunk) => indexed.push(sfsq::logs::IndexedPart {
                    summary: chunk.summary.clone(),
                    source: sfsq::Source::Memory(Arc::clone(&chunk.bytes)),
                }),
                Err(e) => return Err(format!("chunk {} would not index: {e}", chunk.index)),
            }
        }
        let tail_begin = wal::prefix::tail_start(&chunks, header);
        if tail_begin >= wal.valid_up_to {
            return Ok((indexed, None));
        }
        // Held for the call: the file may be sealed and unlinked before its
        // tail is read, and its durable frames never change.
        let file = std::fs::File::open(&wal.path)
            .map_err(|e| format!("cannot open {}: {e}", wal.path.display()))?;
        let tail = sfsq::logs::TailPart {
            path: wal.path.clone(),
            range: wal::FrameRange::new(tail_begin, wal.valid_up_to),
            file: Arc::new(file),
        };
        Ok((indexed, Some(tail)))
    }
}

impl WindowFiles {
    /// Whether a file is only in remote storage.
    pub(crate) fn any_remote(&self) -> bool {
        self.origins.iter().any(|o| matches!(o, Origin::Remote(_)))
    }

    fn push(&mut self, file: sfsq::logs::FileDesc, stream: ServiceStream, origin: Origin) {
        self.files.push(file);
        self.streams.push(stream);
        self.origins.push(origin);
    }
}

fn seconds(ns: u64) -> u32 {
    u32::try_from(ns / NS_PER_S).unwrap_or(u32::MAX)
}
