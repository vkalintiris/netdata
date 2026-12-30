//! The shared pipeline builder and the logs binding.
//!
//! [`build_pipeline`] is the signal-neutral assembly recipe: it sets up the
//! per-signal disk dirs and tenant registries, spawns the catalog-builder
//! worker, runs the local recovery over the substrate-shared cleaner (what
//! needs remote storage runs after the start: `ledger/recovery.rs`), wires the
//! per-signal query handler (provided by the caller's `make_handler` closure),
//! and detaches the per-pipeline worker response streams into Signal-tagged
//! forwarders feeding the coordinator's merged channel. The caller pre-spawns
//! the per-signal indexer (it owns the concrete `Component` implementor) and
//! hands its handle in.
//!
//! [`build_logs_pipeline`] is the thin logs binding: it spawns the logs
//! [`Indexer`], builds the logs [`OtelLogsHandler`], and delegates to
//! [`build_pipeline`]. The traces binding lives in [`super::traces_pipeline`].
//! The reusable `Pipeline` shell and the lifecycle machinery live in
//! `file-lifecycle`.
//!
//! Consumers: `Ledger::new` (`mod.rs`) calls [`build_logs_pipeline`] for logs
//! and `build_traces_pipeline` (which delegates here) for traces.

use std::sync::Arc;

use file_registry::TenantId;
use otel_bridge::config::LifecycleConfig;
use otel_bridge::function::RawFunctionHandler;
use otel_bridge::signals::Signal;
use tokio::sync::{RwLock, mpsc};
use tokio_util::sync::CancellationToken;

use crate::event::PipelineResp;
use crate::indexer::{Indexer, IndexingOperations};
use file_lifecycle::ArgShim;
use file_lifecycle::Pipeline;
use file_lifecycle::catalog_builder::{CatalogBuilder, CatalogBuilderArgs};
use file_lifecycle::chunk::ChunkCache;
use file_lifecycle::component::ComponentHandle;
use file_lifecycle::ipc::{CleanerRequest, CleanerResponse, IndexerRequest, IndexerResponse};
use file_lifecycle::recovery::{
    LocalState, recover_retention, recover_wals, seed_from_catalog_files,
};
use file_lifecycle::registry::TenantRegistries;
use file_lifecycle::storage::OpendalStorage;

use super::OtelLogsHandler;
use file_lifecycle::catalog_fetch::CatalogFetch;
use file_lifecycle::remote_read::RemoteRead;

/// Minimum records per chunk when indexing an active logs WAL's prefix at
/// query time (traces use their own, `TRACES_CHUNK_MIN_ENTRIES`). A fixed
/// default for now; tuning is deferred with the rest of cache governance.
pub(crate) const CHUNK_MIN_ENTRIES: u64 = 16_384;

/// Assemble a pipeline for any signal; the module docs describe the steps.
///
/// `make_handler` is invoked once with the wrapped registries to produce the
/// signal's `(handler, arg_shim)`; the declaration is derived from the handler.
///
/// The shared cleaner is injected; this function owns only the per-signal
/// catalog builder. Nothing here asks remote storage anything: with
/// `storage_enabled`, the returned [`LocalState`] is what
/// `ledger/recovery.rs` compares with it once the ledger is ready.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_pipeline<F>(
    signal: Signal,
    config: &LifecycleConfig,
    own_machine: file_registry::MachineId,
    cancel: &CancellationToken,
    cleaner: &mut ComponentHandle<CleanerRequest, CleanerResponse>,
    storage_enabled: bool,
    mut indexer: ComponentHandle<IndexerRequest, IndexerResponse>,
    pipeline_tx: &mpsc::UnboundedSender<(Signal, PipelineResp)>,
    make_handler: F,
) -> anyhow::Result<(Pipeline, LocalState)>
where
    F: FnOnce(Arc<RwLock<TenantRegistries>>) -> (Arc<dyn RawFunctionHandler>, ArgShim),
{
    // The numeric axis (stamped into IPC requests + recovery) and the remote-key
    // segment (recovery keys + log lines) of this signal; the agnostic substrate
    // helpers below take these primitives, not the `Signal` enum.
    let pipeline_id = signal.pipeline_id();
    let segment = signal.segment();

    let wal_base_dir = config.wal.dir.clone();
    let index_base_dir = config.index.dir.clone();
    let catalog_base_dir = config.catalog.dir.clone();

    std::fs::create_dir_all(&wal_base_dir)?;
    std::fs::create_dir_all(&index_base_dir)?;
    std::fs::create_dir_all(&catalog_base_dir)?;

    let mut registries =
        TenantRegistries::new(wal_base_dir, index_base_dir, catalog_base_dir.clone());

    registries.discover_tenants();
    // Until the remote has answered, every query says that it may miss
    // remote data.
    registries.set_remote_catalogs_listed(!storage_enabled);

    // The log lines carry the segment so the two signals' startups stay
    // distinguishable.
    tracing::info!(signal = segment, "indexer spawned");

    let catalog_builder = ComponentHandle::spawn::<CatalogBuilder>(
        CatalogBuilderArgs {
            catalog_base_dir: catalog_base_dir.clone(),
            rotation_count: config.catalog.rotation_count,
            rotation_period: config.catalog.rotation_period,
        },
        cancel.child_token(),
    );
    tracing::info!(signal = segment, "catalog builder spawned");

    // Populate routing and run recovery per tenant.
    //
    // Recovery order matters:
    //   1. The WAL files of the last run: delete the indexed ones, index
    //      the others (`recover_wals`, which owns the order of its passes)
    //   2. Seed rotated / uploaded state from local catalog files
    //   3. Evaluate retention (rotated state already reflects disk)
    //   4. Take the tenant's part of the snapshot, over what is left
    let mut local = LocalState::new(pipeline_id, segment, own_machine);
    let mut seq_routes: Vec<(u64, TenantId)> = Vec::new();
    for (tenant_id, registry) in registries.iter_mut() {
        for file in registry.wal.archived_files() {
            seq_routes.push((file.id.seq, tenant_id.clone()));
        }
        for file in registry.sfst.values() {
            seq_routes.push((file.id.seq, tenant_id.clone()));
        }

        recover_wals(registry, &mut indexer, cleaner).await?;

        let catalogs = seed_from_catalog_files(registry, storage_enabled);

        let retention = config.index.retention.resolve(tenant_id.as_str());
        recover_retention(registry, pipeline_id, cleaner, &retention, storage_enabled).await?;
        local.take(registry, catalogs, &retention, &config.ingest);
    }

    tracing::info!(signal = segment, "recovery complete");

    for (seq, tenant_id) in seq_routes {
        // Routes were collected before recovery, which may have dropped the
        // seq since: an unindexable WAL untracked as an orphan, an empty WAL
        // whose registry entry the cleaner drain removed (its empty SFST is
        // never tracked), or an SFST the retention pass evicted. A route to
        // a seq with no entry would dangle for the process lifetime — route
        // only what survived.
        let survives = registries
            .tenants
            .get(&tenant_id)
            .is_some_and(|r| r.holds_seq(seq));
        if survives {
            registries.route_seq_to(seq, tenant_id);
        }
    }

    // Wrap registries for shared access between the run-loop and
    // spawned function-handler tasks. Recovery above ran against
    // the local owned value, so no lock contention happens until
    // a Call arrives.
    let registries = Arc::new(RwLock::new(registries));

    let (handler, arg_shim) = make_handler(registries.clone());
    let declaration = handler.declaration();

    // Detach the per-pipeline workers' response streams into signal-tagged
    // forwarders feeding the run-loop's single merged channel. The indexer is
    // fully drained by recovery (`recover_unindexed` → `batch_recover` recvs
    // every response), and nothing was sent to the catalog builder yet.
    //
    // The last `spawn_forwarder` arg is the tuple-variant constructor used as
    // `fn(T) -> PipelineResp` (`T` inferred from the receiver); adding a second
    // field to the variant would reject the coercion at compile time.
    let (indexer_tx, indexer_rx) = indexer.into_parts();
    let (catalog_builder_tx, catalog_builder_rx) = catalog_builder.into_parts();
    spawn_forwarder(
        indexer_rx,
        signal,
        pipeline_tx.clone(),
        PipelineResp::INDEXER_KIND,
        PipelineResp::Indexer,
    );
    spawn_forwarder(
        catalog_builder_rx,
        signal,
        pipeline_tx.clone(),
        PipelineResp::CATALOG_BUILDER_KIND,
        PipelineResp::CatalogBuilder,
    );

    let pipeline = Pipeline::new(
        signal.spec(),
        config.clone(),
        registries,
        indexer_tx,
        catalog_builder_tx,
        handler,
        declaration,
        arg_shim,
    );
    Ok((pipeline, local))
}

/// Build the logs pipeline: spawn the logs [`Indexer`], then delegate to
/// [`build_pipeline`] with a closure that constructs the logs
/// [`OtelLogsHandler`] (with the chunk cache and, when storage is enabled, the
/// remote-read cache) and the logs args→payload shim.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_logs_pipeline(
    signal: Signal,
    config: &LifecycleConfig,
    own_machine: file_registry::MachineId,
    cancel: &CancellationToken,
    cleaner: &mut ComponentHandle<CleanerRequest, CleanerResponse>,
    storage: Option<&OpendalStorage>,
    read_cache: Option<&file_cache::FileCache>,
    chunk_cache: Arc<ChunkCache>,
    indexing_operations: &IndexingOperations,
    pipeline_tx: &mpsc::UnboundedSender<(Signal, PipelineResp)>,
) -> anyhow::Result<(Pipeline, LocalState)> {
    // The logs indexer: its indexing operations decode ng-flatten log frames
    // into a full split-FST index.
    let indexer = ComponentHandle::spawn::<Indexer>(
        (signal, indexing_operations.clone()),
        cancel.child_token(),
    );

    // Owned clones for the handler closure: the handler needs its own
    // `RemoteRead` (storage + read cache). Both are cheap Arc-backed clones.
    let remote_storage = storage.cloned();
    let remote_cache = read_cache.cloned();
    // `status.settled_before` of the operations: records may still arrive
    // for times up to this long ago.
    let ingest_max_age = config.ingest.max_age;

    build_pipeline(
        signal,
        config,
        own_machine,
        cancel,
        cleaner,
        storage.is_some(),
        indexer,
        pipeline_tx,
        move |registries| {
            let remote = match (remote_storage, remote_cache) {
                (Some(s), Some(c)) => Some(remote_read(s, c, &registries, signal, own_machine)),
                _ => None,
            };
            // The operations (a body with `op`) read the same registries and
            // chunk cache; every other body reaches the existing handler as
            // before.
            let file_sets = super::rpc::FileSets::new(
                Arc::clone(&registries),
                Arc::clone(&chunk_cache),
                CHUNK_MIN_ENTRIES,
                remote.clone(),
            );
            let ops = super::rpc::LogsOpsHandler::new(file_sets, ingest_max_age);
            let otel_handler =
                OtelLogsHandler::new(registries, chunk_cache, CHUNK_MIN_ENTRIES, remote);
            let handler: Arc<dyn RawFunctionHandler> =
                Arc::new(super::rpc::LogsFunction::new(otel_handler, ops));
            (handler, super::rpc::patch_args_into_payload as ArgShim)
        },
    )
    .await
}

/// The remote-read capability of a signal's query path, present only when both
/// the storage handle and the read cache exist (remote storage enabled): the
/// handler fetches evicted SFSTs back through the cache, and the catalogs that
/// only the remote has into `registries`.
pub(super) fn remote_read(
    storage: OpendalStorage,
    cache: file_cache::FileCache,
    registries: &Arc<RwLock<TenantRegistries>>,
    signal: Signal,
    own_machine: file_registry::MachineId,
) -> RemoteRead {
    let catalogs = CatalogFetch::new(
        storage.clone(),
        Arc::clone(registries),
        signal.segment(),
        own_machine,
    );
    RemoteRead::new(storage, cache).with_catalogs(catalogs)
}

/// Forward a per-pipeline worker's responses into the shell's merged channel,
/// tagging each with the owning `Signal`. On source-channel close (the worker task
/// ended) it emits one [`PipelineResp::WorkerGone`] so the run-loop can treat a
/// dead worker as fatal, then exits.
fn spawn_forwarder<T: Send + 'static>(
    mut rx: mpsc::UnboundedReceiver<T>,
    signal: Signal,
    tx: mpsc::UnboundedSender<(Signal, PipelineResp)>,
    kind: &'static str,
    wrap: fn(T) -> PipelineResp,
) {
    tokio::spawn(async move {
        while let Some(item) = rx.recv().await {
            if tx.send((signal, wrap(item))).is_err() {
                return;
            }
        }
        let _ = tx.send((signal, PipelineResp::WorkerGone { kind }));
    });
}
