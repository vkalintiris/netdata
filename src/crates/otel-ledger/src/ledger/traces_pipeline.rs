//! The traces binding — the twin of the logs binding in
//! [`super::pipeline`]. It pre-spawns the shared
//! [`crate::indexer::Indexer`] for the **traces** signal, whose indexing
//! operations run [`ng_index::index_traces_file`] (full span columns,
//! `TIDX` trace-id index, `TBLM` trace-id bloom, `EVNB`/`LNKB` event/link
//! chunks), and delegates the rest to [`super::pipeline::build_pipeline`].
//! Only the signal, the handler, and the GET shim differ from logs.
//!
//! The handler is [`OtelTracesHandler`] (`rpc/traces/`), the `otel-traces`
//! Function. It shares the logs pipeline's chunk cache (seqs are
//! process-global, so `(seq, index)` keys never collide across signals) and
//! the shared download cache, but installs its own GET shim
//! ([`super::rpc::patch_traces_args_into_payload`]): it synthesizes a
//! payload only for the literal `info` token — the `{"info": {}}`
//! capability-discovery selector. A data GET is not rejected: the
//! bridge deserializes the absent payload from `{}` into the
//! selector-less `TracesMode::Functions` default view (every param
//! has a serde default, `last` via a custom `default_limit` fn) and
//! silently drops the GET's window args.
//!
//! Consumers: `Ledger::new` (`mod.rs`) builds this pipeline right after the
//! logs one; the registry/catalog/recovery machinery is
//! [`super::pipeline::build_pipeline`]'s, reused unchanged.

use otel_bridge::config::LifecycleConfig;
use otel_bridge::function::{HandlerAdapter, RawFunctionHandler};
use otel_bridge::signals::Signal;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::event::PipelineResp;
use crate::indexer::{Indexer, IndexingOperations};
use file_lifecycle::ArgShim;
use file_lifecycle::Pipeline;
use file_lifecycle::chunk::ChunkCache;
use file_lifecycle::component::ComponentHandle;
use file_lifecycle::ipc::{CleanerRequest, CleanerResponse};
use file_lifecycle::recovery::LocalState;
use file_lifecycle::storage::OpendalStorage;

use super::rpc::OtelTracesHandler;

/// Minimum spans per chunk when indexing an active traces WAL's prefix at
/// query time. Every query decodes the un-chunked tail (up to this many
/// spans) from scratch, at roughly 12 µs per span (measured with
/// `sfsq-cli` on a 5,000-span live WAL tail, 20-run average), so the
/// threshold bounds that per-request cost; the price is more, smaller
/// chunks, each indexed once and cached.
pub(crate) const TRACES_CHUNK_MIN_ENTRIES: u64 = 4_096;

/// Build the traces pipeline: spawn the shared [`Indexer`] for the traces
/// signal, then delegate to [`super::pipeline::build_pipeline`] with a closure
/// that wires the [`OtelTracesHandler`] (the `otel-traces` Function) and the
/// traces GET shim, with the remote-read cache when storage is enabled.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_traces_pipeline(
    signal: Signal,
    config: &LifecycleConfig,
    own_machine: file_registry::MachineId,
    cancel: &CancellationToken,
    cleaner: &mut ComponentHandle<CleanerRequest, CleanerResponse>,
    storage: Option<&OpendalStorage>,
    read_cache: Option<&file_cache::FileCache>,
    chunk_cache: Arc<ChunkCache>,
    prefixes: Arc<super::wal_prefix::WalPrefixes>,
    indexing_operations: &IndexingOperations,
    pipeline_tx: &mpsc::UnboundedSender<(Signal, PipelineResp)>,
) -> anyhow::Result<(Pipeline, LocalState)> {
    // The traces indexer: its indexing operations decode ng-flatten trace
    // frames (payload format 3) into a trace SFST (full span columns + TIDX +
    // TBLM + EVNB/LNKB).
    let indexer = ComponentHandle::spawn::<Indexer>(
        (signal, indexing_operations.clone()),
        cancel.child_token(),
    );

    // Owned clones for the handler closure: reading evicted files back needs
    // the storage client + the download cache every signal shares.
    let remote = storage.cloned().zip(read_cache.cloned());

    super::pipeline::build_pipeline(
        signal,
        config,
        own_machine,
        cancel,
        cleaner,
        storage.is_some(),
        indexer,
        pipeline_tx,
        move |registries| {
            let remote = remote.map(|(storage, cache)| {
                super::pipeline::remote_read(storage, cache, &registries, signal, own_machine)
            });
            let traces_handler = OtelTracesHandler::new(registries, chunk_cache, prefixes, remote);
            let handler: Arc<dyn RawFunctionHandler> =
                Arc::new(HandlerAdapter::new(traces_handler));
            // The traces-own GET shim: the literal `info` token →
            // `{"info": {}}`, anything else → no payload (the bridge then
            // deserializes `{}` into the default Functions view).
            (
                handler,
                super::rpc::patch_traces_args_into_payload as ArgShim,
            )
        },
    )
    .await
}
