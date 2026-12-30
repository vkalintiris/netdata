//! Remote object-storage seam.
//!
//! [`Storage`] is the single abstraction every remote access goes through —
//! the uploader's PUTs, the LISTs and stats that recovery makes in the
//! background after the start, and the query path's reads — so
//! opendal is confined to this module's [`OpendalStorage`] impl and the rest
//! of the crate stays backend-agnostic and unit-testable with a mock.
//!
//! Surface: `write` / `list` / `read` / `read_soon` / `read_range` / `stat`
//! and nothing else — there is no delete. Objects age out through bucket-side
//! lifecycle rules keyed on the date-bucketed keys `remote_keys` builds (its
//! module docs own the bucket layout and that rationale). `list` is recursive
//! over the whole `prefix` sub-tree; `read` loads the whole object into
//! memory; every error surfaces as [`StorageError`].
//!
//! Native async-in-trait + generic dispatch (matching the crate's
//! [`Component`] trait) keeps calls monomorphized and zero-cost. The `+ Send`
//! bound on each returned future is needed because storage futures run in
//! spawned upload tasks (`write`) and in recovery's background task
//! (`list`, `stat`); it is applied uniformly across all methods so any backend stays
//! usable there. The trait bound `Send + Sync + 'static` makes a storage
//! handle shareable across tasks.
//!
//! [`OpendalStorage::new`] wraps the backend in opendal's retry layer — the
//! parameters, and how long one operation that keeps failing takes (3 to 6
//! minutes), live on its docs. The layer is transparent to callers; where a
//! call must be bounded
//! tighter, the caller wraps it (`recovery::remote`'s per-op timeout,
//! `remote_read`'s per-download deadline).
//!
//! Journal safety: `StorageError`'s `Display` and the retry layer's notify
//! pass error text through `crate::redact`, so rendering an error into a
//! log line is credential-safe by construction; the `redact` module docs own
//! that contract.
//!
//! Consumers (grep-verified): `uploader` writes; `recovery::remote` LISTs
//! the catalog prefix and per-day SFST prefixes, stats SFSTs and reads the few
//! catalogs that may list its upload backlog; `catalog_fetch` downloads the
//! catalogs a query needs; `remote_read`'s
//! `RemoteRead<S: Storage>` (defaulting to [`OpendalStorage`]) reads objects
//! back through the shared download cache (`file-cache`). `otel-ledger`'s
//! `Ledger::new` constructs [`OpendalStorage`] behind
//! `remote_storage.enabled` and spawns [`probe_reachable`] and recovery's
//! background tasks; its pipeline builders thread the cloned handle to each
//! signal's `RemoteRead`, and its tests drive `fs://` backends.
//!
//! [`Component`]: crate::component::Component

use std::future::Future;
use std::ops::Range;
use std::time::Duration;

use futures::TryStreamExt;
use tokio::time::timeout;

use crate::redact::redact;

/// Metadata returned by a successful [`Storage::write`].
pub struct WriteMeta {
    /// Size the backend reports for the written object. Some backends report
    /// `0` (unknown); the uploader's size guard treats only a non-zero
    /// mismatch as a failed upload.
    pub content_length: u64,
    /// Backend-reported ETag (e.g. S3), recorded on the SFST's catalog entry
    /// via the uploader's `Uploaded` response; `None` when the backend does
    /// not supply one.
    pub etag: Option<String>,
}

/// Error surfaced by a [`Storage`] operation.
///
/// `NotFound` is preserved as its own variant because an object that is gone
/// and a failure mean different things to a reader: a catalog that is gone is
/// forgotten, one that could not be read is asked for again.
///
/// `Display` renders the FULL error source chain with URL query strings
/// stripped (see `crate::redact`) — safe to log, and complete enough to
/// diagnose (reqwest renders only a generic top-level message such as "error
/// sending request"; the cause is visible only deeper in the chain). `Debug`
/// is derived and UNREDACTED — it exists for test assertions and must not be
/// used to log real backend errors. Converting the error into another type
/// MUST flatten through this `Display` (`remote_read::read_error_to_anyhow`
/// is the pattern); the `crate::redact` module docs own the rationale.
#[derive(Debug)]
pub enum StorageError {
    NotFound,
    /// Only from [`Storage::read_range`] and [`Storage::read_soon`]: the store
    /// did not answer, or said that it cannot now, on every attempt. Another
    /// object would fare the same.
    Unavailable(anyhow::Error),
    Other(anyhow::Error),
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageError::NotFound => write!(f, "not found"),
            StorageError::Unavailable(e) | StorageError::Other(e) => {
                write!(f, "{}", redact(&format!("{e:#}")))
            }
        }
    }
}

/// Abstraction over the remote object store. Implemented for opendal by
/// [`OpendalStorage`]; mocked in tests (`MockStorage`, `cfg(test)`).
///
/// Keys are full object paths in the scheme `remote_keys` builds; the trait
/// treats them as opaque strings. There is no delete: objects age out through
/// bucket-side lifecycle rules keyed on the date-bucketed layout
/// (`remote_keys`' module docs own the rationale).
pub trait Storage: Send + Sync + 'static {
    /// Overwrite `key` with `data` and return the backend's reported
    /// metadata. Writes are idempotent overwrites at deterministic keys,
    /// which is what lets the uploader re-drive an abandoned upload on the
    /// next restart.
    fn write(
        &self,
        key: &str,
        data: Vec<u8>,
    ) -> impl Future<Output = Result<WriteMeta, StorageError>> + Send;

    /// List object keys (full paths) under `prefix`, RECURSIVELY — every object
    /// at any depth below `prefix`, not just the immediate level. Directory
    /// placeholder entries (keys ending in `/`) may be returned by some backends
    /// and MUST be filtered by callers that want objects only. Leaf-prefix
    /// callers (`recovery::remote`'s per-day SFST prefixes) are unaffected by
    /// the recursive contract; recovery's catalog listing depends on it (one
    /// LIST of the whole `catalog/` prefix spanning many date/tenant
    /// subdirectories).
    fn list(&self, prefix: &str) -> impl Future<Output = Result<Vec<String>, StorageError>> + Send;

    /// Read the whole object at `key` into memory — peak memory is the
    /// object's size (the shared download cache is sized on that basis).
    /// `NotFound` is preserved for parity with the other methods, so a caller
    /// can distinguish an absent object from a transient failure if it needs
    /// to. The retry layer alone can spend minutes on one call, so callers
    /// that need a bound wrap it (`remote_read`'s per-download deadline,
    /// `recovery::remote`'s per-op timeout).
    fn read(&self, key: &str) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send;

    /// [`read`](Self::read) of a small object for a query that waits for it: a
    /// store that says it cannot now is given up within seconds. One that says
    /// nothing is not; the caller bounds the whole.
    fn read_soon(&self, key: &str) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send;

    /// Read the bytes `range` of the object at `key`, for a query that waits
    /// for them: a store that does not answer is given up within seconds,
    /// unlike by [`read`](Self::read). A read that goes on slowly is not; the
    /// caller bounds the whole. The caller also bounds `range` by the object's
    /// size: backends answer differently past it. Exactly the bytes asked for,
    /// or an error.
    fn read_range(
        &self,
        key: &str,
        range: Range<u64>,
    ) -> impl Future<Output = Result<Vec<u8>, StorageError>> + Send;

    /// Probe a single object. `Ok(())` if present; `Err(StorageError::NotFound)`
    /// if absent; `Err(StorageError::Other)` for a transient/other failure.
    fn stat(&self, key: &str) -> impl Future<Output = Result<(), StorageError>> + Send;
}

/// The pauses between the attempts at a piece of an object, or at a small
/// object, one attempt more than pauses: a store that asks for fewer requests
/// gets about two seconds. Each pause is cut at random by up to half, because
/// pieces are asked for by the hundred and would all come back together.
const PIECE_PAUSES: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(400),
    Duration::from_millis(1600),
];
/// An attempt is given up when no byte came for this long. The attempt as a
/// whole has no limit here: hundreds of pieces share the link, and how fast one
/// of them comes says nothing about the store.
const PIECE_STALL: Duration = Duration::from_secs(5);
/// So many attempts without a byte end the read, whatever pauses are left.
const PIECE_STALLS_MAX: usize = 2;

/// Sentinel key for the startup reachability probe. Never written; a `stat` on
/// it round-trips to the backend and exercises credentials.
const STORAGE_PROBE_KEY: &str = ".netdata-otel-storage-probe";

/// Startup connectivity probe: confirm the configured backend is reachable and
/// the credentials are accepted, without requiring any object to exist.
///
/// A `stat` on `STORAGE_PROBE_KEY` returning `Ok` or `NotFound` both mean the
/// request reached the backend and was authorized — `NotFound` is the expected
/// case, since the sentinel is never written. Only `Other` signals a real
/// problem (bad credentials, wrong bucket, unreachable endpoint).
///
/// The call runs through the operator's retry layer, so a *temporary* failure
/// (e.g. an unreachable endpoint) is retried before it surfaces, while permanent
/// failures (auth, missing bucket) are not retried by opendal and surface
/// immediately. Because that retry window can run to the ~3-minute backoff
/// ceiling (module docs), callers MUST run this off the startup path (see
/// `Ledger::new`, which spawns it). The sole caller treats the result as a
/// diagnostic — logged, never fatal.
pub async fn probe_reachable<S: Storage>(storage: &S) -> Result<(), StorageError> {
    match storage.stat(STORAGE_PROBE_KEY).await {
        Ok(()) | Err(StorageError::NotFound) => Ok(()),
        Err(other) => Err(other),
    }
}

/// opendal-backed [`Storage`] — the production backend, constructed once per
/// process when remote storage is enabled (`Ledger::new`). Owns the
/// `Operator` construction and retry layer.
///
/// Cheap to clone (the `Operator` is `Arc`-backed): the ledger shares one
/// handle across the uploader's args, the reachability probe task, and each
/// signal's `RemoteRead`.
#[derive(Clone)]
pub struct OpendalStorage {
    op: opendal::Operator,
    /// The same backend without the retry layer, whose first pause alone is
    /// longer than a query can wait for a piece.
    pieces: opendal::Operator,
    /// [`PIECE_STALL`]; shorter in tests.
    piece_stall: Duration,
}

/// Why one attempt at a piece failed.
enum PieceFailure {
    /// No byte came for the time given.
    Stalled,
    /// This many bytes came instead of those asked for.
    Length(usize),
    Store(opendal::Error),
}

impl From<opendal::Error> for PieceFailure {
    fn from(e: opendal::Error) -> Self {
        PieceFailure::Store(e)
    }
}

impl OpendalStorage {
    /// Build from a storage URI (e.g. `fs:///path`, `s3://bucket/?region=…`),
    /// wrapped in opendal's retry layer: exponential backoff 1 s → 30 s with
    /// jitter, at most 10 retries — between 3 and 6 minutes of pauses for one
    /// operation that keeps failing (181 s, and the jitter adds up to as much
    /// again). Each retry is logged at `warn` with the redacted error text.
    /// The layer retries only the errors that opendal marks temporary (a
    /// refused connection, a 503); a refusal (403, a bucket that does not
    /// exist) comes back at once. Err only on URI parse failure, as a raw `std::io::Error`
    /// carrying opendal's error display — not a [`StorageError`], so it does
    /// not pass through the `Display` redaction.
    ///
    /// Parsing the URI here (not at `Ledger::new`) keeps opendal out of the
    /// ledger; the caller still gates construction on `remote_storage.enabled`
    /// so a malformed URI can't abort a local-only deployment.
    pub fn new(uri: &str) -> std::io::Result<Self> {
        // The pauses without jitter: 1+2+4+8+16+30·5 s = 181 s per op.
        let retry_layer = opendal::layers::RetryLayer::new()
            .with_min_delay(Duration::from_secs(1))
            .with_max_delay(Duration::from_secs(30))
            .with_max_times(10)
            .with_factor(2.0)
            .with_jitter()
            .with_notify(|event: opendal::layers::RetryEvent<'_>| {
                tracing::warn!(
                    op = %event.op,
                    attempt = event.attempt,
                    "remote storage operation failed, retrying in {:.1}s: {}",
                    event.retry_after.as_secs_f64(),
                    redact(&event.err.to_string()),
                );
            });
        let pieces =
            opendal::Operator::from_uri(uri).map_err(|e| std::io::Error::other(e.to_string()))?;
        let op = pieces.clone().layer(retry_layer);
        Ok(Self {
            op,
            pieces,
            piece_stall: PIECE_STALL,
        })
    }

    /// Wrap an existing operator without a retry layer — for tests that drive a
    /// real `Fs` backend and want deterministic fast failures.
    #[cfg(test)]
    pub fn from_operator(op: opendal::Operator) -> Self {
        Self {
            pieces: op.clone(),
            op,
            piece_stall: PIECE_STALL,
        }
    }

    /// One attempt at the bytes `range` of `key`.
    async fn read_piece(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, PieceFailure> {
        let size = (range.end - range.start) as usize;
        let open = async { self.pieces.reader(key).await?.into_stream(range).await };
        let stalled = |_| PieceFailure::Stalled;
        let mut stream = timeout(self.piece_stall, open).await.map_err(stalled)??;
        let mut bytes = Vec::with_capacity(size);
        while let Some(part) = timeout(self.piece_stall, stream.try_next())
            .await
            .map_err(stalled)??
        {
            for chunk in part {
                bytes.extend_from_slice(&chunk);
            }
            if bytes.len() > size {
                break;
            }
        }
        match bytes.len() == size {
            true => Ok(bytes),
            false => Err(PieceFailure::Length(bytes.len())),
        }
    }
}

impl From<opendal::Error> for StorageError {
    fn from(e: opendal::Error) -> Self {
        // Only the genuine NotFound kind maps to NotFound; the retry layer has
        // already exhausted transient retries before an error reaches here, so
        // everything else is a permanent/exhausted failure.
        if e.kind() == opendal::ErrorKind::NotFound {
            StorageError::NotFound
        } else {
            StorageError::Other(e.into())
        }
    }
}

impl Storage for OpendalStorage {
    async fn write(&self, key: &str, data: Vec<u8>) -> Result<WriteMeta, StorageError> {
        let meta = self.op.write(key, data).await?;
        Ok(WriteMeta {
            content_length: meta.content_length(),
            etag: meta.etag().map(str::to_owned),
        })
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        // `recursive(true)` walks the whole sub-tree under `prefix`; opendal's
        // plain `list` returns one level only. This is the mechanism behind the
        // trait's recursive contract.
        let entries = self.op.list_with(prefix).recursive(true).await?;
        Ok(entries.into_iter().map(|e| e.path().to_owned()).collect())
    }

    async fn read(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        let buf = self.op.read(key).await?;
        Ok(buf.to_vec())
    }

    async fn read_soon(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        for pause in PIECE_PAUSES {
            match self.pieces.read(key).await {
                Err(e) if e.is_temporary() => {
                    let error = StorageError::from(e);
                    tracing::debug!("remote read of {key} failed, trying again: {error}");
                    tokio::time::sleep(pause.mul_f64(1.0 - fastrand::f64() / 2.0)).await;
                }
                read => return Ok(read?.to_vec()),
            }
        }
        match self.pieces.read(key).await {
            Err(e) if e.is_temporary() => Err(StorageError::Unavailable(e.into())),
            read => Ok(read?.to_vec()),
        }
    }

    async fn read_range(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, StorageError> {
        let mut pauses = PIECE_PAUSES.iter();
        let mut stalls = 0;
        loop {
            let error = match self.read_piece(key, range.clone()).await {
                Ok(bytes) => return Ok(bytes),
                Err(PieceFailure::Length(got)) => {
                    return Err(StorageError::Other(anyhow::anyhow!(
                        "{got} bytes instead of {}..{}",
                        range.start,
                        range.end
                    )));
                }
                Err(PieceFailure::Store(e)) if !e.is_temporary() => return Err(e.into()),
                Err(PieceFailure::Store(e)) => StorageError::Unavailable(e.into()),
                Err(PieceFailure::Stalled) => {
                    stalls += 1;
                    let waited = self.piece_stall.as_secs_f64();
                    StorageError::Unavailable(anyhow::anyhow!("no data for {waited} s"))
                }
            };
            let Some(pause) = pauses.next().filter(|_| stalls < PIECE_STALLS_MAX) else {
                return Err(error);
            };
            tracing::debug!("remote read of a piece failed, trying again: {error}");
            tokio::time::sleep(pause.mul_f64(1.0 - fastrand::f64() / 2.0)).await;
        }
    }

    async fn stat(&self, key: &str) -> Result<(), StorageError> {
        self.op
            .stat(key)
            .await
            .map(|_| ())
            .map_err(StorageError::from)
    }
}

/// In-memory [`Storage`] for unit tests: configurable write/list/read/stat
/// outcomes. Shared by the uploader, recovery, and `remote_read` test modules.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct MockStorage {
    /// If `Some`, `write` reports this `content_length`; if `None`, echoes the
    /// written byte count (the happy path).
    pub write_content_length: Option<u64>,
    /// If `Some`, `write` fails with this message.
    pub write_error: Option<String>,
    /// What `stat` returns.
    pub stat: MockStat,
    /// Object keys every `list` call returns, filtered by `starts_with(prefix)`
    /// like a real backend, so tests of several days see each key only
    /// under its own date prefix. Lets tests drive `recovery::ask_remote`
    /// without a real backend.
    pub list_response: Vec<String>,
    /// If `Some`, `list` fails with this message — drives the LIST-error path.
    pub list_error: Option<String>,
    /// Per-key read bodies. A `read(key)` hitting this map returns its bytes;
    /// otherwise it falls back to `read_response`. Lets the recovery tests give
    /// each catalog object its own container bytes.
    pub read_bodies: std::collections::HashMap<String, Vec<u8>>,
    /// Bytes every `read` call returns when `read_bodies` has no entry for the
    /// key (the single-blob happy path). Empty by default.
    pub read_response: Vec<u8>,
    /// If `Some`, `read` fails with this message — drives the fetch-error path.
    pub read_error: Option<String>,
    /// If `true`, `read` returns `NotFound` — drives the absent-object path.
    /// Takes priority over `read_error`; a real backend never returns both, so
    /// tests set exactly one error mode at a time.
    pub read_not_found: bool,
    /// Counts `read` calls (shared, so a `.clone()` of the mock still counts) —
    /// lets tests assert download counts.
    pub read_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Per-key read failures, checked before every other read mode.
    pub read_key_errors: std::collections::HashMap<String, MockReadError>,
    /// Per-key read delays (`tokio::time::sleep`, so paused-clock tests can
    /// drive download deadlines).
    pub read_delays: std::collections::HashMap<String, Duration>,
}

/// A per-key [`MockStorage`] read failure.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum MockReadError {
    NotFound,
    Other,
}

/// What [`MockStorage`]'s `stat` returns: `Found` → `Ok(())`, `NotFound` →
/// `StorageError::NotFound`, `Transient` → `Other` (drives the probe's
/// transient-error path and recovery's log-and-skip).
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum MockStat {
    Found,
    NotFound,
    Transient,
}

#[cfg(test)]
impl Default for MockStorage {
    fn default() -> Self {
        Self {
            write_content_length: None,
            write_error: None,
            stat: MockStat::NotFound,
            list_response: Vec::new(),
            list_error: None,
            read_bodies: std::collections::HashMap::new(),
            read_response: Vec::new(),
            read_error: None,
            read_not_found: false,
            read_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            read_key_errors: std::collections::HashMap::new(),
            read_delays: std::collections::HashMap::new(),
        }
    }
}

#[cfg(test)]
impl Storage for MockStorage {
    async fn write(&self, _key: &str, data: Vec<u8>) -> Result<WriteMeta, StorageError> {
        if let Some(msg) = &self.write_error {
            return Err(StorageError::Other(anyhow::anyhow!(msg.clone())));
        }
        Ok(WriteMeta {
            content_length: self.write_content_length.unwrap_or(data.len() as u64),
            etag: Some("mock-etag".to_owned()),
        })
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        if let Some(msg) = &self.list_error {
            return Err(StorageError::Other(anyhow::anyhow!(msg.clone())));
        }
        // Flat `starts_with` over the pre-populated `list_response`:
        // recursive-in -effect, but it does NOT prove the real backend's
        // `recursive(true)` (a non-recursive `OpendalStorage::list` would
        // still pass mock tests). The real recursive contract is covered by
        // the recovery test
        // `the_listing_names_the_catalogs_of_every_date_and_tenant`, which
        // runs an fs-backed `OpendalStorage` over nested dirs.
        Ok(self
            .list_response
            .iter()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }

    async fn read(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        self.read_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(delay) = self.read_delays.get(key) {
            tokio::time::sleep(*delay).await;
        }
        match self.read_key_errors.get(key) {
            Some(MockReadError::NotFound) => return Err(StorageError::NotFound),
            Some(MockReadError::Other) => {
                return Err(StorageError::Other(anyhow::anyhow!("mock read failure")));
            }
            None => {}
        }
        if self.read_not_found {
            return Err(StorageError::NotFound);
        }
        if let Some(msg) = &self.read_error {
            return Err(StorageError::Other(anyhow::anyhow!(msg.clone())));
        }
        if let Some(body) = self.read_bodies.get(key) {
            return Ok(body.clone());
        }
        Ok(self.read_response.clone())
    }

    async fn read_soon(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        self.read(key).await
    }

    async fn read_range(&self, key: &str, range: Range<u64>) -> Result<Vec<u8>, StorageError> {
        let body = self.read(key).await?;
        body.get(range.start as usize..range.end as usize)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| StorageError::Other(anyhow::anyhow!("past the end")))
    }

    async fn stat(&self, _key: &str) -> Result<(), StorageError> {
        match self.stat {
            MockStat::Found => Ok(()),
            MockStat::NotFound => Err(StorageError::NotFound),
            MockStat::Transient => Err(StorageError::Other(anyhow::anyhow!("transient"))),
        }
    }
}

#[cfg(test)]
mod storage_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[test]
    fn display_renders_redacted_full_chain() {
        // The chain's inner cause embeds a credential-bearing URL — Display
        // must surface BOTH levels (diagnosability) with the query stripped
        // (credential safety).
        let inner = anyhow::anyhow!(
            "error sending request for url (https://sts.amazonaws.com/?Action=AssumeRoleWithWebIdentity&WebIdentityToken=SENTINEL_JWT)"
        );
        let err = StorageError::Other(inner.context("upload failed"));
        let rendered = err.to_string();
        assert!(!rendered.contains("SENTINEL_JWT"), "leaked: {rendered}");
        assert!(
            rendered.contains("upload failed"),
            "outer context lost: {rendered}"
        );
        assert!(
            rendered
                .contains("error sending request for url (https://sts.amazonaws.com/?[REDACTED])"),
            "inner cause lost or unredacted: {rendered}"
        );
    }

    #[tokio::test]
    async fn probe_treats_found_and_notfound_as_reachable() {
        // A present sentinel and an absent one both prove reachability+auth.
        let found = MockStorage {
            stat: MockStat::Found,
            ..Default::default()
        };
        assert!(probe_reachable(&found).await.is_ok());

        let absent = MockStorage {
            stat: MockStat::NotFound,
            ..Default::default()
        };
        assert!(probe_reachable(&absent).await.is_ok());
    }

    #[tokio::test]
    async fn probe_reports_transient_failure_as_error() {
        let down = MockStorage {
            stat: MockStat::Transient,
            ..Default::default()
        };
        assert!(matches!(
            probe_reachable(&down).await,
            Err(StorageError::Other(_))
        ));
    }

    #[tokio::test]
    async fn read_returns_configured_bytes() {
        let s = MockStorage {
            read_response: b"hello".to_vec(),
            ..Default::default()
        };
        assert_eq!(s.read("any/key").await.unwrap(), b"hello");
    }

    #[tokio::test]
    async fn read_error_maps_to_other() {
        let s = MockStorage {
            read_error: Some("boom".to_owned()),
            ..Default::default()
        };
        assert!(matches!(
            s.read("any/key").await,
            Err(StorageError::Other(_))
        ));
    }

    #[tokio::test]
    async fn read_can_report_not_found() {
        let s = MockStorage {
            read_not_found: true,
            ..Default::default()
        };
        assert!(matches!(
            s.read("any/key").await,
            Err(StorageError::NotFound)
        ));
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Answer {
        /// This status; a 206 with the bytes asked for.
        Status(u16),
        /// Nothing at all.
        Silence,
        /// The bytes asked for, in parts 100 ms apart.
        Slow,
        /// Half of the bytes asked for, then nothing.
        Stuck,
        /// Half of the bytes asked for, then the end of the connection.
        Cut,
    }

    /// Longer than the pause between two parts of a slow answer, shorter than
    /// the whole answer.
    const TEST_STALL: Duration = Duration::from_millis(300);

    /// A stand-in for an S3 server that answers one request a connection:
    /// request `k` with `answers[k]`, and every request after with the last.
    async fn s3(object: Vec<u8>, answers: Vec<Answer>) -> (OpendalStorage, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let k = count.fetch_add(1, Ordering::SeqCst);
                let answer = answers[k.min(answers.len() - 1)];
                let object = object.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8(request).unwrap().to_lowercase();
                    let status = match answer {
                        Answer::Silence => return std::future::pending().await,
                        Answer::Status(status) => status,
                        _ => 206,
                    };
                    // A read of the whole object asks for no range.
                    let (start, end) = request
                        .split_once("range: bytes=")
                        .and_then(|(_, rest)| rest.split_once("\r\n"))
                        .and_then(|(range, _)| range.split_once('-'))
                        .map_or((0, object.len() - 1), |(start, end)| {
                            (start.parse().unwrap(), end.parse().unwrap())
                        });
                    let whole = !request.contains("range: bytes=");
                    let status = match status {
                        206 if whole => 200,
                        status => status,
                    };
                    let body = match status {
                        200 | 206 => &object[start..=end],
                        _ => b"",
                    };
                    let head = format!(
                        "HTTP/1.1 {status} x\r\ncontent-length: {}\r\ncontent-range: bytes \
                         {start}-{end}/{}\r\nconnection: close\r\n\r\n",
                        body.len(),
                        object.len()
                    );
                    stream.write_all(head.as_bytes()).await.unwrap();
                    let (first, rest) = body.split_at(body.len() / 2);
                    match answer {
                        Answer::Slow => {
                            for part in body.chunks(body.len() / 5) {
                                stream.write_all(part).await.unwrap();
                                stream.flush().await.unwrap();
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                        Answer::Stuck => {
                            stream.write_all(first).await.unwrap();
                            std::future::pending::<()>().await;
                        }
                        Answer::Cut => stream.write_all(first).await.unwrap(),
                        _ => {
                            stream.write_all(first).await.unwrap();
                            stream.write_all(rest).await.unwrap();
                        }
                    }
                });
            }
        });
        let mut storage = OpendalStorage::new(&format!(
            "s3://bucket/?endpoint=http://{address}&region=here&access_key_id=a\
             &secret_access_key=b&disable_config_load=true&disable_ec2_metadata=true"
        ))
        .unwrap();
        storage.piece_stall = TEST_STALL;
        (storage, asked)
    }

    #[tokio::test]
    async fn a_piece_is_asked_again_after_a_passing_failure() {
        use Answer::{Cut, Silence, Slow, Status, Stuck};
        let object: Vec<u8> = (0..200).collect();
        // What the server answers, the requests it gets, and the outcome.
        let cases = [
            (vec![Status(206)], 1, "read"),
            (vec![Slow], 1, "read"),
            (vec![Status(503), Status(429), Status(206)], 3, "read"),
            (vec![Cut, Status(206)], 2, "read"),
            (vec![Silence, Status(206)], 2, "read"),
            (vec![Stuck, Status(206)], 2, "read"),
            (vec![Status(503)], 4, "unavailable"),
            (vec![Silence], 2, "unavailable"),
            (vec![Status(403)], 1, "refused"),
            (vec![Status(404)], 1, "missing"),
        ];
        let cases = cases.map(|(answers, requests, outcome)| {
            let object = object.clone();
            async move {
                let (storage, asked) = s3(object.clone(), answers.clone()).await;
                let got = match storage.read_range("a/b", 50..70).await {
                    Ok(bytes) => {
                        assert_eq!(&bytes[..], &object[50..70], "{answers:?}");
                        "read"
                    }
                    Err(StorageError::Unavailable(_)) => "unavailable",
                    Err(StorageError::Other(_)) => "refused",
                    Err(StorageError::NotFound) => "missing",
                };
                let asked = asked.load(Ordering::SeqCst);
                assert_eq!((asked, got), (requests, outcome), "{answers:?}");
            }
        });
        futures::future::join_all(cases).await;
    }

    #[tokio::test]
    async fn a_small_object_is_given_up_within_seconds() {
        use Answer::Status;
        let object: Vec<u8> = (0..200).collect();
        for (answers, requests, outcome) in [
            (vec![Status(206)], 1, "read"),
            (vec![Status(503), Status(206)], 2, "read"),
            (vec![Status(503)], PIECE_PAUSES.len() + 1, "unavailable"),
            (vec![Status(403)], 1, "refused"),
            (vec![Status(404)], 1, "missing"),
        ] {
            let (storage, asked) = s3(object.clone(), answers.clone()).await;
            let started = std::time::Instant::now();
            let got = match storage.read_soon("a/b").await {
                Ok(bytes) => {
                    assert_eq!(bytes, object, "{answers:?}");
                    "read"
                }
                Err(StorageError::Unavailable(_)) => "unavailable",
                Err(StorageError::Other(_)) => "refused",
                Err(StorageError::NotFound) => "missing",
            };
            let asked = asked.load(Ordering::SeqCst);
            assert_eq!((asked, got), (requests, outcome), "{answers:?}");
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }

    #[tokio::test]
    async fn a_piece_past_the_end_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), [7; 100]).unwrap();
        let storage = OpendalStorage::new(&format!("fs://{}", dir.path().display())).unwrap();
        assert_eq!(storage.read_range("a", 90..100).await.unwrap(), [7; 10]);
        assert!(storage.read_range("a", 90..101).await.is_err());
        assert!(matches!(
            storage.read_range("b", 0..1).await,
            Err(StorageError::NotFound)
        ));
    }
}
