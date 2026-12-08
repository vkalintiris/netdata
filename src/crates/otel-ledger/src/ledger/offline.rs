//! Offline driver of the `otel-logs` handler, for development tools only
//! (the `logs_judge` example). Not part of the shipped plugin.
//!
//! [`LogsJudge::open`] builds the logs registries from a copy of a plugin's
//! WAL and index directories and wraps them in the production
//! [`OtelLogsHandler`] (same chunk cache size and chunk `min_entries`, no
//! remote storage). [`LogsJudge::answer`] runs one request payload through
//! `on_call` and serializes the response the way
//! `otel_bridge::function::HandlerAdapter::handle_raw` does.
//!
//! The inputs are only read. The plugin's own startup recovery is not used,
//! because it changes files: it sweeps `.tmp` files, creates directories,
//! indexes recovered WALs into new SFSTs and deletes WALs and evicted SFSTs.
//! Instead, per tenant:
//!
//! - SFSTs: `sfst::Registry::recover` (a directory scan plus a read-only
//!   mapping of each file's summary), as at plugin startup.
//! - WALs: each file gets the registry state that the writer's `Created` and
//!   `Synced` events give a live ledger, applied through
//!   `wal::Registry::apply_event`. The durable prefix is the last whole frame
//!   (a torn tail is left out), and the log-data range comes from indexing
//!   that prefix in memory. A recovered WAL entry has neither, so the live
//!   query path would never select it.
//! - Catalogs: not loaded. Without remote storage the handler never reads
//!   them.
//!
//! The operations handler (a body with `op`, `super::rpc::LogsOpsHandler`)
//! reads the same registries and chunk cache: [`LogsJudge::answer_op`]
//! answers one operation, [`rows_check`] compares the `rows` operation with
//! the existing request (the `logs_rows_check` example), [`stats_check`]
//! compares the `stats` operation with it (the `logs_stats_check` example),
//! [`record_check`] reads rows of `rows` again with `record` (the
//! `logs_record_check` example), [`search_check`] compares the `search`
//! operation with `rows` and `stats` (the `logs_search_check` example), and
//! [`ops_judge`] walks the questions of the operations' reference corpus
//! (the `logs_ops_judge` example).

pub mod ops_judge;
pub mod record_check;
pub mod rows_check;
pub mod search_check;
pub mod stats_check;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use file_lifecycle::chunk::ChunkCache;
use file_lifecycle::registry::{Registry, TenantRegistries};
use file_registry::{ByteSize, FileDir, TenantId, TimestampNs};
use otel_bridge::function::{FunctionCallContext, FunctionHandler, ProgressState};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use super::OtelLogsHandler;

const NS_PER_S: u64 = 1_000_000_000;

/// A wall-time budget no question of the reference corpus reaches.
const FIXED_BUDGET: std::time::Duration = std::time::Duration::from_secs(3_600);

/// What [`LogsJudge::open`] loaded, per tenant.
#[derive(Debug, Default, Clone)]
pub struct OpenStats {
    pub tenants: usize,
    pub sfst_files: usize,
    /// WAL files that have records and are visible to queries.
    pub wal_files: usize,
    /// WAL files left out: unreadable, corrupt, or without records.
    pub wal_skipped: usize,
}

/// One answered request.
pub struct LogsAnswer {
    /// The response body, byte for byte what the plugin sends for the call.
    pub bytes: Vec<u8>,
    /// The sources the engine scanned: sealed SFSTs, in-memory WAL chunks
    /// and WAL tails (the handler's progress total; there are no remote
    /// downloads offline).
    pub sources: usize,
}

/// The production `otel-logs` handler over registries built read-only from
/// on-disk directories.
pub struct LogsJudge {
    handler: OtelLogsHandler,
    ops: super::rpc::LogsOpsHandler,
    registries: Arc<RwLock<TenantRegistries>>,
    chunk_cache: Arc<ChunkCache>,
}

/// The operations over the registries, with the plugin's budgets.
fn ops_over(
    registries: &Arc<RwLock<TenantRegistries>>,
    chunk_cache: &Arc<ChunkCache>,
) -> super::rpc::LogsOpsHandler {
    super::rpc::LogsOpsHandler::new(
        super::rpc::FileSets::new(
            Arc::clone(registries),
            Arc::clone(chunk_cache),
            super::pipeline::CHUNK_MIN_ENTRIES,
            None,
        ),
        // The ingest's default acceptance age.
        std::time::Duration::from_secs(24 * 3600),
    )
}

impl LogsJudge {
    /// Load the registries from `{wal_dir}/{tenant}` and `{sfst_dir}/{tenant}`.
    /// With `tenant` set only that tenant is loaded; otherwise every tenant
    /// subdirectory of either base directory is, as the plugin does.
    pub fn open(
        wal_dir: &Path,
        sfst_dir: &Path,
        tenant: Option<&str>,
    ) -> anyhow::Result<(Self, OpenStats)> {
        let tenant_ids = match tenant {
            Some(t) => vec![TenantId::from(t)],
            None => discover_tenants(&[wal_dir, sfst_dir])?,
        };

        // The catalog base is never read: catalogs feed only the remote plan.
        let mut tr = TenantRegistries::new(
            wal_dir.to_path_buf(),
            sfst_dir.to_path_buf(),
            PathBuf::from("/nonexistent/otel-logs-judge/catalog"),
        );
        let mut stats = OpenStats::default();
        for tenant_id in tenant_ids {
            let registry = load_tenant(wal_dir, sfst_dir, &tenant_id, &mut stats)?;
            tr.tenants.insert(tenant_id, registry);
            stats.tenants += 1;
        }

        let registries = Arc::new(RwLock::new(tr));
        let chunk_cache = Arc::new(ChunkCache::new(super::CHUNK_CACHE_BYTES));
        let ops = ops_over(&registries, &chunk_cache);
        let handler = OtelLogsHandler::new(
            Arc::clone(&registries),
            Arc::clone(&chunk_cache),
            super::pipeline::CHUNK_MIN_ENTRIES,
            None,
        );
        Ok((
            Self {
                handler,
                ops,
                registries,
                chunk_cache,
            },
            stats,
        ))
    }

    /// The same judge with the operations' budgets fixed so that the parts of
    /// a question do not depend on the machine's pace: a `rows`, `stats` or
    /// `suggest` question is answered in one call (a `rows` page stops only
    /// when it is full), as far as its window allows. The reference corpus
    /// of the operations is answered this way; timings use the production
    /// budgets of [`Self::open`].
    pub fn with_fixed_budgets(mut self) -> Self {
        self.ops = self
            .ops
            .with_budget(FIXED_BUDGET)
            .with_stats_first_files(usize::MAX)
            .with_suggest_deadline(FIXED_BUDGET);
        self
    }

    /// Answer one request of the operations (a body with `op`) as JSON; an
    /// `Err` is a request the plugin would refuse or fail.
    pub async fn answer_op(&self, body: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        rows_check::answer_op(&self.ops, body).await
    }

    /// Walk one `rows` question and the existing request that asks the same,
    /// page by page, and compare the records ([`rows_check`]).
    pub async fn check_rows(&self, case: &rows_check::Case) -> anyhow::Result<rows_check::Outcome> {
        rows_check::check(&self.handler, &self.ops, case).await
    }

    /// Walk one question with `rows` and read its rows again with `record`
    /// ([`record_check`]).
    pub async fn check_records(
        &self,
        case: &record_check::Case,
    ) -> anyhow::Result<record_check::Outcome> {
        record_check::check(&self.ops, case).await
    }

    /// Walk one `stats` question and the existing request that asks the
    /// same, and compare the counts ([`stats_check`]).
    pub async fn check_stats(
        &self,
        case: &stats_check::Case,
    ) -> anyhow::Result<stats_check::Outcome> {
        stats_check::check(&self.handler, &self.ops, case).await
    }

    /// Ask one question with `search` under the case's budget and compare
    /// it with `rows` and `stats` under fixed budgets ([`search_check`]).
    pub async fn check_search(
        &self,
        case: &search_check::Case,
    ) -> anyhow::Result<search_check::Outcome> {
        let fixed = |budget| {
            ops_over(&self.registries, &self.chunk_cache)
                .with_budget(budget)
                .with_stats_first_files(usize::MAX)
        };
        let asked = match case.budget.fixed() {
            Some(budget) => fixed(budget),
            None => ops_over(&self.registries, &self.chunk_cache),
        };
        search_check::check(&asked, &fixed(FIXED_BUDGET), case).await
    }

    /// Answer one `otel-logs` request payload. An `Err` is a request the
    /// plugin would reject (400 or 500).
    pub async fn answer(&self, payload: &[u8]) -> anyhow::Result<LogsAnswer> {
        let request: <OtelLogsHandler as FunctionHandler>::Request =
            serde_json::from_slice(payload).map_err(|e| anyhow::anyhow!("Invalid request: {e}"))?;

        let progress = ProgressState::new();
        let ctx = FunctionCallContext::new(
            "logs-judge".to_string(),
            progress.clone(),
            CancellationToken::new(),
        );
        let response = self
            .handler
            .on_call(ctx, request)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        // The same serializer call as HandlerAdapter::handle_raw.
        let bytes = serde_json::to_vec(&response)?;
        let (_, sources) = progress.load();
        Ok(LogsAnswer { bytes, sources })
    }
}

/// The tenant subdirectory names under the base directories, sorted and
/// deduplicated. A missing base directory has no tenants.
fn discover_tenants(bases: &[&Path]) -> anyhow::Result<Vec<TenantId>> {
    let mut names: Vec<TenantId> = Vec::new();
    for base in bases {
        let entries = match std::fs::read_dir(base) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => anyhow::bail!("cannot read {}: {e}", base.display()),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Some(name) = entry.file_name().to_str()
            {
                names.push(TenantId::from(name));
            }
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

fn load_tenant(
    wal_base: &Path,
    sfst_base: &Path,
    tenant_id: &TenantId,
    stats: &mut OpenStats,
) -> anyhow::Result<Registry> {
    let mut sfst = sfst::Registry::new(&sfst_base.join(tenant_id.as_str()));
    stats.sfst_files += sfst.recover();

    let wal_dir = wal_base.join(tenant_id.as_str());
    let mut wal = wal::Registry::new(&wal_dir);
    let scanned = FileDir::new(&wal_dir, "wal").scan()?;
    for (file_id, meta) in scanned {
        let path = wal.file_path(file_id);
        let events = match live_wal_events(file_id, &path, meta.len()) {
            Ok(Some(events)) => events,
            Ok(None) => {
                stats.wal_skipped += 1;
                continue;
            }
            Err(e) => {
                tracing::warn!("skipping WAL {}: {e}", path.display());
                stats.wal_skipped += 1;
                continue;
            }
        };
        for event in &events {
            wal.apply_event(event)?;
        }
        stats.wal_files += 1;
    }

    let catalog_files = otel_catalog::Registry::new(
        Path::new("/nonexistent/otel-logs-judge/catalog"),
        tenant_id.clone(),
    );
    Ok(Registry::new(wal, sfst, catalog_files))
}

/// The `Created` + `Synced` pair a live writer would have reported for the
/// WAL at `path` once its last whole frame was durable, or `None` when the
/// file holds no records (such a WAL is never a query candidate).
fn live_wal_events(
    file_id: file_registry::FileId,
    path: &Path,
    file_len: u64,
) -> anyhow::Result<Option<[wal::FileEvent; 2]>> {
    let header = wal::Reader::open(path)?.header().clone();
    let start = wal::HEADER_SIZE as u64;
    if file_len < start {
        anyhow::bail!("shorter than the WAL header");
    }

    // Stops at a torn tail, so the prefix ends on the last whole frame.
    let frames = wal::scan_frame_boundaries(path, wal::FrameRange::new(start, file_len))?;
    let mut valid_up_to = start;
    let mut entry_count = 0u64;
    for frame in &frames {
        valid_up_to = frame.end_offset;
        entry_count += u64::from(frame.entry_count);
    }
    if entry_count == 0 {
        return Ok(None);
    }

    // The writer's range is the min/max record timestamp in nanoseconds;
    // the index keeps whole seconds. Whole seconds select the same files:
    // the registry compares the range with a window of whole seconds.
    let (summary, _) = ng_index::index_logs_range(path, wal::FrameRange::new(start, valid_up_to))?;
    if u64::from(summary.record_count) != entry_count {
        anyhow::bail!(
            "indexed {} records, frame headers count {entry_count}",
            summary.record_count
        );
    }

    let created = wal::FileEvent::Created {
        file_id,
        created_at_ns: TimestampNs(header.created_at),
        content_meta: header.content_meta,
    };
    let synced = wal::FileEvent::Synced {
        file_id,
        valid_up_to: ByteSize(valid_up_to),
        frame_count: frames.len() as u64,
        entry_count,
        min_timestamp_ns: TimestampNs(u64::from(summary.min_timestamp_s) * NS_PER_S),
        max_timestamp_ns: TimestampNs(u64::from(summary.max_timestamp_s) * NS_PER_S),
    };
    Ok(Some([created, synced]))
}
