//! The remote half of recovery: what remote storage has, against what the
//! local recovery ([`super::local`]) found on the disk. It never delays the
//! start: the ledger runs it after its `Ready`, in four steps per signal.
//!
//! 1. [`LocalState::take`], at the end of the local recovery: the snapshot
//!    that the rest works on.
//! 2. [`list_catalogs`], in a background task: the names of the catalogs on
//!    the remote. [`RemoteCatalogs::apply`], one event of the ledger's run
//!    loop, gives them to the registries at once: queries wait for nothing
//!    else.
//! 3. [`ask_remote`], the same task: every other question to the store.
//! 4. [`RemoteState::apply`], a second event, more only for files held back: what the answers change in the
//!    registries, and the uploads they call for.
//!
//! The two questions repeat until the store has answered; the two events ask
//! it nothing.
//!
//! What it settles:
//!
//! - The catalogs that only the remote has go to the registries by their names
//!   (`otel_catalog::Registry::add_by_name`); a query that needs one
//!   downloads it ([`crate::catalog_fetch`]). Until then
//!   [`TenantRegistries::remote_catalogs_listed`] is false.
//! - An index file whose catalog is on the remote is marked
//!   `remote_cataloged`. **This is the only source of that mark after a
//!   restart** (it is not persisted), and without it retention never deletes
//!   the local file.
//! - A local catalog that the remote lacks is uploaded, or, when the remote
//!   lacks an index file it names too, is no longer believed.
//! - An index file that the remote has and no catalog names is cataloged. One
//!   that the remote does not have is uploaded.
//!
//! Only files of the snapshot are acted on. What is made after it takes the
//! normal path (indexed, uploaded, cataloged), so nothing is uploaded or
//! cataloged twice. The backlog of uploads waits for the answers: before them
//! nobody can tell which files the remote has.
//!
//! Consumers (grep-verified): otel-ledger's `ledger/pipeline.rs` (the
//! snapshot), `ledger/recovery.rs` (the task and the event) and this crate's
//! `recovery/tests.rs`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDate;
use file_registry::{FileId, Identity, MachineId, SeqKey, TenantId, TimestampNs};
use futures::{StreamExt, TryStreamExt};
use otel_bridge::config::{IngestConfig, RetentionConfig};
use otel_catalog::Catalog;
use tokio_util::sync::CancellationToken;

use crate::ipc::{CatalogBuilderRequest, UploaderRequest};
use crate::registry::{Registry, TenantRegistries};
use crate::remote_keys::ParsedCatalogKey;
use crate::storage::{Storage, StorageError};

use super::now_ns;

/// The pause between two attempts at the store.
const RETRY_PAUSE: Duration = Duration::from_secs(30);
/// Questions to the store on their way at once.
const REQUESTS_AT_ONCE: usize = 64;

/// The oldest local index file of each process instance, by its seq.
///
/// It bounds what the remote is asked about: a catalog can hold back the
/// deletion of a local index file only if it reaches the oldest one OF ITS OWN
/// identity. Local index files can span this machine's earlier instances, and
/// one floor for all would compare seqs across them. The bound MUST NOT be the
/// catalog's date: after a downtime longer than `max_age`, an index file past
/// it is still local, and is deleted only once its catalog, by then old, is
/// confirmed.
pub(super) struct SeqFloors(HashMap<Identity, u64>);

impl SeqFloors {
    pub(super) fn of(registry: &Registry) -> Self {
        let mut floors = HashMap::new();
        for file in registry.sfst.values() {
            let identity = Identity::new(file.id.machine_id, file.id.instance_id);
            let floor = floors.entry(identity).or_insert(file.id.seq);
            *floor = file.id.seq.min(*floor);
        }
        Self(floors)
    }

    fn reached_by(&self, key: &ParsedCatalogKey) -> bool {
        let floor = self.0.get(&key.identity);
        floor.is_some_and(|floor| key.max_seq >= *floor)
    }
}

/// A local catalog that can name index files which are still local.
pub struct LocalCatalog {
    path: PathBuf,
    key: ParsedCatalogKey,
    /// Every index file it names.
    seqs: Vec<u64>,
    /// Those that are still local, with their remote keys.
    still_local: Vec<(u64, String)>,
}

impl LocalCatalog {
    /// `None` when the catalog is below its floor.
    pub(super) fn of(
        registry: &Registry,
        floors: &SeqFloors,
        path: &Path,
        key: &ParsedCatalogKey,
        catalog: &Catalog,
    ) -> Option<Self> {
        if !floors.reached_by(key) {
            return None;
        }
        let still_local: Vec<(u64, String)> = catalog
            .entries
            .values()
            .filter(|entry| is_local(registry, SeqKey::from(&entry.id)))
            .map(|entry| (entry.id.seq, entry.remote_key.clone()))
            .collect();
        Some(Self {
            path: path.to_path_buf(),
            key: key.clone(),
            seqs: catalog.entries.values().map(|entry| entry.id.seq).collect(),
            still_local,
        })
    }
}

/// Whether the index file of `key`, and no other of its seq, is local.
fn is_local(registry: &Registry, key: SeqKey) -> bool {
    let file = registry.sfst.get(key.seq);
    file.is_some_and(|file| SeqKey::from(&file.id) == key)
}

/// An index file that no local catalog names.
#[derive(Clone)]
struct BacklogFile {
    id: FileId,
    min_timestamp_s: u32,
    max_timestamp_s: u32,
}

/// What the local recovery of a signal left: the snapshot that the remote is
/// compared with.
pub struct LocalState {
    pipeline_id: u16,
    signal: &'static str,
    own_machine: MachineId,
    tenants: Vec<LocalTenant>,
}

struct LocalTenant {
    tenant_id: TenantId,
    catalogs: Vec<LocalCatalog>,
    /// The names of those: they name no file of the backlog.
    known: HashSet<ParsedCatalogKey>,
    backlog: Vec<BacklogFile>,
    /// The days before today whose index files are listed for the backlog.
    list_days: u32,
    /// The days before today whose catalogs stay under retention.
    catalog_days: u32,
}

impl LocalState {
    pub fn new(pipeline_id: u16, signal: &'static str, own_machine: MachineId) -> Self {
        Self {
            pipeline_id,
            signal,
            own_machine,
            tenants: Vec::new(),
        }
    }

    /// Add a tenant after its local recovery, with the catalogs that
    /// [`super::seed_from_catalog_files`] read.
    pub fn take(
        &mut self,
        registry: &Registry,
        catalogs: Vec<LocalCatalog>,
        retention: &RetentionConfig,
        ingest: &IngestConfig,
    ) {
        let backlog = registry.unuploaded_ids().into_iter().filter_map(|id| {
            let summary = &registry.sfst.get(id.seq)?.summary;
            Some(BacklogFile {
                id,
                min_timestamp_s: summary.min_timestamp_s,
                max_timestamp_s: summary.max_timestamp_s,
            })
        });
        let catalog_days = crate::helpers::catalog_retention_days(retention);
        self.tenants.push(LocalTenant {
            tenant_id: registry.catalog_files.tenant_id().clone(),
            known: catalogs.iter().map(|c| c.key.clone()).collect(),
            catalogs,
            backlog: backlog.collect(),
            list_days: catalog_days.min(ingest.reconcile_days()),
            catalog_days,
        });
    }
}

/// What the remote answered about a [`LocalState`].
pub struct RemoteState {
    pipeline_id: u16,
    signal: &'static str,
    tenants: Vec<RemoteTenant>,
}

/// This machine's catalogs on the remote, by name.
#[derive(Clone)]
pub struct RemoteCatalogs(Vec<ParsedCatalogKey>);

struct RemoteTenant {
    tenant_id: TenantId,
    /// Index files that a catalog on the remote names.
    cataloged: Vec<SeqKey>,
    /// Index files on the remote that no catalog names, with the date and the
    /// key they are listed under.
    uncataloged: Vec<(SeqKey, NaiveDate, String)>,
    /// Index files that a local catalog names and the remote lacks, like the
    /// catalog.
    disproved: Vec<SeqKey>,
    /// Local catalogs to upload.
    catalogs: Vec<LocalCatalog>,
    /// Index files that no catalog names, all of them: those of the lists
    /// above are taken out when the uploads are made.
    backlog: Vec<FileId>,
}

/// The requests that a [`RemoteState`] calls for.
#[derive(Default)]
pub struct Requests {
    pub uploads: Vec<UploaderRequest>,
    pub entries: Vec<CatalogBuilderRequest>,
}

/// List the catalogs that this machine has on the remote, until the store
/// answers; `None` when `cancel` ends it. `op_timeout` bounds one attempt.
pub async fn list_catalogs<S: Storage>(
    storage: &S,
    local: &LocalState,
    op_timeout: Duration,
    cancel: &CancellationToken,
) -> Option<RemoteCatalogs> {
    let remote = Remote {
        storage,
        op_timeout,
    };
    let signal = local.signal;
    let list = || remote.catalogs(signal, local.own_machine);
    let step = "list its catalogs";
    let until = "queries answer from local data only, and nothing of the last run is uploaded \
                 or deleted";
    let keys = until_answered(signal, step, until, list, cancel).await?;
    tracing::info!(
        signal,
        catalogs = keys.len(),
        "remote storage: catalogs listed"
    );
    Some(RemoteCatalogs(keys))
}

/// Ask the store everything else that recovery needs to know about `local`,
/// until it answers or `cancel` ends it, and give `settled` the answers:
/// mostly once. The files that a catalog which cannot be read may name are
/// held back, asked about again, and settled later. `op_timeout` bounds each
/// question.
pub async fn ask_remote<S: Storage>(
    storage: &S,
    mut local: LocalState,
    catalogs: &RemoteCatalogs,
    op_timeout: Duration,
    cancel: &CancellationToken,
    mut settled: impl FnMut(RemoteState),
) {
    let remote = Remote {
        storage,
        op_timeout,
    };
    let on_remote: HashSet<&ParsedCatalogKey> = catalogs.0.iter().collect();
    let step = "compare it with the local files";
    let until = "nothing of the last run is uploaded or deleted";
    loop {
        let ask = || remote.ask(&local, &on_remote);
        let Some(answers) = until_answered(local.signal, step, until, ask, cancel).await else {
            return;
        };
        let mut state = RemoteState {
            pipeline_id: local.pipeline_id,
            signal: local.signal,
            tenants: Vec::new(),
        };
        let mut held = Vec::new();
        for (tenant, answer) in local.tenants.into_iter().zip(answers) {
            let (tenant, rest) = answer.of(tenant);
            state.tenants.push(tenant);
            held.extend(rest);
        }
        settled(state);
        if held.is_empty() {
            return;
        }
        local.tenants = held;
        let pause = tokio::time::sleep(RETRY_PAUSE);
        if cancel.run_until_cancelled(pause).await.is_none() {
            return;
        }
    }
}

/// Repeat `attempt` every [`RETRY_PAUSE`] until it succeeds, with one warning
/// per failure: which `step` failed, and what holds `until` it succeeds.
async fn until_answered<T, F: Future<Output = Result<T, String>>>(
    signal: &str,
    step: &str,
    until: &str,
    attempt: impl Fn() -> F,
    cancel: &CancellationToken,
) -> Option<T> {
    let started = tokio::time::Instant::now();
    let repeat = async {
        let mut number: u64 = 1;
        loop {
            match attempt().await {
                Ok(answer) => return answer,
                Err(error) => tracing::warn!(
                    signal,
                    "remote storage: attempt {number} to {step} failed, {} s after the first one \
                     began: {error}; until it succeeds, {until}; next attempt in {} s",
                    started.elapsed().as_secs(),
                    RETRY_PAUSE.as_secs()
                ),
            }
            tokio::time::sleep(RETRY_PAUSE).await;
            number += 1;
        }
    };
    cancel.run_until_cancelled(repeat).await
}

/// The answers about one tenant.
#[derive(Default)]
struct Answers {
    cataloged: Vec<SeqKey>,
    uncataloged: Vec<(SeqKey, NaiveDate, String)>,
    disproved: Vec<SeqKey>,
    /// Positions in [`LocalTenant::catalogs`].
    to_upload: HashSet<usize>,
    /// Files of the backlog that a catalog which could not be read may name.
    held: HashSet<SeqKey>,
}

impl Answers {
    /// What is settled of `tenant`, and what is left of it to ask about.
    fn of(self, tenant: LocalTenant) -> (RemoteTenant, Option<LocalTenant>) {
        let (held, backlog): (Vec<_>, Vec<_>) = tenant
            .backlog
            .into_iter()
            .partition(|file| self.held.contains(&SeqKey::from(&file.id)));
        let catalogs = tenant.catalogs.into_iter().enumerate();
        let settled = RemoteTenant {
            tenant_id: tenant.tenant_id.clone(),
            cataloged: self.cataloged,
            uncataloged: self.uncataloged,
            disproved: self.disproved,
            catalogs: catalogs
                .filter(|(i, _)| self.to_upload.contains(i))
                .map(|(_, catalog)| catalog)
                .collect(),
            backlog: backlog.iter().map(|file| file.id).collect(),
        };
        let rest = (!held.is_empty()).then(|| LocalTenant {
            catalogs: Vec::new(),
            backlog: held,
            ..tenant
        });
        (settled, rest)
    }
}

struct Remote<'a, S> {
    storage: &'a S,
    op_timeout: Duration,
}

impl<S: Storage> Remote<'_, S> {
    /// One question, within the time it may take; a store that hangs ends the
    /// attempt.
    async fn within<T>(
        &self,
        what: &str,
        question: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<Result<T, StorageError>, String> {
        let answer = tokio::time::timeout(self.op_timeout, question).await;
        answer.map_err(|_| {
            format!(
                "{what}: no answer within {:?} (remote_storage.startup_op_timeout)",
                self.op_timeout
            )
        })
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let what = format!("LIST of {prefix}");
        let listed = self.within(&what, self.storage.list(prefix)).await?;
        listed.map_err(|e| format!("{what}: {e}"))
    }

    /// One attempt: the answers about each tenant, in the order of `local`.
    async fn ask(
        &self,
        local: &LocalState,
        on_remote: &HashSet<&ParsedCatalogKey>,
    ) -> Result<Vec<Answers>, String> {
        let mut answers = Vec::with_capacity(local.tenants.len());
        for tenant in &local.tenants {
            answers.push(self.ask_about(local, tenant, on_remote).await?);
        }
        Ok(answers)
    }

    /// The catalogs that this machine has on the remote, by a LIST of the
    /// signal's whole prefix.
    ///
    /// The prefix is shared by every machine that uses the location (D6), so
    /// the LIST is filtered here to this machine's own: any instance of it, as
    /// a restart or a wipe changes the instance and not the machine. The list
    /// is in memory whole before the filter, in the order of 100 MB for 10^6
    /// catalogs of the location.
    async fn catalogs(
        &self,
        signal: &str,
        own_machine: MachineId,
    ) -> Result<Vec<ParsedCatalogKey>, String> {
        let keys = self
            .list(&crate::remote_keys::catalog_prefix(signal))
            .await?;
        let mut own = Vec::new();
        for key in keys {
            // A directory placeholder, which the `Storage` contract allows.
            if key.ends_with('/') {
                continue;
            }
            match crate::remote_keys::parse_catalog_key(&key, signal) {
                Some(parsed) if parsed.identity.machine_id == own_machine => own.push(parsed),
                Some(_) => {}
                None => tracing::warn!(key, "not the name of a catalog; skipping"),
            }
        }
        Ok(own)
    }

    async fn ask_about(
        &self,
        local: &LocalState,
        tenant: &LocalTenant,
        on_remote: &HashSet<&ParsedCatalogKey>,
    ) -> Result<Answers, String> {
        let mut answers = Answers::default();
        let today = chrono::Utc::now().date_naive();
        let cutoff = otel_catalog::retention_cutoff(tenant.catalog_days, today);
        for (i, catalog) in tenant.catalogs.iter().enumerate() {
            // The marks go by the catalog's own identity (it has one by
            // construction), not by the running process's.
            let own = |seq: u64| SeqKey::new(catalog.key.identity, seq);
            if on_remote.contains(&catalog.key) {
                let named = catalog.still_local.iter().map(|(seq, _)| own(*seq));
                answers.cataloged.extend(named);
                continue;
            }
            // Retention is about to delete it: an upload would race with that.
            if cutoff.is_some_and(|cutoff| catalog.key.date < cutoff) {
                continue;
            }
            // Once the catalog is on the remote, its index files may be
            // deleted here. So it goes there only when the remote has every
            // index file it names that is still local: true when a stop came
            // before its upload, false when the remote is not the one it was
            // written for (a new or an emptied bucket). An index file that is
            // not local any more cannot be lost here, so it does not hold the
            // catalog back.
            let missing = self.missing(&catalog.still_local).await?;
            if missing.is_empty() {
                answers.to_upload.insert(i);
                continue;
            }
            // For these the catalog says what is not true of this remote: they
            // are uploaded again, and a new catalog will name them. This one
            // waits for a later start, when they are there.
            tracing::warn!(
                path = %catalog.path.display(),
                "the remote has neither this catalog nor {} of the {} local index file(s) it \
                 names: not uploading it; those index files are uploaded again",
                missing.len(),
                catalog.still_local.len(),
            );
            answers.disproved.extend(missing.into_iter().map(own));
        }

        let mut backlog: HashSet<SeqKey> = tenant
            .backlog
            .iter()
            .map(|file| SeqKey::from(&file.id))
            .collect();
        if !backlog.is_empty() {
            let (named, unsure) = self.named_by_remote(local, tenant, on_remote).await?;
            answers.cataloged.extend(named.intersection(&backlog));
            backlog.retain(|key| !named.contains(key) && !unsure.contains(key));
            answers.held = &unsure - &named;
        }
        if !backlog.is_empty() {
            answers.uncataloged = self.uploaded(local.signal, tenant, &backlog).await;
        }
        Ok(answers)
    }

    /// The seqs of `files` (seq and remote key) that the remote is not known
    /// to have. A `stat` that fails counts as "not there": the file is then
    /// uploaded again, which writes the same bytes to the same key.
    async fn missing(&self, files: &[(u64, String)]) -> Result<Vec<u64>, String> {
        let stat = async |(seq, key): &(u64, String)| {
            let stat = self.storage.stat(key);
            let there = match self.within(&format!("stat of {key}"), stat).await? {
                Ok(()) => true,
                Err(StorageError::NotFound) => false,
                Err(e) => {
                    tracing::warn!(remote_key = %key, "stat of an index file failed: {e}");
                    false
                }
            };
            Ok::<_, String>((!there).then_some(*seq))
        };
        let mut stats = Vec::with_capacity(files.len());
        for file in files {
            stats.push(stat(file));
        }
        let missing: Vec<Option<u64>> = futures::stream::iter(stats)
            .buffered(REQUESTS_AT_ONCE)
            .try_collect()
            .await?;
        Ok(missing.into_iter().flatten().collect())
    }

    /// The index files that catalogs known only to the remote name, of those
    /// catalogs that can name a file of `tenant`'s backlog: the same process
    /// instance wrote them, they reach the file's seq, and their time range
    /// meets the file's. There are such when the local catalogs were lost and
    /// the index files were not. One that is gone or damaged names nothing, and
    /// its files are cataloged again. The files that one which cannot be read
    /// may name are returned apart: a new catalog of them can get its name, and
    /// would replace it on the remote, with it the only mention of the files
    /// that are not local any more.
    async fn named_by_remote(
        &self,
        local: &LocalState,
        tenant: &LocalTenant,
        on_remote: &HashSet<&ParsedCatalogKey>,
    ) -> Result<(HashSet<SeqKey>, HashSet<SeqKey>), String> {
        let mut by_identity: HashMap<Identity, Vec<&BacklogFile>> = HashMap::new();
        for file in &tenant.backlog {
            let identity = Identity::new(file.id.machine_id, file.id.instance_id);
            by_identity.entry(identity).or_default().push(file);
        }
        let may_name = |key: &ParsedCatalogKey| {
            let mut files = Vec::new();
            if key.tenant_id != tenant.tenant_id || tenant.known.contains(key) {
                return files;
            }
            for file in by_identity.get(&key.identity).into_iter().flatten() {
                if file.id.seq <= key.max_seq
                    && file.min_timestamp_s <= key.max_timestamp_s
                    && file.max_timestamp_s >= key.min_timestamp_s
                {
                    files.push(SeqKey::from(&file.id));
                }
            }
            files
        };
        let read = async |(parsed, files): (&ParsedCatalogKey, Vec<SeqKey>)| {
            let key = parsed.remote_key(local.signal);
            let read = self.storage.read(&key);
            let read = self.within(&format!("read of {key}"), read).await?;
            let catalog = match read {
                Ok(bytes) => {
                    let own = local.own_machine;
                    crate::catalog_fetch::validate_catalog(&bytes, parsed, own, local.signal)
                }
                Err(StorageError::NotFound) => Err("it is gone".to_string()),
                Err(e) => {
                    tracing::warn!(
                        key,
                        "cannot read a catalog on the remote: {e}; the {} local index file(s) \
                         that it may name are not uploaded or deleted; asking again in {} s",
                        files.len(),
                        RETRY_PAUSE.as_secs()
                    );
                    return Ok((Vec::new(), files));
                }
            };
            let mut named = Vec::new();
            match catalog {
                Ok(catalog) => named.extend(catalog.entries.values().map(|e| SeqKey::from(&e.id))),
                Err(e) => tracing::warn!(key, "a catalog on the remote is of no use: {e}"),
            }
            Ok::<_, String>((named, Vec::new()))
        };
        let mut reads = Vec::new();
        for key in on_remote {
            let files = may_name(key);
            if !files.is_empty() {
                reads.push(read((key, files)));
            }
        }
        let read: Vec<(Vec<SeqKey>, Vec<SeqKey>)> = futures::stream::iter(reads)
            .buffer_unordered(REQUESTS_AT_ONCE)
            .try_collect()
            .await?;
        let (mut named, mut unsure) = (HashSet::new(), HashSet::new());
        for (names, files) in read {
            named.extend(names);
            unsure.extend(files);
        }
        Ok((named, unsure))
    }

    /// Which files of `backlog` the remote has, by one LIST per day from today
    /// back [`LocalTenant::list_days`] days: the smaller of the catalogs'
    /// retention and the ingestion window (`ingest.reconcile_days()`, itself
    /// capped). A file uploaded before that is not found and is uploaded
    /// again: the same object once more, never a lost catalog entry. So is one
    /// of a day whose LIST fails, which must not hold everything else back.
    async fn uploaded(
        &self,
        signal: &str,
        tenant: &LocalTenant,
        backlog: &HashSet<SeqKey>,
    ) -> Vec<(SeqKey, NaiveDate, String)> {
        let today = chrono::Utc::now().date_naive();
        let list_day = async |date: NaiveDate| {
            let prefix = crate::remote_keys::sfst_prefix(signal, &tenant.tenant_id, date);
            let mut found = Vec::new();
            let keys = self.list(&prefix).await.unwrap_or_else(|e| {
                tracing::warn!("{e}; the files of that day are uploaded again");
                Vec::new()
            });
            for key in keys {
                let filename = key.strip_prefix(prefix.as_str()).unwrap_or(&key);
                // The full identity is compared: another machine's file (D6),
                // or another instance's at the same seq, is another file.
                let file = FileId::parse(Path::new(filename)).map(|id| SeqKey::from(&id));
                if let Some(file) = file.filter(|file| backlog.contains(file)) {
                    found.push((file, date, key));
                }
            }
            found
        };
        let mut days = Vec::new();
        for back in 0..=tenant.list_days {
            days.extend(otel_catalog::retention_cutoff(back, today).map(&list_day));
        }
        let found: Vec<_> = futures::stream::iter(days)
            .buffered(REQUESTS_AT_ONCE)
            .collect()
            .await;
        found.into_iter().flatten().collect()
    }
}

impl RemoteCatalogs {
    /// Give `registries` the names of the catalogs that they lack. In memory
    /// only, but for the directories of a tenant that is new here.
    /// `retention_of` gives a tenant's retention.
    pub fn apply(
        self,
        registries: &mut TenantRegistries,
        retention_of: impl Fn(&TenantId) -> RetentionConfig,
    ) {
        let today = chrono::Utc::now().date_naive();
        let mut cutoffs: HashMap<TenantId, Option<NaiveDate>> = HashMap::new();
        for key in self.0 {
            let cutoff = *cutoffs.entry(key.tenant_id.clone()).or_insert_with(|| {
                let days = crate::helpers::catalog_retention_days(&retention_of(&key.tenant_id));
                otel_catalog::retention_cutoff(days, today)
            });
            if cutoff.is_some_and(|cutoff| key.date < cutoff) {
                continue;
            }
            let registry = registries.get_or_create(&key.tenant_id);
            registry.catalog_files.add_by_name(
                key.date,
                key.identity,
                key.max_seq,
                key.min_timestamp_s,
                key.max_timestamp_s,
            );
        }
        registries.set_remote_catalogs_listed(true);
    }
}

impl RemoteState {
    /// Make `registries` know what the remote has of the local files, and
    /// return the requests this calls for. In memory only.
    ///
    /// Retention and the running path may have changed the registries since
    /// the snapshot, so each file is acted on only if it is still there.
    pub fn apply(self, registries: &mut TenantRegistries) -> Requests {
        let mut requests = Requests::default();
        for tenant in self.tenants {
            if let Some(registry) = registries.get_mut(&tenant.tenant_id) {
                tenant.apply(self.pipeline_id, self.signal, registry, &mut requests);
            }
        }
        requests
    }
}

impl RemoteTenant {
    fn apply(
        self,
        pipeline_id: u16,
        signal: &str,
        registry: &mut Registry,
        requests: &mut Requests,
    ) {
        let mut to_upload = self.backlog;
        for key in self.disproved {
            let file = registry.sfst.get(key.seq);
            to_upload.extend(
                file.map(|file| file.id)
                    .filter(|id| SeqKey::from(id) == key),
            );
            registry.forget_catalog_claims([key]);
        }

        let mut confirmed = 0usize;
        for key in self.cataloged {
            if is_local(registry, key) {
                registry.mark_uploaded(key);
                registry.mark_remote_cataloged([key]);
                confirmed += 1;
            }
        }

        let uploaded_at_ns = TimestampNs(now_ns());
        let mut entries = 0usize;
        for (key, date, remote_key) in self.uncataloged {
            // The registry has the summary fields, so the file is not read
            // again. The entry takes the local file only when that is the
            // listed one: never another instance's at the same seq.
            let file = registry.sfst.get(key.seq);
            let Some(file) = file.filter(|file| SeqKey::from(&file.id) == key) else {
                continue;
            };
            let entry = crate::helpers::build_catalog_entry(file, remote_key, uploaded_at_ns, None);
            registry.mark_uploaded(key);
            requests.entries.push(CatalogBuilderRequest::AddEntry {
                tenant_id: self.tenant_id.clone(),
                date,
                entry,
            });
            entries += 1;
        }

        let mut catalogs = 0usize;
        for catalog in self.catalogs {
            let file = registry.catalog_files.get(&catalog.path);
            if file.is_none_or(|file| file.is_pending_deletion()) {
                continue;
            }
            requests.uploads.push(UploaderRequest::UploadCatalog {
                pipeline_id,
                remote_key: catalog.key.remote_key(signal),
                local_path: catalog.path,
                identity: catalog.key.identity,
                seqs: catalog.seqs,
            });
            catalogs += 1;
        }

        let mut files = 0usize;
        for id in to_upload {
            let key = SeqKey::from(&id);
            if !is_local(registry, key) || registry.is_uploaded(key) {
                continue;
            }
            let tenant_id = &self.tenant_id;
            let request = crate::helpers::sfst_upload_request(registry, signal, tenant_id, id);
            requests.uploads.extend(request);
            files += 1;
        }

        if confirmed + entries + catalogs + files > 0 {
            tracing::info!(
                signal,
                tenant = %self.tenant_id,
                "of the local index files, {confirmed} are in a catalog on the remote and \
                 {entries} are on the remote without one; uploading {files} index file(s) and \
                 {catalogs} catalog(s)",
            );
        }
    }
}
