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

use file_lifecycle::chunk::ChunkCache;
use file_lifecycle::registry::{TenantRegistries, WalDesc};
use file_lifecycle::remote_read::RemoteRead;
use otel_logs_identity::ServiceStream;
use tokio::sync::{RwLock, Semaphore};
use tokio_util::sync::CancellationToken;

use super::wire::{SERVICE_NAME, SERVICE_NAMESPACE};
use crate::ledger::wal_prefix::{ChunkIndexFn, index_chunk};

const NS_PER_S: u64 = 1_000_000_000;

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
    Remote(otel_catalog::CatalogEntry),
}

/// The files of a window, described.
#[derive(Debug)]
pub(crate) struct WindowFiles {
    /// What [`sfsq::logs::select_newest`] chooses from.
    pub(crate) files: Vec<sfsq::logs::FileDesc>,
    /// The stream of each file, parallel to `files`.
    pub(crate) streams: Vec<ServiceStream>,
    origins: Vec<Origin>,
    /// Catalogs of remote files that could not be read: the files they list
    /// are unknown, so any part of the window may miss remote data.
    pub(crate) unreadable_catalogs: u64,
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
    /// Keep the fetched remote files in the download cache: hold them
    /// until the files are read.
    pub(crate) pins: Vec<file_cache::CachedFile>,
}

/// What [`FileSets::open`] does with the remote files a call took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemotePolicy {
    // Taken by `rows`, `stats` and `record`, the steps after this one.
    #[allow(dead_code)]
    Fetch,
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

/// The registries and caches the file sets are built from; one per handler.
pub(crate) struct FileSets {
    registries: Arc<RwLock<TenantRegistries>>,
    chunk_cache: Arc<ChunkCache>,
    /// Minimum records per chunk: the existing request's, so both find the
    /// same chunks in the cache.
    min_entries: u64,
    remote: Option<RemoteRead>,
    index_range: ChunkIndexFn,
    /// Chunk indexing is CPU-bound work on the blocking pool: one permit per
    /// CPU, shared by every call of the operations.
    index_permits: Semaphore,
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
            remote,
            index_range: ng_index::index_logs_range,
            index_permits: Semaphore::new(cpus),
        }
    }

    /// Every file of `tenant` overlapping `window` that `streams` admits.
    /// Reads the catalogs of remote files (off the registry lock) when
    /// remote storage is on; opens nothing else.
    pub(crate) async fn describe(
        &self,
        tenant: &file_registry::TenantId,
        window: Range<u32>,
        streams: &StreamFilter,
    ) -> Result<WindowFiles, FileSetError> {
        let query = file_registry::Query {
            time_range: window,
            partition_keys: Vec::new(),
        };
        let mut set = WindowFiles {
            files: Vec::new(),
            streams: Vec::new(),
            origins: Vec::new(),
            unreadable_catalogs: 0,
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
                            bytes: f.size.as_u64(),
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
                            // A write-ahead file's size is set when it closes.
                            bytes: f.size.as_u64().max(durable),
                            kind: sfsq::logs::FileKind::Wal { min_ns, max_ns },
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

        if let Some(input) = remote_input {
            let plan = tokio::task::spawn_blocking(move || input.plan())
                .await
                .map_err(FileSetError::Planning)?;
            set.unreadable_catalogs = plan.unreadable.len() as u64;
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
                        bytes: entry.size.as_u64(),
                        kind: sfsq::logs::FileKind::Remote,
                    },
                    stream,
                    Origin::Remote(entry),
                );
            }
        }
        Ok(set)
    }

    /// Make the files at `taken` (indices into `set.files`) readable, in
    /// that order. A cancelled call returns what it had made readable; the
    /// caller is about to discard it.
    pub(crate) async fn open(
        &self,
        set: &WindowFiles,
        taken: &[usize],
        remote: RemotePolicy,
        cancel: &CancellationToken,
    ) -> Result<Opened, FileSetError> {
        let mut unread = Vec::new();

        let mut wals = Vec::new();
        let mut remote_entries = Vec::new();
        for &i in taken {
            match &set.origins[i] {
                Origin::Wal(wal) => wals.push((i, wal)),
                Origin::Remote(entry) => remote_entries.push((i, entry.clone())),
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
                Err(reason) => unread.push(Unread {
                    file: i,
                    reason: UnreadReason::Failed(reason),
                }),
            }
        }

        let mut fetched: HashMap<usize, (PathBuf, sfst::Summary)> = HashMap::new();
        let mut pins = Vec::new();
        match (&self.remote, remote) {
            (Some(read), RemotePolicy::Fetch) if !remote_entries.is_empty() => {
                let entries: Vec<otel_catalog::CatalogEntry> =
                    remote_entries.iter().map(|(_, e)| e.clone()).collect();
                let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                match read.fetch(entries, cancel, progress).await {
                    Ok(fetch) => {
                        let by_id: HashMap<file_registry::FileId, &file_registry::SelectedFile> =
                            fetch.files.iter().map(|f| (f.id, f)).collect();
                        for (i, entry) in &remote_entries {
                            match by_id.get(&entry.id) {
                                Some(file) => {
                                    fetched.insert(*i, (file.path.clone(), file.summary.clone()));
                                }
                                None => unread.push(Unread {
                                    file: *i,
                                    reason: UnreadReason::RemoteUnavailable(
                                        "the download failed".to_string(),
                                    ),
                                }),
                            }
                        }
                        pins = fetch.pins;
                    }
                    Err(file_cache::CacheError::Cancelled) => {}
                    Err(file_cache::CacheError::TooLarge {
                        footprint,
                        capacity,
                    }) => {
                        for (i, _) in &remote_entries {
                            unread.push(Unread {
                                file: *i,
                                reason: UnreadReason::RemoteUnavailable(format!(
                                    "the call's remote files ({footprint} bytes) exceed the read cache ({capacity} bytes)"
                                )),
                            });
                        }
                    }
                    Err(file_cache::CacheError::EvictionFailed) => {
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
                Origin::Sealed { path, summary } => sfsq::logs::FileSource {
                    file: desc,
                    indexed: vec![sfsq::logs::IndexedPart {
                        summary: summary.clone(),
                        source: sfsq::Source::File(path.clone()),
                    }],
                    tail: None,
                },
                Origin::Wal(_) => match wal_parts.remove(&i) {
                    Some((indexed, tail)) => sfsq::logs::FileSource {
                        file: desc,
                        indexed,
                        tail,
                    },
                    None => continue,
                },
                Origin::Remote(_) => match fetched.remove(&i) {
                    Some((path, summary)) => sfsq::logs::FileSource {
                        file: desc,
                        indexed: vec![sfsq::logs::IndexedPart {
                            summary,
                            source: sfsq::Source::File(path),
                        }],
                        tail: None,
                    },
                    None => continue,
                },
            };
            files.push((i, source));
        }
        unread.sort_by_key(|u| u.file);
        Ok(Opened {
            files,
            unread,
            pins,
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
            let _permit = self.index_permits.acquire().await;
            let path = wal.path.clone();
            let range = wal::FrameRange::new(header, wal.valid_up_to);
            tokio::task::spawn_blocking(move || wal::scan_frame_boundaries(&path, range)).await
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
            let _permit = self.index_permits.acquire().await;
            let init = index_chunk(self.index_range, wal.path.clone(), *chunk);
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
        let tail = (tail_begin < wal.valid_up_to).then(|| sfsq::logs::TailPart {
            path: wal.path.clone(),
            range: wal::FrameRange::new(tail_begin, wal.valid_up_to),
        });
        Ok((indexed, tail))
    }
}

impl WindowFiles {
    fn push(&mut self, file: sfsq::logs::FileDesc, stream: ServiceStream, origin: Origin) {
        self.files.push(file);
        self.streams.push(stream);
        self.origins.push(origin);
    }
}

fn seconds(ns: u64) -> u32 {
    u32::try_from(ns / NS_PER_S).unwrap_or(u32::MAX)
}
