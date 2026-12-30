//! Downloading the catalogs that a query needs and only remote storage has.
//!
//! The registries hold such a catalog by its name
//! (`otel_catalog::Registry::add_by_name`), which says the time range of what
//! it lists. [`CatalogFetch::complete`] stands between the two steps of a
//! remote plan ([`crate::query`]): it downloads the catalogs overlapping the
//! query's window, checks each against its name ([`validate_catalog`]) and
//! installs it in the local catalog directory. From then on it is a local file
//! for every query, until retention evicts it.
//!
//! What bounds a query's wait:
//!
//! - Queries that need the same catalog wait for one download. It is a task of
//!   its own, so a query that is cancelled or dropped leaves nothing half done;
//!   it ends early only when no query waits for it any more.
//! - Up to [`FETCHES_AT_ONCE`] downloads run together, over all queries of a
//!   signal, each for at most [`FETCH_TIME`].
//! - A store that does not answer is given up as a whole: when the downloads of
//!   two catalogs fail for that reason with no answer to any between them, no
//!   catalog is asked for during [`QUIET_TIME`]. So a query waits for a store
//!   that hangs [`FETCH_TIME`], twice at the most, however many catalogs it
//!   needs. One catalog alone proves nothing: the store may have all others.
//!
//! What becomes of a catalog that could not be had:
//!
//! - One that is gone from the store is forgotten, with a warning: what is not
//!   there cannot be missing from an answer.
//! - One that fails its check stays known by name, is reported unreadable and
//!   is not asked for again until the restart.
//! - One whose download failed is reported unreadable, and asked for again by
//!   a query after [`QUIET_TIME`].
//! - One that was downloaded but could not be installed (a full disk) serves
//!   the queries that waited for it from memory.
//!
//! The install does not wait for the disk (no `fsync`): after a wipe a query
//! can install thousands, which would take minutes on a hard disk. A file that
//! a power failure tore is found at the next start, put aside
//! (`recovery::seed_from_catalog_files`), and downloaded again when needed.
//!
//! Lock discipline: the registries' lock is taken for in-memory work only,
//! never across a download or a write.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use file_registry::{ByteSize, Identity, MachineId};
use otel_catalog::{Catalog, CatalogEntry};
use tokio::sync::{RwLock, Semaphore, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::query::{CatalogByName, RemotePlanInput};
use crate::registry::TenantRegistries;
use crate::remote_keys::ParsedCatalogKey;
use crate::storage::{OpendalStorage, Storage, StorageError};

/// Downloads running at once: a wait on the network, for objects of some KB.
const FETCHES_AT_ONCE: usize = 256;
/// The longest that one download may take.
const FETCH_TIME: Duration = Duration::from_secs(10);
/// How long a store that did not answer, or a catalog whose download failed,
/// is not asked again.
const QUIET_TIME: Duration = Duration::from_secs(30);

/// What a download made of its catalog.
#[derive(Clone)]
enum Fetched {
    /// A local file now.
    Local,
    /// Downloaded, but not installed.
    InMemory(Arc<Vec<CatalogEntry>>),
    /// Neither the store nor the registries have it.
    Gone,
    Unreadable,
}

/// `None` until the download ends.
type Outcome = watch::Sender<Option<Fetched>>;

/// Downloads catalogs for the queries of one signal; its clones share the
/// downloads, their limit and what is known of the store.
pub struct CatalogFetch<S: Storage = OpendalStorage> {
    shared: Arc<Shared<S>>,
}

struct Shared<S> {
    storage: S,
    registries: Arc<RwLock<TenantRegistries>>,
    signal: &'static str,
    own_machine: MachineId,
    slots: Semaphore,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The downloads on their way, by the path of the catalog.
    running: HashMap<PathBuf, Arc<Outcome>>,
    /// The catalogs not to ask for: until then, or `None` for good.
    refused: HashMap<PathBuf, Option<Instant>>,
    /// The store did not answer: nothing is asked of it until then.
    quiet_until: Option<Instant>,
    /// The first catalog that the store did not answer for since it last
    /// answered for any.
    unanswered: Option<PathBuf>,
}

impl State {
    fn quiet(&self) -> bool {
        self.quiet_until.is_some_and(|until| Instant::now() < until)
    }

    fn refuses(&self, path: &Path) -> bool {
        match self.refused.get(path) {
            Some(Some(until)) => Instant::now() < *until,
            Some(None) => true,
            None => false,
        }
    }
}

impl<S: Storage> Clone for CatalogFetch<S> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<S: Storage> CatalogFetch<S> {
    pub fn new(
        storage: S,
        registries: Arc<RwLock<TenantRegistries>>,
        signal: &'static str,
        own_machine: MachineId,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                storage,
                registries,
                signal,
                own_machine,
                slots: Semaphore::new(FETCHES_AT_ONCE),
                state: Mutex::default(),
            }),
        }
    }

    /// Get the catalogs of `input` that only remote storage has. Those that
    /// could not be had stay as they are, and the plan reports them. A
    /// cancelled call returns at once; its answer is not used.
    pub async fn complete(
        &self,
        mut input: RemotePlanInput,
        cancel: &CancellationToken,
    ) -> RemotePlanInput {
        if input.by_name.is_empty() {
            return input;
        }
        let mut waits = Vec::with_capacity(input.by_name.len());
        for catalog in &input.by_name {
            let outcome = self.start(catalog);
            waits.push(async move {
                match outcome {
                    // The sender is gone without a word only when its task was.
                    Some(mut outcome) => match outcome.wait_for(Option::is_some).await {
                        Ok(fetched) => fetched.clone().unwrap_or(Fetched::Unreadable),
                        Err(_) => Fetched::Unreadable,
                    },
                    None => Fetched::Unreadable,
                }
            });
        }
        let all = futures::future::join_all(waits);
        let Some(all) = cancel.run_until_cancelled(all).await else {
            return input;
        };
        let catalogs = std::mem::take(&mut input.by_name);
        for (catalog, fetched) in catalogs.into_iter().zip(all) {
            match fetched {
                Fetched::Local => input.catalogs.push(catalog.file),
                Fetched::InMemory(entries) => {
                    let path = catalog.file.path.clone();
                    input.in_memory.insert(path, entries.to_vec());
                    input.catalogs.push(catalog.file);
                }
                Fetched::Gone => {}
                Fetched::Unreadable => input.by_name.push(catalog),
            }
        }
        // The order in which a plan reads them when all are local.
        input.catalogs.sort_by(|a, b| a.path.cmp(&b.path));
        input
    }

    /// The download of `catalog`: the one on its way, or a new one; `None` when
    /// it is not to be asked for now.
    fn start(&self, catalog: &CatalogByName) -> Option<watch::Receiver<Option<Fetched>>> {
        let mut state = self.shared.state();
        let path = &catalog.file.path;
        if let Some(outcome) = state.running.get(path) {
            return Some(outcome.subscribe());
        }
        if state.quiet() || state.refuses(path) {
            return None;
        }
        let (outcome, wait) = watch::channel(None);
        let outcome = Arc::new(outcome);
        state.running.insert(path.clone(), Arc::clone(&outcome));
        let fetch = Running {
            shared: Arc::clone(&self.shared),
            catalog: catalog.clone(),
            outcome,
        };
        tokio::spawn(fetch.run());
        Some(wait)
    }
}

/// One download. However it ends, dropping it takes it off the running ones.
struct Running<S: Storage> {
    shared: Arc<Shared<S>>,
    catalog: CatalogByName,
    outcome: Arc<Outcome>,
}

impl<S: Storage> Drop for Running<S> {
    fn drop(&mut self) {
        self.leave(&mut self.shared.state());
    }
}

impl<S: Storage> Running<S> {
    /// Take this download off the running ones, and no later one of the same
    /// catalog.
    fn leave(&self, state: &mut State) {
        let path = &self.catalog.file.path;
        let running = state.running.get(path);
        if running.is_some_and(|outcome| Arc::ptr_eq(outcome, &self.outcome)) {
            state.running.remove(path);
        }
    }

    async fn run(self) {
        let bytes = tokio::select! {
            read = self.shared.read(&self.catalog) => read,
            () = self.nobody_waits() => return,
        };
        let fetched = match bytes {
            Ok((bytes, entries)) => self.shared.install(&self.catalog, bytes, entries).await,
            Err(fetched) => fetched,
        };
        self.outcome.send_replace(Some(fetched));
    }

    /// Ends when no query waits, and none can start to: the download is then
    /// off the running ones, so the next query that needs it starts its own.
    async fn nobody_waits(&self) {
        loop {
            self.outcome.closed().await;
            let mut state = self.shared.state();
            if self.outcome.receiver_count() == 0 {
                self.leave(&mut state);
                return;
            }
        }
    }
}

impl<S: Storage> Shared<S> {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The checked body of `catalog` and the entries it lists, or what there is
    /// to say without them.
    async fn read(&self, catalog: &CatalogByName) -> Result<(Vec<u8>, Vec<CatalogEntry>), Fetched> {
        // The semaphore is never closed.
        let _slot = self.slots.acquire().await.ok();
        let path = &catalog.file.path;
        // Another query, a rotation or retention may have been here since the
        // plan's snapshot.
        {
            let registries = self.registries.read().await;
            let files = registries
                .get(&catalog.key.tenant_id)
                .map(|r| &r.catalog_files);
            match files {
                Some(files) if files.is_by_name(path) => {}
                Some(files) if files.get(path).is_some() => return Err(Fetched::Local),
                _ => return Err(Fetched::Gone),
            }
        }
        if self.state().quiet() {
            return Err(Fetched::Unreadable);
        }

        let key = catalog.key.remote_key(self.signal);
        let read = tokio::time::timeout(FETCH_TIME, self.storage.read_soon(&key)).await;
        let bytes = match read {
            Ok(Ok(bytes)) => {
                self.state().unanswered = None;
                bytes
            }
            Ok(Err(StorageError::NotFound)) => {
                self.state().unanswered = None;
                tracing::warn!(
                    key,
                    "remote storage no longer has this catalog; forgetting it"
                );
                let mut registries = self.registries.write().await;
                if let Some(registry) = registries.get_mut(&catalog.key.tenant_id) {
                    registry.catalog_files.drop_by_name(path);
                }
                return Err(Fetched::Gone);
            }
            Ok(Err(e @ StorageError::Unavailable(_))) => {
                self.no_answer(path, &key, &e.to_string());
                return Err(Fetched::Unreadable);
            }
            Err(_) => {
                let waited = format!("nothing within {} s", FETCH_TIME.as_secs());
                self.no_answer(path, &key, &waited);
                return Err(Fetched::Unreadable);
            }
            Ok(Err(e @ StorageError::Other(_))) => {
                let mut state = self.state();
                state.unanswered = None;
                state.refuse(path);
                drop(state);
                tracing::warn!(key, "cannot download a catalog: {e}");
                return Err(Fetched::Unreadable);
            }
        };

        match validate_catalog(&bytes, &catalog.key, self.own_machine, self.signal) {
            Ok(body) => Ok((bytes, body.entries.into_values().collect())),
            Err(reason) => {
                self.state().refused.insert(path.clone(), None);
                tracing::warn!(
                    key,
                    reason,
                    "a downloaded catalog failed its check; not asked for again until the restart"
                );
                Err(Fetched::Unreadable)
            }
        }
    }

    /// The store did not answer a download. When it is not the only catalog
    /// since the last answer, the store is left alone for a while.
    fn no_answer(&self, path: &Path, key: &str, what: &str) {
        let mut state = self.state();
        state.refuse(path);
        if state.quiet() {
            return;
        }
        let first = state.unanswered.get_or_insert_with(|| path.to_path_buf());
        let quiet = first != path;
        if quiet {
            state.quiet_until = Some(Instant::now() + QUIET_TIME);
        }
        drop(state);
        match quiet {
            true => tracing::warn!(
                key,
                "remote storage does not answer ({what}); no catalog is asked for during {} s, \
                 and queries answer without what they list",
                QUIET_TIME.as_secs()
            ),
            false => tracing::warn!(key, "cannot download a catalog: {what}"),
        }
    }

    /// Write the checked body to the local catalog directory and make the
    /// catalog a local file.
    async fn install(
        &self,
        catalog: &CatalogByName,
        bytes: Vec<u8>,
        entries: Vec<CatalogEntry>,
    ) -> Fetched {
        let path = catalog.file.path.clone();
        let size = ByteSize(bytes.len() as u64);
        let written = tokio::task::spawn_blocking(move || write_whole(&path, &bytes)).await;
        let path = &catalog.file.path;
        if let Err(e) = written.unwrap_or_else(|e| Err(std::io::Error::other(e))) {
            tracing::warn!(path = %path.display(), "cannot install a downloaded catalog: {e}");
            return Fetched::InMemory(Arc::new(entries));
        }

        let mut registries = self.registries.write().await;
        let files = registries
            .get_mut(&catalog.key.tenant_id)
            .map(|r| &mut r.catalog_files);
        let tracked = files
            .is_some_and(|files| files.by_name_installed(path, size) || files.get(path).is_some());
        drop(registries);
        if tracked {
            return Fetched::Local;
        }
        // Retention dropped it meanwhile, so nothing would ever delete the file.
        let path = path.clone();
        let removed = tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await;
        if let Ok(Err(e)) = removed {
            tracing::warn!(path = %catalog.file.path.display(), "cannot remove a catalog past the horizon: {e}");
        }
        Fetched::Gone
    }
}

impl State {
    fn refuse(&mut self, path: &Path) {
        let now = Instant::now();
        self.refused
            .retain(|_, until| until.is_none_or(|t| now < t));
        self.refused
            .insert(path.to_path_buf(), Some(now + QUIET_TIME));
    }
}

/// Put `bytes` at `path`, whole or not at all for any reader, without waiting
/// for the disk (module docs). The temporary name is not the one of
/// `file_registry::durable`, so a rotation to the same path cannot meet it;
/// the sweep of recovery knows it by its suffix all the same.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("fetched.tmp");
    let written = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Validate a downloaded catalog body against its remote key — the tenant
/// oracle for installs. The key's segments (date, tenant, filename
/// identity/fold) are trusted — they come from `remote_keys::parse_catalog_key`
/// on the LIST — the body is not, so every identifying axis must agree.
/// Returns the catalog, or `Err(reason)` (a description for the log) on any
/// mismatch. Checks:
/// container magic/CRC + framing-version, then the JSON envelope's
/// format-version (via `from_container_bytes`); envelope tenant/date/identity
/// equal the key's segments + filename fields; the entries fold (max seq,
/// min/max ts) equals the filename fields; and every entry's `remote_key` is a
/// well-formed SFST key on this machine AND this tenant AND this signal, whose
/// embedded `FileId` matches the entry's own `id` AND whose date matches the
/// catalog's date. Test-pinned in `recovery/tests.rs`: the arm-priority order
/// below and a real builder-rotation round-trip.
pub(crate) fn validate_catalog(
    bytes: &[u8],
    parsed: &ParsedCatalogKey,
    own_machine: MachineId,
    signal: &str,
) -> Result<Catalog, String> {
    let catalog = Catalog::from_container_bytes(bytes)
        .map_err(|e| format!("container parse failed: {e:#}"))?;

    if catalog.tenant_id != parsed.tenant_id {
        return Err("body tenant_id != key tenant".into());
    }
    if catalog.date != parsed.date {
        return Err("body date != key date".into());
    }
    if Identity::new(catalog.machine_id, catalog.instance_id) != parsed.identity {
        return Err("body identity != filename identity".into());
    }

    // Recompute the fold via the shared `Catalog::fold` — the single source
    // of the filename fields (the builder stamps, the validator checks; see
    // otel-catalog) — and compare against the key's filename fields.
    if catalog.fold()
        != (
            parsed.max_seq,
            parsed.min_timestamp_s,
            parsed.max_timestamp_s,
        )
    {
        return Err("entries fold != filename fields".into());
    }

    // Every entry must reference a well-formed SFST key on THIS signal, machine,
    // tenant, and date, whose `FileId` is the entry's own — a CRC-valid tampered
    // body must not redirect a fetch into another signal's/tenant's/machine's/
    // day's object, nor to a different file than the entry claims to describe.
    // Match arms ordered by diagnostic priority: foreign-machine > wrong-tenant >
    // FileId-mismatch > wrong-date > malformed.
    for (id, entry) in &catalog.entries {
        match crate::remote_keys::parse_sfst_key(&entry.remote_key, signal) {
            Some((key_id, _, _)) if key_id.machine_id != own_machine => {
                return Err("entry remote_key is a foreign-machine SFST key".into());
            }
            Some((_, tenant, _)) if tenant != catalog.tenant_id => {
                return Err("entry remote_key tenant != catalog tenant".into());
            }
            Some((key_id, _, _)) if key_id != *id => {
                return Err("entry remote_key FileId != entry id".into());
            }
            Some((_, _, key_date)) if key_date != catalog.date => {
                return Err("entry remote_key date != catalog date".into());
            }
            Some(_) => {}
            None => return Err("entry remote_key is not a well-formed SFST key".into()),
        }
    }

    Ok(catalog)
}

#[cfg(test)]
mod tests;
