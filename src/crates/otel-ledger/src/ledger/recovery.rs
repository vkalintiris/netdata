//! The part of recovery that needs remote storage: the background task that
//! asks it, and the two events that apply the answers.
//!
//! `build_pipeline` (`ledger/pipeline.rs`) leaves the snapshot of the local
//! recovery, `Ledger::new` starts one task per signal after `Ready`, and the
//! run loop gets the answers as one [`PipelineResp::RemoteCatalogs`] and then
//! a
//! [`PipelineResp::Remote`], more than one only for files held back. The run loop so
//! never waits for the store. What is asked, and what the answer changes, is
//! `file_lifecycle::recovery`'s (`recovery/remote.rs`).

use std::time::Duration;

use file_lifecycle::recovery::{
    LocalState, RemoteCatalogs, RemoteState, ask_remote, list_catalogs,
};
use file_lifecycle::storage::OpendalStorage;
use otel_bridge::signals::Signal;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::Ledger;
use crate::event::PipelineResp;

/// Ask `storage` about `local` until it answers, and send the answers to the
/// run loop. Ends with `cancel`.
pub(super) fn spawn_ask_remote(
    signal: Signal,
    storage: OpendalStorage,
    local: LocalState,
    op_timeout: Duration,
    pipeline_tx: mpsc::UnboundedSender<(Signal, PipelineResp)>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let listed = list_catalogs(&storage, &local, op_timeout, &cancel).await;
        let Some(catalogs) = listed else { return };
        // A closed channel is the end of the ledger.
        let _ = pipeline_tx.send((signal, PipelineResp::RemoteCatalogs(catalogs.clone())));
        let send = |state| {
            let _ = pipeline_tx.send((signal, PipelineResp::Remote(state)));
        };
        ask_remote(&storage, local, &catalogs, op_timeout, &cancel, send).await;
    });
}

impl Ledger {
    /// Give the registries the names of the catalogs that remote storage has:
    /// from here on queries know what it holds.
    pub(super) async fn handle_remote_catalogs(&self, signal: Signal, catalogs: RemoteCatalogs) {
        let pipeline = self.pipelines.get(signal);
        let retention = &pipeline.config().index.retention;
        let mut registries = pipeline.registries().write().await;
        catalogs.apply(&mut registries, |tenant| retention.resolve(tenant.as_str()));
    }

    /// Apply what remote storage answered: the registries under one hold of
    /// their lock, then the uploads and catalog entries it calls for, which
    /// only queue. Local files that the answer lets go leave with the next
    /// periodic retention pass.
    pub(super) async fn handle_remote_state(&mut self, signal: Signal, state: RemoteState) {
        let pipeline = self.pipelines.get(signal);
        let requests = state.apply(&mut *pipeline.registries().write().await);

        for entry in requests.entries {
            if let Err(e) = pipeline.catalog_builder_tx().send(entry) {
                tracing::error!("recovery: failed to queue a catalog entry: {e}");
            }
        }
        let Some(uploader) = self.uploader.as_mut() else {
            return;
        };
        for upload in requests.uploads {
            if let Err(e) = uploader.send(upload) {
                tracing::error!("recovery: failed to queue an upload: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! A ledger started while its remote storage does not answer, driven from
    //! the outside: its supervisor's link, its directories and the store.

    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use ferryboat::{Connection, Endpoint, Listener};
    use file_lifecycle::remote_keys;
    use file_registry::{FileId, TenantId, TimestampNs, test_identity};
    use otel_bridge::config::{LifecycleConfig, RemoteStorageConfig, SignalConfig};
    use otel_bridge::signals::Signal;
    use otel_bridge::{LedgerRequest, LedgerResponse};
    use serde_json::{Value, json};

    use crate::Ledger;
    use crate::ledger::traces_fixtures::{indexed_traces, otlp_req};

    const DAY: u64 = 86_400;
    /// When a question to the store is given up.
    const OP_TIMEOUT: Duration = Duration::from_millis(500);

    fn now_s() -> u64 {
        file_lifecycle::recovery::now_ns() / 1_000_000_000
    }

    fn lifecycle(base: &Path, signal: Signal) -> LifecycleConfig {
        let tuning = SignalConfig::default();
        let root = base.join(signal.segment());
        LifecycleConfig {
            wal: otel_bridge::config::WalConfig {
                dir: root.join("wal"),
                crc_enabled: tuning.crc_enabled,
                compression_enabled: tuning.compression_enabled,
                rotation: tuning.rotation,
            },
            index: otel_bridge::config::IndexConfig {
                dir: root.join("index"),
                retention: tuning.retention,
            },
            catalog: otel_bridge::config::CatalogConfig {
                dir: root.join("catalog"),
                rotation_count: tuning.catalog.rotation_count,
                rotation_period: tuning.catalog.rotation_period,
            },
            ingest: tuning.ingest,
        }
    }

    /// An indexed file of one trace, `age_s` old, and the catalog that lists it.
    struct Traces {
        name: String,
        bytes: Vec<u8>,
        remote_key: String,
        catalog_key: String,
        catalog: Vec<u8>,
        /// The catalog's path below the catalog directory.
        catalog_path: PathBuf,
    }

    fn traces(seq: u64, trace: u8, age_s: u64) -> Traces {
        let start = now_s() - age_s;
        let (summary, bytes) = indexed_traces(vec![otlp_req(trace, 2, start * 1_000_000_000)]);
        let id = FileId::new(test_identity(), Signal::Traces.pipeline_id(), seq, 7);
        let tenant = TenantId::from("default");
        let date = file_lifecycle::helpers::date_from_summary(&summary).unwrap();
        let remote_key = remote_keys::sfst("traces", &tenant, date, id);
        let mut catalog = otel_catalog::Catalog::new(tenant.clone(), date, test_identity());
        catalog.add(otel_catalog::CatalogEntry {
            id,
            remote_key: remote_key.clone(),
            min_timestamp_s: summary.min_timestamp_s,
            max_timestamp_s: summary.max_timestamp_s,
            record_count: summary.record_count,
            content_meta: summary.content_meta,
            size: file_registry::ByteSize(bytes.len() as u64),
            uploaded_at_ns: TimestampNs(0),
            remote_etag: None,
        });
        let (seq, min, max) = catalog.fold();
        let catalog_key =
            remote_keys::catalog("traces", date, &tenant, test_identity(), seq, min, max);
        Traces {
            name: id.to_filename("sfst"),
            bytes,
            remote_key,
            catalog: catalog.to_container_bytes().unwrap(),
            catalog_path: PathBuf::from(catalog_key.strip_prefix("v2/traces/catalog/").unwrap()),
            catalog_key,
        }
    }

    fn put(path: PathBuf, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// The traces of the last 60 days, by the Function: its status and the
    /// first byte of each.
    async fn list(supervisor: &mut Connection<LedgerRequest, LedgerResponse>) -> (Value, String) {
        let body = json!({"after": now_s() - 60 * DAY, "before": now_s() + 60, "last": 20});
        let call = LedgerRequest::Call {
            transaction: "t".to_string(),
            timeout: 60,
            name: "otel-traces".to_string(),
            args: Vec::new(),
            payload: Some(serde_json::to_vec(&body).unwrap()),
        };
        supervisor.send(call).await.unwrap();
        let payload = loop {
            if let LedgerResponse::Result(result) = supervisor.recv().await.unwrap() {
                break result.payload;
            }
        };
        let answer: Value = serde_json::from_slice(&payload).unwrap();
        let mut found = Vec::new();
        for trace in answer["data"]["traces"].as_array().unwrap() {
            found.push(&trace["trace_id"].as_str().unwrap()[..2]);
        }
        (answer["data"]["status"].clone(), found.join(" "))
    }

    /// A ledger over `base` and the store at `uri`, with the links to it that
    /// its supervisor and its ingestor hold. It is ready before the first
    /// question to the store is given up.
    async fn start(
        base: &Path,
        name: &str,
        uri: &str,
    ) -> (
        Ledger,
        Connection<LedgerRequest, LedgerResponse>,
        Connection<wal::Message, ()>,
    ) {
        let mut listener =
            Listener::<LedgerRequest, LedgerResponse>::bind(Endpoint::in_process(name))
                .open()
                .unwrap();
        let link = Connection::<LedgerResponse, LedgerRequest>::connect(Endpoint::in_process(name));
        let (supervisor, link) = tokio::join!(listener.accept(), link.open());
        let mut supervisor = supervisor.unwrap();
        let socket = base.join("w.sock").display().to_string();
        let remote_storage = RemoteStorageConfig {
            enabled: true,
            uri: uri.to_string(),
            read_cache_max_size: bytesize::ByteSize::mb(64),
            startup_op_timeout: OP_TIMEOUT,
        };
        let (logs, traces) = (
            lifecycle(base, Signal::Logs),
            lifecycle(base, Signal::Traces),
        );
        let cache = base.join("remote-read");
        let old_cache = base.join("old");
        let ledger = Ledger::new(
            link.unwrap(),
            &socket,
            test_identity().machine_id,
            &logs,
            &traces,
            &remote_storage,
            &cache,
            &old_cache,
        );
        let ready = async {
            let first = tokio::time::timeout(OP_TIMEOUT, supervisor.recv()).await;
            let ready = first.expect("the start waits for the store").unwrap();
            assert!(matches!(ready, LedgerResponse::Ready { .. }));
        };
        let ingestor = Connection::<wal::Message, ()>::connect(Endpoint::ipc(&socket)).open();
        let (ledger, (), ingestor) = tokio::join!(ledger, ready, ingestor);
        (ledger.unwrap(), supervisor, ingestor.unwrap())
    }

    /// Three files of traces: one local and on the remote, over the retention
    /// limit; one local that was never uploaded; one that only the remote has,
    /// with its catalog. The clock is virtual, so that the pauses between the
    /// attempts take no time.
    #[tokio::test(start_paused = true)]
    async fn a_ledger_starts_without_its_remote_and_catches_up_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let index = base.join("traces/index/default");
        let expired = traces(1, 0xa1, 10 * DAY);
        let fresh = traces(2, 0xb2, 3600);
        let remote_only = traces(3, 0xc3, 20 * DAY);
        put(index.join(&expired.name), &expired.bytes);
        put(index.join(&fresh.name), &fresh.bytes);
        let catalogs = base.join("traces/catalog");
        put(catalogs.join(&expired.catalog_path), &expired.catalog);
        let away = base.join("away");
        for file in [&expired, &remote_only] {
            put(away.join(&file.remote_key), &file.bytes);
            put(away.join(&file.catalog_key), &file.catalog);
        }
        // A link to itself where the store's directory is: every request
        // fails. (Below a plain file, a LIST finds nothing and succeeds.)
        let store = base.join("store");
        std::fs::create_dir(&store).unwrap();
        std::os::unix::fs::symlink(store.join("v2"), store.join("v2")).unwrap();

        let uri = format!("fs://{}", store.display());
        let (mut ledger, mut supervisor, _ingestor) = start(base, "refuses", &uri).await;
        let registries = ledger.pipelines.get(Signal::Traces).registries().clone();

        let drive = async {
            // Long after the start: the local data, and that some is missing.
            tokio::time::sleep(Duration::from_secs(300)).await;
            let partial = json!({"partial": ["remote_unavailable"]});
            let local = (partial, "b2 a1".to_string());
            assert_eq!(list(&mut supervisor).await, local);
            assert!(index.join(&expired.name).exists(), "nothing confirms it");

            std::fs::remove_file(store.join("v2")).unwrap();
            std::fs::rename(away.join("v2"), store.join("v2")).unwrap();
            tokio::time::sleep(Duration::from_secs(120)).await;
            let all = (json!({"complete": true}), "b2 a1 c3".to_string());
            assert_eq!(list(&mut supervisor).await, all);
            assert_eq!(
                std::fs::read(store.join(&fresh.remote_key)).unwrap(),
                fresh.bytes
            );
            assert!(!index.join(&expired.name).exists(), "over the limit");
            assert!(index.join(&fresh.name).exists());
            assert!(catalogs.join(&remote_only.catalog_path).exists());

            // A catalog known by name that grows past the horizon.
            let by_name = async |add: bool| {
                let tenant = TenantId::from("default");
                let mut registries = registries.write().await;
                let files = &mut registries.get_mut(&tenant).unwrap().catalog_files;
                let old = chrono::NaiveDate::from_ymd_opt(2001, 1, 1).unwrap();
                if add {
                    files.add_by_name(old, test_identity(), 1, 1, 2);
                }
                files.is_by_name(&files.file_path(old, test_identity(), 1, 1, 2))
            };
            assert!(by_name(true).await);
            tokio::time::sleep(Duration::from_secs(60)).await;
            assert!(!by_name(false).await);
        };
        tokio::select! {
            end = ledger.run() => panic!("the ledger ended: {end:?}"),
            () = drive => {}
        }
        ledger.cancel.cancel();
    }

    /// A store that takes the connections and never answers.
    #[tokio::test(start_paused = true)]
    async fn a_store_that_hangs_does_not_delay_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let file = traces(1, 0xa1, 3600);
        put(
            base.join("traces/index/default").join(&file.name),
            &file.bytes,
        );
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = silent.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = silent.accept().await {
                held.push(stream);
            }
        });
        let uri = format!(
            "s3://bucket/?endpoint=http://{address}&region=here&access_key_id=a\
             &secret_access_key=b&disable_config_load=true&disable_ec2_metadata=true"
        );
        let (mut ledger, mut supervisor, _ingestor) = start(base, "hangs", &uri).await;
        let partial = json!({"partial": ["remote_unavailable"]});
        tokio::select! {
            end = ledger.run() => panic!("the ledger ended: {end:?}"),
            got = list(&mut supervisor) => assert_eq!(got, (partial, "a1".to_string())),
        }
        ledger.cancel.cancel();
    }
}
