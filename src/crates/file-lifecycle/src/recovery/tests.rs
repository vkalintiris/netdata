//! Tests of recovery. Each pins one contract of the passes documented in
//! `recovery/{mod,local,remote}.rs`, at the seams where they meet the
//! components and remote storage:
//!
//! - `local` (per-tenant replay): `recover_unindexed_*` pins skip-and-orphan
//!   on a failed indexing operation plus the `holds_seq` routing predicate;
//!   `recover_retention_*` pins SFST eviction gated on `is_remote_cataloged`
//!   (ungated with storage disabled); `seed_*` pins replay of local catalogs
//!   into uploaded/rotated state and what becomes of one that cannot be read.
//!   `recover_wals_*` runs the three WAL passes with the real cleaner and
//!   pins their end state (it does not tell every wrong order apart).
//! - `remote`: snapshot, questions and answer together (`compare_with`), over a
//!   real directory or a mock, down to the requests that come out: what lets
//!   an index file go, what is uploaded and cataloged, the identity rules, the
//!   names of the remote's catalogs, and the repeat until the store answers.
//! - `validate_catalog_*` pins the per-entry arm priority of the check of a
//!   downloaded catalog; `rotated_catalog_passes_validate_catalog` pins a real
//!   builder-rotation round-trip.
//!
//! The wiring (nothing is asked before `Ready`, the event of the run loop) is
//! pinned in otel-ledger (`ledger/recovery.rs`).
use super::*;

use otel_bridge::config::{IngestConfig, RetentionConfig};
use tokio_util::sync::CancellationToken;

use crate::ipc::{CatalogBuilderRequest, UploaderRequest};
use crate::registry::TenantRegistries;
use crate::storage::{MockStorage, Storage, StorageError, WriteMeta};

fn machine() -> file_registry::MachineId {
    file_registry::MachineId::new(uuid::Uuid::from_u128(
        0x0011_2233_4455_6677_8899_aabb_ccdd_eeff,
    ))
    .unwrap()
}

fn instance() -> file_registry::InstanceId {
    file_registry::InstanceId::new(uuid::Uuid::from_u128(
        0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111,
    ))
    .unwrap()
}

fn ident() -> file_registry::Identity {
    file_registry::Identity::new(machine(), instance())
}

fn sk(seq: u64) -> file_registry::SeqKey {
    file_registry::SeqKey::new(ident(), seq)
}

use crate::test_helpers::empty_summary;

fn make_entry(seq: u64) -> otel_catalog::CatalogEntry {
    let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
    let id = file_registry::FileId::new(ident(), 0, seq, partition_key);
    let date = NaiveDate::from_ymd_opt(2026, 4, 17).unwrap();
    otel_catalog::CatalogEntry {
        id,
        remote_key: crate::remote_keys::sfst("logs", &TenantId::from("tenant1"), date, id),
        min_timestamp_s: 1_700_000_000,
        max_timestamp_s: 1_700_003_600,
        record_count: 10,
        content_meta,
        size: ByteSize(1024),
        uploaded_at_ns: file_registry::TimestampNs(2_000_000_000),
        remote_etag: None,
    }
}

fn make_registry(catalog_dir: &Path) -> Registry {
    let wal_dir = tempfile::tempdir().unwrap();
    let sfst_dir = tempfile::tempdir().unwrap();
    let wal = wal::Registry::new(wal_dir.path());
    let sfst = sfst::Registry::new(sfst_dir.path());
    let catalog_files = otel_catalog::Registry::new(catalog_dir, TenantId::from("tenant1"));
    // Keep tempdirs alive for the test's lifetime.
    std::mem::forget((wal_dir, sfst_dir));
    Registry::new(wal, sfst, catalog_files)
}

/// Write a local catalog file at its canonical path, its filename stamped from
/// the entries' fold (max seq, min/max ts) exactly as the builder would name
/// it. Returns the path.
fn write_catalog_file(
    catalog_dir: &Path,
    date: NaiveDate,
    entries: &[otel_catalog::CatalogEntry],
) -> std::path::PathBuf {
    let dir = file_registry::layout::date_tenant_dir(catalog_dir, date, "tenant1");
    std::fs::create_dir_all(&dir).unwrap();
    let max_seq = entries.iter().map(|e| e.id.seq).max().unwrap();
    let min_ts = entries.iter().map(|e| e.min_timestamp_s).min().unwrap_or(0);
    let max_ts = entries.iter().map(|e| e.max_timestamp_s).max().unwrap_or(0);
    let path = dir.join(otel_catalog::filename(ident(), max_seq, min_ts, max_ts));
    let mut catalog = Catalog::new(TenantId::from("tenant1"), date, ident());
    for entry in entries {
        catalog.add(entry.clone());
    }
    std::fs::write(&path, catalog.to_container_bytes().unwrap()).unwrap();
    path
}

/// Pass 4 (`seed_from_catalog_files`): valid local catalogs seed every entry
/// into BOTH `is_uploaded` and `is_rotated`; storage
/// enabled or not.
#[test]
fn seed_from_catalog_files_populates_both_sets() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());

    let date = NaiveDate::from_ymd_opt(2026, 4, 17).unwrap();
    write_catalog_file(
        catalog_dir.path(),
        date,
        &[make_entry(1), make_entry(2), make_entry(3)],
    );
    reg.catalog_files.recover();

    seed_from_catalog_files(&mut reg, false);

    for seq in [1u64, 2, 3] {
        assert!(reg.is_uploaded(sk(seq)));
        assert!(reg.is_rotated(sk(seq)));
    }
}

/// Storage disabled: a corrupt catalog is logged and skipped,
/// left in place (NOT renamed) as the operator's evidence, and not seeded.
#[test]
fn seed_storage_disabled_skips_corrupt_without_rename() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());

    let date = NaiveDate::from_ymd_opt(2026, 4, 17).unwrap();
    let dir = file_registry::layout::date_tenant_dir(catalog_dir.path(), date, "tenant1");
    std::fs::create_dir_all(&dir).unwrap();
    let corrupt = dir.join(otel_catalog::filename(ident(), 1, 0, 0));
    std::fs::write(&corrupt, b"not valid json").unwrap();
    reg.catalog_files.recover();

    seed_from_catalog_files(&mut reg, false);

    assert!(
        corrupt.exists(),
        "corrupt file left in place when storage disabled"
    );
    assert!(
        !quarantine_exists(&corrupt),
        "must NOT quarantine when storage disabled"
    );
    assert!(!reg.is_uploaded(sk(1)));
    assert!(!reg.is_rotated(sk(1)));
}

/// True iff a `{name}.corrupt.<unix-ns>` quarantine of `original` exists in its
/// directory (the name ends in a ns timestamp).
fn quarantine_exists(original: &std::path::Path) -> bool {
    let prefix = format!(
        "{}.corrupt.",
        original.file_name().unwrap().to_str().unwrap()
    );
    std::fs::read_dir(original.parent().unwrap())
        .unwrap()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix))
        })
}

/// A corrupt catalog, storage enabled: it is quarantined and leaves the
/// registry, boot continues, and other good catalogs still seed.
#[test]
fn seed_quarantines_a_corrupt_catalog_and_continues() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let date = d(17);

    // A good local catalog (seq 5) that must still seed despite the neighbor.
    write_catalog_file(catalog_dir.path(), date, &[make_entry(5)]);

    // A corrupt local catalog (seq 2).
    let dir = file_registry::layout::date_tenant_dir(catalog_dir.path(), date, "tenant1");
    std::fs::create_dir_all(&dir).unwrap();
    let corrupt = dir.join(otel_catalog::filename(ident(), 2, 100, 200));
    std::fs::write(&corrupt, b"not valid json").unwrap();
    reg.catalog_files.recover();

    seed_from_catalog_files(&mut reg, true);

    assert!(
        quarantine_exists(&corrupt),
        "the corrupt file is kept as evidence"
    );
    assert!(!corrupt.exists(), "corrupt file renamed away");
    assert!(
        reg.is_uploaded(sk(5)) && reg.is_rotated(sk(5)),
        "good catalog still seeded"
    );
    assert!(!reg.is_uploaded(sk(2)), "the corrupt catalog is not seeded");
    assert!(reg.catalog_files.get(&corrupt).is_none());
}

/// Catalog container bytes whose JSON envelope declares an arbitrary format
/// `version` — valid container framing, only the envelope version is off, so
/// `from_container_bytes` rejects it with `UnsupportedVersion`. The version peek
/// fires before the full envelope parse, so the other fields need only be
/// well-typed JSON.
fn future_version_catalog_bytes(version: u32) -> Vec<u8> {
    // Hand-built JSON: this crate has no serde_json dependency.
    let json = format!(
        r#"{{"version":{version},"tenant_id":"tenant1","date":"2026-04-17","machine_id":"{m}","instance_id":"{i}","entries":[]}}"#,
        m = machine().as_uuid(),
        i = instance().as_uuid(),
    );
    let mut builder = chunk_file::container::ContainerBuilder::new(
        otel_catalog::CONTAINER_MAGIC,
        otel_catalog::CONTAINER_VERSION,
    );
    builder.add_chunk(*b"JSON", json.as_bytes());
    let mut out = Vec::new();
    builder.write_to(&mut out).unwrap();
    out
}

/// A newer, unsupported FORMAT version is NOT corruption: the file
/// stays in place (no quarantine) so a re-upgrade can read it, and
/// boot continues seeding the rest.
#[test]
fn seed_future_version_left_in_place() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let date = d(17);

    // A good local catalog (seq 5) that must still seed.
    write_catalog_file(catalog_dir.path(), date, &[make_entry(5)]);

    // A version-7 catalog at a canonical path (valid name → tracked by recover()).
    let dir = file_registry::layout::date_tenant_dir(catalog_dir.path(), date, "tenant1");
    std::fs::create_dir_all(&dir).unwrap();
    let future = dir.join(otel_catalog::filename(ident(), 2, 100, 200));
    std::fs::write(&future, future_version_catalog_bytes(7)).unwrap();
    reg.catalog_files.recover();

    seed_from_catalog_files(&mut reg, true);

    assert!(
        future.exists(),
        "future-version catalog left in place (not quarantined)"
    );
    assert!(
        !quarantine_exists(&future),
        "no quarantine for a version mismatch"
    );
    assert!(
        reg.is_uploaded(sk(5)) && reg.is_rotated(sk(5)),
        "good catalog still seeded"
    );
    assert!(!reg.is_uploaded(sk(2)), "future-version catalog not seeded");
}

/// validate_catalog rejects an entry whose `remote_key` points at a
/// DIFFERENT date than the catalog envelope (a tampered body must not redirect a
/// fetch into another day's SFST directory).
#[test]
fn validate_catalog_rejects_cross_date_entry() {
    let tenant = TenantId::from("tenant1");
    let cat_date = d(17);

    // Entry whose remote_key is well-formed on the right machine/tenant/signal
    // and FileId, but on a DIFFERENT date (d18 != the catalog's d17).
    let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
    let id = file_registry::FileId::new(ident(), 0, 5, partition_key);
    let mut catalog = Catalog::new(tenant.clone(), cat_date, ident());
    catalog.add(otel_catalog::CatalogEntry {
        id,
        remote_key: crate::remote_keys::sfst("logs", &tenant, d(18), id),
        min_timestamp_s: 100,
        max_timestamp_s: 200,
        record_count: 1,
        content_meta,
        size: ByteSize(1),
        uploaded_at_ns: file_registry::TimestampNs(0),
        remote_etag: None,
    });
    let bytes = catalog.to_container_bytes().unwrap();
    let parsed = crate::remote_keys::ParsedCatalogKey {
        date: cat_date,
        tenant_id: tenant,
        identity: ident(),
        max_seq: 5,
        min_timestamp_s: 100,
        max_timestamp_s: 200,
    };
    let err = crate::catalog_fetch::validate_catalog(&bytes, &parsed, machine(), "logs")
        .expect_err("cross-date entry must be rejected");
    assert!(
        err.contains("date"),
        "rejection reason mentions date: {err}"
    );
}

/// Run `validate_catalog` over a single-entry catalog (envelope valid: own
/// identity, tenant `tenant1`, date d17, seq 5, ts 100/200) whose sole entry
/// carries `remote_key`. Only the per-entry `remote_key` varies, so the result
/// isolates which per-entry rejection arm fires.
fn validate_one_entry_key(remote_key: String) -> Result<(), String> {
    let tenant = TenantId::from("tenant1");
    let date = d(17);
    let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
    let id = file_registry::FileId::new(ident(), 0, 5, partition_key);
    let mut catalog = Catalog::new(tenant.clone(), date, ident());
    catalog.add(otel_catalog::CatalogEntry {
        id,
        remote_key,
        min_timestamp_s: 100,
        max_timestamp_s: 200,
        record_count: 1,
        content_meta,
        size: ByteSize(1),
        uploaded_at_ns: file_registry::TimestampNs(0),
        remote_etag: None,
    });
    let bytes = catalog.to_container_bytes().unwrap();
    let parsed = crate::remote_keys::ParsedCatalogKey {
        date,
        tenant_id: tenant,
        identity: ident(),
        max_seq: 5,
        min_timestamp_s: 100,
        max_timestamp_s: 200,
    };
    crate::catalog_fetch::validate_catalog(&bytes, &parsed, machine(), "logs").map(|_| ())
}

/// Each per-entry rejection arm fires, AND the documented diagnostic priority
/// (foreign-machine > wrong-tenant > FileId-mismatch > wrong-date > malformed)
/// holds: the foreign-machine, wrong-tenant, and FileId-mismatch keys are
/// crafted to ALSO match a lower-priority arm, so their asserted reason proves
/// the higher-priority arm won.
#[test]
fn validate_catalog_rejection_arm_priority() {
    use crate::remote_keys::sfst;
    let tenant = TenantId::from("tenant1");
    let other = TenantId::from("other");
    let date = d(17);
    let other_date = d(18);
    let pk = crate::test_helpers::identity_for("prod", "api").0;
    let own_id = file_registry::FileId::new(ident(), 0, 5, pk); // the entry's own id
    let foreign = file_registry::Identity::new(machine2(), instance());

    // (name, remote_key, expected-substring). The first three keys are crafted
    // to also match a LOWER-priority arm, so their asserted substring proves
    // the priority order.
    let cases: Vec<(&str, String, &str)> = vec![
        // foreign machine + wrong FileId (seq 6) → arm 1 must win over arm 3.
        (
            "foreign machine",
            sfst(
                "logs",
                &tenant,
                date,
                file_registry::FileId::new(foreign, 0, 6, pk),
            ),
            "foreign-machine",
        ),
        // wrong tenant + wrong FileId → arm 2 wins over arm 3.
        (
            "wrong tenant",
            sfst(
                "logs",
                &other,
                date,
                file_registry::FileId::new(ident(), 0, 6, pk),
            ),
            "tenant",
        ),
        // own machine/tenant, wrong FileId + wrong date → arm 3 wins over arm 4.
        (
            "FileId mismatch",
            sfst(
                "logs",
                &tenant,
                other_date,
                file_registry::FileId::new(ident(), 0, 6, pk),
            ),
            "FileId",
        ),
        // own machine/tenant/FileId, wrong date only → arm 4.
        (
            "wrong date",
            sfst("logs", &tenant, other_date, own_id),
            "date",
        ),
        // structurally malformed key → the `None` arm.
        (
            "malformed key",
            "not/a/valid/sfst/key".to_owned(),
            "well-formed",
        ),
    ];
    for (name, remote_key, expected) in cases {
        let err = validate_one_entry_key(remote_key).expect_err(name);
        assert!(
            err.contains(expected),
            "{name}: got {err:?}, expected substring {expected:?}"
        );
    }
}

/// Drive `recover_retention` through a real cleaner component on a fresh
/// cancellation token, then cancel the token to stop the cleaner.
async fn run_recover_retention(
    registry: &mut Registry,
    retention: &otel_bridge::config::RetentionConfig,
    storage_enabled: bool,
) {
    use crate::cleaner::Cleaner;
    use crate::component::ComponentHandle;
    use tokio_util::sync::CancellationToken;

    let cancel = CancellationToken::new();
    let mut cleaner = ComponentHandle::spawn::<Cleaner>((), cancel.child_token());
    recover_retention(registry, 0, &mut cleaner, retention, storage_enabled)
        .await
        .unwrap();
    cancel.cancel();
}

/// Retention whose `max_files: 0` makes every tracked file evictable; the
/// size/age knobs are set so they do not fire.
fn evict_all_retention() -> otel_bridge::config::RetentionConfig {
    otel_bridge::config::RetentionConfig {
        max_files: 0,
        max_total_size: bytesize::ByteSize::b(u64::MAX),
        max_age: std::time::Duration::from_secs(u64::MAX / 2),
        horizon: std::time::Duration::from_secs(u64::MAX / 2),
    }
}

#[tokio::test]
async fn recover_retention_evicts_only_remote_cataloged() {
    // The eviction gate is `is_remote_cataloged`, NOT `is_rotated`: local
    // rotation alone is not enough — the catalog must be confirmed on the
    // remote before its SFST can be evicted locally.
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());

    for seq in [1u64, 2, 3] {
        let id = file_registry::FileId::new(ident(), 0, seq, 0);
        reg.sfst.track(id, ByteSize(1), empty_summary());
    }
    // seq=2: rotated AND confirmed present on the remote -> evictable.
    reg.mark_rotated(sk(2));
    reg.mark_remote_cataloged([sk(2)]);
    // seq=3: rotated locally but NOT confirmed on the remote -> must defer.
    reg.mark_rotated(sk(3));
    // seq=1: neither rotated nor remote-cataloged -> must defer.

    run_recover_retention(&mut reg, &evict_all_retention(), true).await;

    assert!(
        reg.sfst.get(1).is_some(),
        "uncataloged seq must be deferred"
    );
    assert!(
        reg.sfst.get(3).is_some(),
        "rotated-but-not-remote-cataloged seq must be deferred (rotation alone is not enough)"
    );
    assert!(
        reg.sfst.get(2).is_none(),
        "remote-cataloged seq must be evicted"
    );
    assert!(
        !reg.is_remote_cataloged(sk(2)),
        "evict_seq must clear remote_cataloged"
    );
}

#[tokio::test]
async fn recover_retention_keeps_its_limit_with_the_files_it_may_evict() {
    // Three files where two may stay. The oldest is not on the remote yet,
    // so it cannot go: it still takes one of the two places, and the next
    // oldest, which is on the remote, goes instead.
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    for seq in [1u64, 2, 3] {
        let id = file_registry::FileId::new(ident(), 0, seq, 0);
        reg.sfst.track(id, ByteSize(1), empty_summary());
    }
    for seq in [2, 3] {
        reg.mark_rotated(sk(seq));
        reg.mark_remote_cataloged([sk(seq)]);
    }
    let two_files = otel_bridge::config::RetentionConfig {
        max_files: 2,
        ..evict_all_retention()
    };

    run_recover_retention(&mut reg, &two_files, true).await;

    let kept: Vec<u64> = [1, 2, 3]
        .into_iter()
        .filter(|&seq| reg.sfst.get(seq).is_some())
        .collect();
    assert_eq!(kept, [1, 3]);
}

#[tokio::test]
async fn recover_retention_evicts_all_when_storage_disabled() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());

    for seq in [1u64, 2] {
        let id = file_registry::FileId::new(ident(), 0, seq, 0);
        reg.sfst.track(id, ByteSize(1), empty_summary());
    }

    run_recover_retention(&mut reg, &evict_all_retention(), false).await;

    assert!(reg.sfst.get(1).is_none());
    assert!(reg.sfst.get(2).is_none());
}

/// An OpenDAL operator backed by a fresh tempdir, plus the `TempDir` guard
/// the caller must keep alive for the test's duration. `services-fs` is the
/// enabled backend that runs in-process against a local directory, so these
/// tests exercise the real opendal stack without a server or extra
/// dev-only feature flag.
fn fs_operator() -> (opendal::Operator, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let mut builder = opendal::services::Fs::default();
    builder = builder.root(tmp.path().to_str().unwrap());
    let op = opendal::Operator::new(builder).unwrap();
    (op, tmp)
}

/// Place a real single-entry catalog file on disk under the registry's
/// canonical path and `track` it in `catalog_files`. The entry's seq is
/// `max_seq`, so the seqs the catalog covers come from the body.
fn place_local_catalog(
    reg: &mut Registry,
    date: NaiveDate,
    max_seq: u64,
    min_ts: u32,
    max_ts: u32,
) -> std::path::PathBuf {
    place_local_catalog_of(reg, date, &[max_seq], min_ts, max_ts)
}

/// A local catalog file with one entry per seq of `seqs` (the last is the
/// largest), tracked in `reg`.
fn place_local_catalog_of(
    reg: &mut Registry,
    date: NaiveDate,
    seqs: &[u64],
    min_ts: u32,
    max_ts: u32,
) -> std::path::PathBuf {
    let max_seq = *seqs.last().unwrap();
    let path = reg
        .catalog_files
        .file_path(date, ident(), max_seq, min_ts, max_ts);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    // Write a real catalog container so its SFST seqs can be read.
    let mut catalog = otel_catalog::Catalog::new(TenantId::from("tenant1"), date, ident());
    for seq in seqs {
        catalog.add(make_entry(*seq));
    }
    let bytes = catalog.to_container_bytes().unwrap();
    std::fs::write(&path, &bytes).unwrap();

    let size = ByteSize(bytes.len() as u64);
    reg.catalog_files.track(
        otel_catalog::File::new(date, ident(), max_seq, min_ts, max_ts, size),
        path.clone(),
    );
    path
}

/// Retention whose `horizon` rounds to a 0-day catalog window, so that index
/// files are listed for today alone.
fn today_window_retention() -> otel_bridge::config::RetentionConfig {
    otel_bridge::config::RetentionConfig {
        max_files: 100,
        max_total_size: bytesize::ByteSize::b(u64::MAX),
        max_age: std::time::Duration::from_secs(0),
        horizon: std::time::Duration::from_secs(0),
    }
}

/// Remote SFST object key for `seq` under today's prefix.
fn remote_sfst_key(seq: u64) -> (file_registry::FileId, String) {
    let id = file_registry::FileId::new(ident(), 0, seq, 0);
    let today = chrono::Utc::now().date_naive();
    (
        id,
        crate::remote_keys::sfst("logs", &TenantId::from("tenant1"), today, id),
    )
}

// ── recover_unindexed: skip-and-orphan on indexing failure ──────────────

/// Indexer mock that fails every request — drives the skip-and-orphan path
/// without needing an undecodable fixture.
struct FailingIndexer;

impl crate::component::Component for FailingIndexer {
    type Request = crate::ipc::IndexerRequest;
    type Response = crate::ipc::IndexerResponse;
    type Args = ();

    async fn run(
        _args: (),
        mut rx: tokio::sync::mpsc::UnboundedReceiver<Self::Request>,
        tx: tokio::sync::mpsc::UnboundedSender<Self::Response>,
        _cancel: tokio_util::sync::CancellationToken,
    ) {
        while let Some(req) = rx.recv().await {
            let crate::ipc::IndexerRequest::Index { file_id, .. } = req;
            let _ = tx.send(crate::ipc::IndexerResponse::IndexFailed {
                file_id,
                error: "mock: undecodable".into(),
            });
        }
    }
}

/// Cleaner mock that panics on any request — the failure path must send
/// none (no `DeleteWalFile` for an orphan: the file is kept on disk).
struct IdleCleaner;

impl crate::component::Component for IdleCleaner {
    type Request = crate::ipc::CleanerRequest;
    type Response = crate::ipc::CleanerResponse;
    type Args = ();

    async fn run(
        _args: (),
        mut rx: tokio::sync::mpsc::UnboundedReceiver<Self::Request>,
        _tx: tokio::sync::mpsc::UnboundedSender<Self::Response>,
        _cancel: tokio_util::sync::CancellationToken,
    ) {
        if let Some(req) = rx.recv().await {
            panic!("the orphan path must send no cleaner requests, got: {req:?}");
        }
    }
}

/// Indexer mock that answers every request with a one-record index (it
/// writes no file).
struct IndexingStub;

impl crate::component::Component for IndexingStub {
    type Request = crate::ipc::IndexerRequest;
    type Response = crate::ipc::IndexerResponse;
    type Args = ();

    async fn run(
        _args: (),
        mut rx: tokio::sync::mpsc::UnboundedReceiver<Self::Request>,
        tx: tokio::sync::mpsc::UnboundedSender<Self::Response>,
        _cancel: tokio_util::sync::CancellationToken,
    ) {
        while let Some(req) = rx.recv().await {
            let crate::ipc::IndexerRequest::Index { file_id, .. } = req;
            let _ = tx.send(crate::ipc::IndexerResponse::Indexed {
                file_id,
                summary: crate::test_helpers::summary_for("", "", 1, 0, 0),
                size: file_registry::ByteSize(4242),
            });
        }
    }
}

#[tokio::test]
async fn recover_wals_deletes_the_indexed_wal_indexes_the_other_and_owes_the_cleaner_nothing() {
    // Two WAL files of the last run: the first already has its index (a
    // stop between the index and the WAL delete), the second has none.
    let wal_dir = tempfile::tempdir().unwrap();
    let seq_alloc = std::sync::Arc::new(wal::SeqAllocator::ephemeral(0));
    let mut writer = wal::Writer::new(
        wal_dir.path(),
        wal::Config::default(),
        seq_alloc,
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: 7,
        },
        ident(),
    )
    .unwrap();
    for partition_key in [1, 2] {
        let meta = wal::FrameMeta {
            entry_count: 1,
            ingestion_ns: file_registry::TimestampNs(partition_key),
            log_ts_range: None,
        };
        writer
            .write_frame(partition_key, &[], b"frame", meta)
            .unwrap();
    }
    writer.shutdown_all().unwrap();

    let mut wal_reg = wal::Registry::new(wal_dir.path());
    wal_reg.recover().unwrap();
    let sfst_dir = tempfile::tempdir().unwrap();
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut registry = Registry::new(
        wal_reg,
        sfst::Registry::new(sfst_dir.path()),
        otel_catalog::Registry::new(catalog_dir.path(), TenantId::from("tenant1")),
    );
    let ids = registry.unindexed_ids();
    assert_eq!(ids.len(), 2);
    let (indexed, unindexed) = (ids[0], ids[1]);
    registry.sfst.track(
        indexed,
        file_registry::ByteSize(1),
        crate::test_helpers::summary_for("", "", 1, 0, 0),
    );
    let wal_paths = [
        registry.wal.file_path(indexed),
        registry.wal.file_path(unindexed),
    ];

    let cancel = tokio_util::sync::CancellationToken::new();
    let mut indexer = crate::component::ComponentHandle::spawn::<IndexingStub>((), cancel.clone());
    let mut cleaner =
        crate::component::ComponentHandle::spawn::<crate::cleaner::Cleaner>((), cancel.clone());

    recover_wals(&mut registry, &mut indexer, &mut cleaner)
        .await
        .unwrap();

    // Every answer of the cleaner was taken by the pass that asked for it.
    assert_eq!(cleaner.pending(), 0);
    for (id, path) in [indexed, unindexed].iter().zip(&wal_paths) {
        assert!(registry.wal.get(id.seq).is_none(), "WAL entry untracked");
        assert!(!path.exists(), "WAL file deleted");
    }
    // The new index is tracked, with the size that the indexer gave.
    let tracked = registry.sfst.get(unindexed.seq).unwrap();
    assert_eq!(tracked.size, file_registry::ByteSize(4242));

    cancel.cancel();
}

#[tokio::test]
async fn recover_unindexed_orphans_unindexable_wals() {
    // Pins `recover_unindexed`'s orphan policy on a failed indexing
    // operation: the pass returns Ok (not fatal), the WAL entry is
    // untracked (the planner never sees it), the seq is not routable
    // (`holds_seq`), the bytes stay on disk, and the next restart
    // re-discovers and re-orphans the file.
    //
    // Setup: a real archived WAL file, tracked by directory recovery.
    let wal_dir = tempfile::tempdir().unwrap();
    let seq_alloc = std::sync::Arc::new(wal::SeqAllocator::ephemeral(0));
    let mut writer = wal::Writer::new(
        wal_dir.path(),
        wal::Config::default(),
        seq_alloc,
        wal::FileStamp {
            pipeline_id: 0,
            payload_format: 7,
        },
        ident(),
    )
    .unwrap();
    writer
        .write_frame(
            1,
            &[],
            b"junk",
            wal::FrameMeta {
                entry_count: 1,
                ingestion_ns: file_registry::TimestampNs(1),
                log_ts_range: None,
            },
        )
        .unwrap();
    writer.shutdown_all().unwrap();

    let mut wal_reg = wal::Registry::new(wal_dir.path());
    wal_reg.recover().unwrap();
    let sfst_dir = tempfile::tempdir().unwrap();
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut registry = Registry::new(
        wal_reg,
        sfst::Registry::new(sfst_dir.path()),
        otel_catalog::Registry::new(catalog_dir.path(), TenantId::from("tenant1")),
    );

    let ids = registry.unindexed_ids();
    assert_eq!(ids.len(), 1, "one archived unindexed WAL");
    let wal_path = registry.wal.file_path(ids[0]);
    let seq = ids[0].seq;

    let cancel = tokio_util::sync::CancellationToken::new();
    let mut indexer =
        crate::component::ComponentHandle::spawn::<FailingIndexer>((), cancel.clone());
    let mut cleaner = crate::component::ComponentHandle::spawn::<IdleCleaner>((), cancel.clone());

    // An indexing failure must not fail recovery: the pass skips the
    // file and startup proceeds.
    recover_unindexed(&mut registry, &mut indexer, &mut cleaner)
        .await
        .expect("indexing failures are skipped, not fatal");

    // The entry is untracked (the planner never sees it)...
    assert!(registry.wal.get(seq).is_none(), "WAL entry untracked");
    assert!(registry.unindexed_ids().is_empty());
    // ...the routing predicate drops it (no dangling seq_to_tenant entry)...
    assert!(!registry.holds_seq(seq), "orphan seq must not be routable");
    // ...and the bytes stay on disk (keep-orphans policy).
    assert!(wal_path.exists(), "orphan file kept on disk");

    // Second restart: the orphan is re-discovered (its header is valid),
    // the indexing operation is retried, and it re-orphans — the
    // self-healing loop the policy promises, not a one-shot skip.
    let mut wal_reg2 = wal::Registry::new(wal_dir.path());
    wal_reg2.recover().unwrap();
    let sfst_dir2 = tempfile::tempdir().unwrap();
    let catalog_dir2 = tempfile::tempdir().unwrap();
    let mut registry2 = Registry::new(
        wal_reg2,
        sfst::Registry::new(sfst_dir2.path()),
        otel_catalog::Registry::new(catalog_dir2.path(), TenantId::from("tenant1")),
    );
    assert_eq!(
        registry2.unindexed_ids(),
        vec![ids[0]],
        "orphan re-discovered on restart"
    );
    recover_unindexed(&mut registry2, &mut indexer, &mut cleaner)
        .await
        .expect("re-orphaning is not fatal either");
    assert!(registry2.wal.get(seq).is_none(), "re-untracked");
    assert!(wal_path.exists(), "orphan still on disk after second cycle");

    cancel.cancel();
}

/// The routing predicate the pipeline's post-recovery filter keys on: a WAL
/// entry alone suffices, an SFST entry alone suffices, neither means the seq
/// must not be routed (a flipped `||` or a dropped arm fails here).
#[test]
fn holds_seq_tracks_wal_or_sfst_artifacts() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut registry = make_registry(catalog_dir.path());
    let id = file_registry::FileId::new(ident(), 0, 7, 1);

    assert!(!registry.holds_seq(7), "nothing tracked yet");

    registry
        .wal
        .apply_event(&wal::FileEvent::Created {
            file_id: id,
            created_at_ns: file_registry::TimestampNs(1),
            content_meta: vec![],
        })
        .unwrap();
    assert!(registry.holds_seq(7), "a WAL entry alone suffices");

    registry.wal.remove_by_seq(7);
    assert!(!registry.holds_seq(7), "untracked after removal");

    registry.sfst.track(id, ByteSize(1), empty_summary());
    assert!(registry.holds_seq(7), "an SFST entry alone suffices");
}

// ── multi-identity fixtures ──────────────────────────────────
// The fixtures above are single-identity; these exercise the identity boundary
// (D6 filter, splice guard, per-identity floor, mark round-trip).

fn machine2() -> file_registry::MachineId {
    file_registry::MachineId::new(uuid::Uuid::from_u128(
        0x2222_3333_4444_5555_6666_7777_8888_9999,
    ))
    .unwrap()
}

fn instance2() -> file_registry::InstanceId {
    file_registry::InstanceId::new(uuid::Uuid::from_u128(
        0xbbbb_cccc_dddd_eeee_ffff_0000_1111_2222,
    ))
    .unwrap()
}

/// Remote SFST object key for `seq` under `identity` (today's prefix — the D6
/// layout puts identity in the FILENAME, so every identity shares one prefix).
fn remote_sfst_key_for(
    identity: file_registry::Identity,
    seq: u64,
) -> (file_registry::FileId, String) {
    let id = file_registry::FileId::new(identity, 0, seq, 0);
    let today = chrono::Utc::now().date_naive();
    (
        id,
        crate::remote_keys::sfst("logs", &TenantId::from("tenant1"), today, id),
    )
}

/// Like `place_local_catalog`, but for an arbitrary `identity` (single-entry
/// catalog at `max_seq`).
fn place_local_catalog_for(
    reg: &mut Registry,
    date: NaiveDate,
    identity: file_registry::Identity,
    max_seq: u64,
    min_ts: u32,
    max_ts: u32,
) -> std::path::PathBuf {
    let path = reg
        .catalog_files
        .file_path(date, identity, max_seq, min_ts, max_ts);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut catalog = otel_catalog::Catalog::new(TenantId::from("tenant1"), date, identity);
    let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
    catalog.add(otel_catalog::CatalogEntry {
        id: file_registry::FileId::new(identity, 0, max_seq, partition_key),
        remote_key: String::new(),
        min_timestamp_s: min_ts,
        max_timestamp_s: max_ts,
        record_count: 1,
        content_meta,
        size: ByteSize(1),
        uploaded_at_ns: file_registry::TimestampNs(0),
        remote_etag: None,
    });
    let bytes = catalog.to_container_bytes().unwrap();
    std::fs::write(&path, &bytes).unwrap();
    reg.catalog_files.track(
        otel_catalog::File::new(
            date,
            identity,
            max_seq,
            min_ts,
            max_ts,
            ByteSize(bytes.len() as u64),
        ),
        path.clone(),
    );
    path
}

/// The time that one question may take: the default.
fn long_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(300)
}

/// Build an own-catalog remote object: its key and container bytes. All entries
/// share min/max ts 100/200 so the fold matches the filename fields. Each
/// entry's `remote_key` is a well-formed own-machine SFST key.
fn catalog_object(
    tenant: &TenantId,
    date: NaiveDate,
    identity: file_registry::Identity,
    seqs: &[u64],
) -> (String, Vec<u8>) {
    let mut catalog = otel_catalog::Catalog::new(tenant.clone(), date, identity);
    for &seq in seqs {
        let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
        let id = file_registry::FileId::new(identity, 0, seq, partition_key);
        catalog.add(otel_catalog::CatalogEntry {
            id,
            remote_key: crate::remote_keys::sfst("logs", tenant, date, id),
            min_timestamp_s: 100,
            max_timestamp_s: 200,
            record_count: 1,
            content_meta,
            size: ByteSize(1),
            uploaded_at_ns: file_registry::TimestampNs(0),
            remote_etag: None,
        });
    }
    let max_seq = *seqs.iter().max().unwrap();
    let key = crate::remote_keys::catalog("logs", date, tenant, identity, max_seq, 100, 200);
    (key, catalog.to_container_bytes().unwrap())
}

/// Calendar date in the tests' fixed month (April 2026).
fn d(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 4, day).unwrap()
}

/// End-to-end fold guard: drive a REAL `CatalogBuilder` rotation, then run the
/// written file through `validate_catalog`. The builder's filename and the
/// validator both derive the fold `(max_seq, min_ts, max_ts)` from
/// `Catalog::fold`, so any future divergence (a filename encoding fields the
/// validator recomputes differently) fails here.
#[tokio::test]
async fn rotated_catalog_passes_validate_catalog() {
    use crate::catalog_builder::{CatalogBuilder, CatalogBuilderArgs};
    use crate::component::ComponentHandle;
    use crate::ipc::{CatalogBuilderRequest, CatalogBuilderResponse};
    use tokio_util::sync::CancellationToken;

    let base = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let mut handle = ComponentHandle::spawn::<CatalogBuilder>(
        CatalogBuilderArgs {
            catalog_base_dir: base.path().to_path_buf(),
            rotation_count: 3,
            rotation_period: std::time::Duration::from_secs(3600),
        },
        cancel.child_token(),
    );

    // Feed three entries with well-formed own-machine SFST remote keys (varied
    // timestamps so the fold is non-trivial), so the rotated catalog passes
    // validate_catalog's per-entry key checks.
    let tenant = TenantId::from("tenant1");
    let date = NaiveDate::from_ymd_opt(2026, 4, 17).unwrap();
    let mut last = None;
    for seq in 1..=3u64 {
        let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
        let id = file_registry::FileId::new(ident(), 0, seq, partition_key);
        let entry = otel_catalog::CatalogEntry {
            id,
            remote_key: crate::remote_keys::sfst("logs", &tenant, date, id),
            min_timestamp_s: 100 + seq as u32,
            max_timestamp_s: 200 + seq as u32,
            record_count: 1,
            content_meta,
            size: ByteSize(1),
            uploaded_at_ns: file_registry::TimestampNs(0),
            remote_etag: None,
        };
        handle
            .send(CatalogBuilderRequest::AddEntry {
                tenant_id: tenant.clone(),
                date,
                entry,
            })
            .unwrap();
        last = Some(handle.recv().await.unwrap());
    }

    let (path, parsed) = match last.unwrap() {
        CatalogBuilderResponse::Rotated {
            tenant_id,
            date,
            identity,
            max_seq,
            min_timestamp_s,
            max_timestamp_s,
            path,
            ..
        } => (
            path,
            crate::remote_keys::ParsedCatalogKey {
                date,
                tenant_id,
                identity,
                max_seq,
                min_timestamp_s,
                max_timestamp_s,
            },
        ),
        other => panic!("expected Rotated, got {other:?}"),
    };
    cancel.cancel();

    // The on-disk filename is exactly fold() → filename(), and the body
    // validates against the parsed key.
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        path.file_name().unwrap().to_str().unwrap(),
        otel_catalog::filename(
            parsed.identity,
            parsed.max_seq,
            parsed.min_timestamp_s,
            parsed.max_timestamp_s,
        ),
        "builder filename must match the fold-derived filename",
    );
    crate::catalog_fetch::validate_catalog(&bytes, &parsed, machine(), "logs")
        .expect("rotated catalog must pass validate_catalog");
}

// ── what the remote has ──────────────────────────────────────

fn tenant1() -> TenantId {
    TenantId::from("tenant1")
}

/// Registries that hold `reg` as their one tenant, over an empty disk.
fn registries_with(reg: Registry) -> TenantRegistries {
    let dir = tempfile::tempdir().unwrap();
    let base = |name: &str| dir.path().join(name);
    let mut registries = TenantRegistries::new(base("wal"), base("index"), base("catalog"));
    registries.tenants.insert(tenant1(), reg);
    registries.set_remote_catalogs_listed(false);
    std::mem::forget(dir);
    registries
}

/// The snapshot of `reg`, as the end of the local recovery takes it.
fn snapshot(reg: &mut Registry, retention: &RetentionConfig) -> LocalState {
    let mut local = LocalState::new(0, "logs", machine());
    let catalogs = seed_from_catalog_files(reg, true);
    local.take(reg, catalogs, retention, &IngestConfig::default());
    local
}

/// The whole remote half for one tenant: snapshot, questions, answer applied.
async fn compare_with<S: Storage>(
    mut reg: Registry,
    storage: &S,
    retention: &RetentionConfig,
) -> (TenantRegistries, Requests) {
    let local = snapshot(&mut reg, retention);
    let mut registries = registries_with(reg);
    let requests = ask_and_apply(storage, local, &mut registries, retention).await;
    assert!(registries.remote_catalogs_listed());
    (registries, requests)
}

async fn ask_and_apply<S: Storage>(
    storage: &S,
    local: LocalState,
    registries: &mut TenantRegistries,
    retention: &RetentionConfig,
) -> Requests {
    let (limit, cancel) = (long_timeout(), CancellationToken::new());
    let listed = list_catalogs(storage, &local, limit, &cancel).await;
    let catalogs = listed.unwrap();
    catalogs.clone().apply(registries, |_| retention.clone());
    let mut all = Requests::default();
    ask_remote(storage, local, &catalogs, limit, &cancel, |state| {
        let requests = state.apply(registries);
        all.uploads.extend(requests.uploads);
        all.entries.extend(requests.entries);
    })
    .await;
    all
}

/// The requests in short: `file:<seq>`, `catalog:<seqs>`, `entry:<seq>`.
fn in_short(requests: &Requests) -> Vec<String> {
    let mut out = Vec::new();
    for upload in &requests.uploads {
        out.push(match upload {
            UploaderRequest::Upload { seq, .. } => format!("file:{}", seq.seq),
            UploaderRequest::UploadCatalog { seqs, .. } => format!("catalog:{seqs:?}"),
        });
    }
    for entry in &requests.entries {
        if let CatalogBuilderRequest::AddEntry { entry, .. } = entry {
            out.push(format!("entry:{}", entry.id.seq));
        }
    }
    out
}

fn track(reg: &mut Registry, id: file_registry::FileId) {
    reg.sfst.track(id, ByteSize(1), empty_summary());
}

/// Put an object at each key.
async fn put(op: &opendal::Operator, keys: &[&str]) {
    for key in keys {
        op.write(key, b"object".to_vec()).await.unwrap();
    }
}

fn catalog_key(date: NaiveDate, identity: file_registry::Identity, max_seq: u64) -> String {
    crate::remote_keys::catalog("logs", date, &tenant1(), identity, max_seq, 100, 200)
}

fn storage_of(op: &opendal::Operator) -> crate::storage::OpendalStorage {
    crate::storage::OpendalStorage::from_operator(op.clone())
}

/// An index file goes only when its catalog is known to be on the remote, and
/// after a restart only this comparison says so. The catalog is older than
/// `max_age` here, as after a long downtime: a bound by date would hold the
/// file on the disk for ever.
#[tokio::test]
async fn a_catalog_on_the_remote_lets_its_local_index_files_go() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let old = chrono::Utc::now().date_naive() - chrono::Duration::days(30);
    place_local_catalog(&mut reg, old, 10, 100, 200);
    track(&mut reg, make_entry(10).id);
    let (op, _op_tmp) = fs_operator();
    put(&op, &[&catalog_key(old, ident(), 10)]).await;
    let retention = RetentionConfig {
        max_files: 100,
        max_total_size: bytesize::ByteSize::b(u64::MAX),
        max_age: std::time::Duration::from_secs(7 * 86_400),
        horizon: std::time::Duration::from_secs(2 * 365 * 86_400),
    };
    run_recover_retention(&mut reg, &retention, true).await;
    assert!(reg.sfst.get(10).is_some(), "nothing is confirmed yet");

    let (mut registries, requests) = compare_with(reg, &storage_of(&op), &retention).await;

    assert_eq!(in_short(&requests), Vec::<String>::new());
    let reg = registries.get_mut(&tenant1()).unwrap();
    assert!(reg.is_remote_cataloged(sk(10)) && reg.is_rotated(sk(10)));
    run_recover_retention(reg, &retention, true).await;
    assert!(reg.sfst.get(10).is_none());
}

/// A catalog missing from the remote, whose index file is there (a stop came
/// before its upload), is uploaded, with the bytes of the local file.
#[tokio::test]
async fn a_catalog_that_the_remote_lacks_is_uploaded() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let local_path = place_local_catalog(&mut reg, d(17), 10, 100, 200);
    track(&mut reg, make_entry(10).id);
    let (op, _op_tmp) = fs_operator();
    put(&op, &[&make_entry(10).remote_key]).await;
    let storage = storage_of(&op);

    let (registries, requests) = compare_with(reg, &storage, &evict_all_retention()).await;

    assert_eq!(in_short(&requests), ["catalog:[10]"]);
    let reg = registries.get(&tenant1()).unwrap();
    assert!(!reg.is_remote_cataloged(sk(10)), "not before it is there");
    let cancel = CancellationToken::new();
    let mut uploader = crate::component::ComponentHandle::spawn::<
        crate::uploader::Uploader<crate::storage::OpendalStorage>,
    >(
        crate::uploader::UploaderArgs {
            storage,
            max_concurrent: 4,
        },
        cancel.child_token(),
    );
    for upload in requests.uploads {
        uploader.send(upload).unwrap();
    }
    let resp = uploader.recv().await.unwrap();
    assert!(matches!(resp, UploaderResponse::CatalogUploaded { .. }));
    let remote = op.read(&catalog_key(d(17), ident(), 10)).await.unwrap();
    assert_eq!(remote.to_vec(), std::fs::read(&local_path).unwrap());
    cancel.cancel();
}

/// The remote is not the one the local catalog was written for (the
/// operator moved `remote_storage.uri` to an empty bucket): the catalog is
/// missing there, and so is the index file it names. The catalog must not be
/// uploaded as it is: once it lands, its files count as being on the remote
/// and retention may delete the only copy. The index file is uploaded again
/// instead, through the normal path.
#[tokio::test]
async fn a_catalog_whose_index_file_is_not_on_the_remote_does_not_vouch_for_it() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    place_local_catalog(&mut reg, d(17), 10, 100, 200);
    track(&mut reg, make_entry(10).id);
    let (op, _op_tmp) = fs_operator();

    let (registries, requests) = compare_with(reg, &storage_of(&op), &evict_all_retention()).await;

    assert_eq!(in_short(&requests), ["file:10"]);
    let reg = registries.get(&tenant1()).unwrap();
    assert!(!reg.is_uploaded(sk(10)) && !reg.is_rotated(sk(10)));
}

/// A catalog names two local index files; the remote has one of them. The
/// catalog is not uploaded, and only the missing file loses its marks: the
/// other one is on the remote, as the catalog said.
#[tokio::test]
async fn only_the_index_files_that_the_remote_lacks_lose_their_marks() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    place_local_catalog_of(&mut reg, d(17), &[9, 10], 100, 200);
    for seq in [9, 10] {
        track(&mut reg, make_entry(seq).id);
    }
    let (op, _op_tmp) = fs_operator();
    put(&op, &[&make_entry(9).remote_key]).await;

    let (registries, requests) = compare_with(reg, &storage_of(&op), &evict_all_retention()).await;

    assert_eq!(in_short(&requests), ["file:10"]);
    let reg = registries.get(&tenant1()).unwrap();
    assert!(reg.is_uploaded(sk(9)) && reg.is_rotated(sk(9)));
    assert!(!reg.is_remote_cataloged(sk(9)));
    assert!(!reg.is_uploaded(sk(10)));
}

/// Only an index file that is still local can be lost by a catalog that
/// vouches for it. An index file that is neither local nor on the remote
/// (it was evicted before the remote changed) does not hold the catalog
/// back: else the catalog would be refused at every start, and its local
/// files uploaded again every time.
#[tokio::test]
async fn an_index_file_that_is_not_local_does_not_hold_its_catalog_back() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    place_local_catalog_of(&mut reg, d(17), &[9, 10], 100, 200);
    track(&mut reg, make_entry(10).id);
    let (op, _op_tmp) = fs_operator();
    put(&op, &[&make_entry(10).remote_key]).await;

    let (_, requests) = compare_with(reg, &storage_of(&op), &evict_all_retention()).await;

    assert_eq!(in_short(&requests), ["catalog:[9, 10]"]);
}

/// A `stat` that fails says nothing about the index file, so it is uploaded
/// again (the same bytes to the same key), and the catalog stays here.
#[tokio::test]
async fn an_index_file_that_cannot_be_asked_for_counts_as_missing() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    place_local_catalog(&mut reg, d(17), 10, 100, 200);
    track(&mut reg, make_entry(10).id);
    let storage = MockStorage {
        stat: crate::storage::MockStat::Transient,
        ..MockStorage::default()
    };

    let (_, requests) = compare_with(reg, &storage, &evict_all_retention()).await;

    assert_eq!(in_short(&requests), ["file:10"]);
}

/// Nothing is asked about catalogs that hold no local index file back: those
/// below the oldest local one of their own process instance, and those of an
/// instance with none, whatever its seqs are.
#[tokio::test]
async fn the_floor_of_the_catalogs_asked_about_is_per_identity() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let prior = file_registry::Identity::new(machine(), instance2());
    track(&mut reg, file_registry::FileId::new(ident(), 0, 20, 0));
    place_local_catalog(&mut reg, d(17), 5, 100, 200);
    place_local_catalog_for(&mut reg, d(17), ident(), 20, 100, 200);
    place_local_catalog_for(&mut reg, d(17), prior, 50, 100, 200);
    // Every catalog is missing on this remote, and every index file is there.
    let storage = MockStorage {
        stat: crate::storage::MockStat::Found,
        ..MockStorage::default()
    };

    let (_, requests) = compare_with(reg, &storage, &evict_all_retention()).await;

    assert_eq!(in_short(&requests), ["catalog:[20]"]);
}

/// A confirmed catalog marks its index files under ITS OWN identity, not the
/// running process's.
#[tokio::test]
async fn a_confirmed_catalog_marks_under_its_own_identity() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let prior = file_registry::Identity::new(machine(), instance2());
    track(&mut reg, file_registry::FileId::new(prior, 0, 7, 0));
    place_local_catalog_for(&mut reg, d(17), prior, 7, 100, 200);
    let (op, _op_tmp) = fs_operator();
    put(&op, &[&catalog_key(d(17), prior, 7)]).await;

    let (registries, _) = compare_with(reg, &storage_of(&op), &evict_all_retention()).await;

    let reg = registries.get(&tenant1()).unwrap();
    assert!(reg.is_remote_cataloged(file_registry::SeqKey::new(prior, 7)));
    assert!(!reg.is_remote_cataloged(sk(7)));
}

/// A catalog that retention is about to delete is not uploaded: the upload
/// reads the file, and would race with its deletion.
#[tokio::test]
async fn a_catalog_that_retention_takes_is_not_uploaded() {
    let past = chrono::Utc::now().date_naive() - chrono::Duration::days(10);
    let week = RetentionConfig {
        horizon: std::time::Duration::from_secs(7 * 86_400),
        ..evict_all_retention()
    };
    for (date, marked, expected) in [
        (d(17), false, vec!["catalog:[10]".to_string()]),
        // Past the horizon when it is asked about.
        (past, false, vec![]),
        // Marked by retention between the snapshot and the answer.
        (d(17), true, vec![]),
    ] {
        let catalog_dir = tempfile::tempdir().unwrap();
        let mut reg = make_registry(catalog_dir.path());
        let path = place_local_catalog(&mut reg, date, 10, 100, 200);
        track(&mut reg, make_entry(10).id);
        let retention = match date == past {
            true => week.clone(),
            false => evict_all_retention(),
        };
        let storage = MockStorage {
            stat: crate::storage::MockStat::Found,
            ..MockStorage::default()
        };
        let local = snapshot(&mut reg, &retention);
        if marked {
            reg.catalog_files.mark_pending_deletion(&path);
        }
        let mut registries = registries_with(reg);
        let requests = ask_and_apply(&storage, local, &mut registries, &retention).await;
        assert_eq!(in_short(&requests), expected, "{date} {marked}");
    }
}

/// The files that no catalog names: one on the remote is cataloged and not
/// uploaded again, one that is not there is uploaded. Another machine's file,
/// another instance's at the same seq, and what is no index file say nothing
/// about a local one.
#[tokio::test]
async fn the_backlog_is_cataloged_or_uploaded() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let (uploaded, key) = remote_sfst_key(10);
    let (never_uploaded, _) = remote_sfst_key(11);
    track(&mut reg, uploaded);
    track(&mut reg, never_uploaded);
    let prior = file_registry::Identity::new(machine(), instance2());
    let foreign = file_registry::Identity::new(machine2(), instance());
    let today = chrono::Utc::now().date_naive();
    let prefix = crate::remote_keys::sfst_prefix("logs", &tenant1(), today);
    let storage = MockStorage {
        list_response: vec![
            key.clone(),
            remote_sfst_key_for(prior, 11).1,
            remote_sfst_key_for(foreign, 11).1,
            remote_sfst_key(12).1,
            format!("{prefix}not-a-valid-file-id"),
        ],
        ..MockStorage::default()
    };

    let (registries, requests) = compare_with(reg, &storage, &today_window_retention()).await;

    assert_eq!(in_short(&requests), ["file:11", "entry:10"]);
    let CatalogBuilderRequest::AddEntry { date, entry, .. } = &requests.entries[0] else {
        panic!("not an entry");
    };
    assert_eq!((*date, &entry.remote_key), (today, &key));
    let reg = registries.get(&tenant1()).unwrap();
    assert!(reg.is_uploaded(sk(10)) && !reg.is_remote_cataloged(sk(10)));
    assert!(!reg.is_uploaded(sk(11)));
}

/// The local catalogs are lost and the index files are not: the catalogs that
/// name those are read on the remote, so the files are neither uploaded nor
/// cataloged again, and may leave. A catalog that names none is not read.
#[tokio::test]
async fn catalogs_only_on_the_remote_vouch_for_the_backlog() {
    let (key, bytes) = catalog_object(&tenant1(), d(17), ident(), &[9, 10]);
    for (body, expected, reads) in [
        (bytes, vec![], 1),
        // One that is damaged there vouches for nothing.
        (
            b"damaged".to_vec(),
            vec!["file:9".to_string(), "file:10".to_string()],
            1,
        ),
    ] {
        let catalog_dir = tempfile::tempdir().unwrap();
        let mut reg = make_registry(catalog_dir.path());
        for seq in [9, 10] {
            let summary = sfst::Summary {
                min_timestamp_s: 100,
                max_timestamp_s: 200,
                ..empty_summary()
            };
            reg.sfst.track(make_entry(seq).id, ByteSize(1), summary);
        }
        let prior = file_registry::Identity::new(machine(), instance2());
        let mut storage = MockStorage {
            list_response: vec![
                key.clone(),
                // Below the files, of another instance, of another time.
                catalog_key(d(17), ident(), 8),
                catalog_key(d(17), prior, 50),
                crate::remote_keys::catalog("logs", d(17), &tenant1(), ident(), 60, 300, 400),
            ],
            ..MockStorage::default()
        };
        storage.read_bodies.insert(key.clone(), body);

        let (registries, requests) = compare_with(reg, &storage, &evict_all_retention()).await;

        assert_eq!(in_short(&requests), expected);
        let calls = storage
            .read_calls
            .load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(calls, reads);
        let reg = registries.get(&tenant1()).unwrap();
        for seq in [9, 10] {
            assert_eq!(reg.is_remote_cataloged(sk(seq)), expected.is_empty());
        }
    }
}

/// What happens after the snapshot is the running path's: a file made since is
/// neither uploaded nor cataloged by recovery, though the remote may have it
/// already, and one that is gone is not either.
#[tokio::test]
async fn only_files_of_the_snapshot_are_acted_on() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    for seq in [1, 2] {
        track(&mut reg, remote_sfst_key(seq).0);
    }
    let storage = MockStorage {
        list_response: vec![remote_sfst_key(1).1, remote_sfst_key(3).1],
        ..MockStorage::default()
    };
    let retention = today_window_retention();
    let local = snapshot(&mut reg, &retention);
    for seq in [3, 4] {
        track(&mut reg, remote_sfst_key(seq).0);
    }
    for seq in [1, 2] {
        reg.evict_seq(sk(seq));
    }
    // Another instance's file at the sequence of one that is gone.
    let other = file_registry::Identity::new(machine(), instance2());
    track(&mut reg, remote_sfst_key_for(other, 2).0);
    let mut registries = registries_with(reg);

    let requests = ask_and_apply(&storage, local, &mut registries, &retention).await;

    assert_eq!(in_short(&requests), Vec::<String>::new());
    let reg = registries.get(&tenant1()).unwrap();
    assert!(!reg.is_uploaded(sk(3)));
}

/// Every catalog of this machine is held by name after a wipe, over tenants
/// and dates (also the tenant of an agent without authentication), and none is
/// read. A real store with nested directories: a LIST that is not recursive
/// would find none.
#[tokio::test]
async fn the_listing_names_the_catalogs_of_every_date_and_tenant() {
    let (op, _op_tmp) = fs_operator();
    let foreign = file_registry::Identity::new(machine2(), instance());
    let default = TenantId::default_tenant();
    let mut own = Vec::new();
    for (tenant, date, seqs) in [
        ("t1", d(17), [1, 2]),
        ("t1", d(18), [3, 4]),
        ("t2", d(17), [5, 6]),
        (default.as_str(), d(18), [7, 8]),
    ] {
        let tenant = TenantId::from(tenant);
        let (key, _) = catalog_object(&tenant, date, ident(), &seqs);
        put(&op, &[&key]).await;
        own.push((tenant, key));
    }
    let (foreign_key, _) = catalog_object(&TenantId::from("t3"), d(17), foreign, &[50]);
    put(
        &op,
        &[&foreign_key, "v2/logs/catalog/2026-04-17/t1/junk.catalog"],
    )
    .await;
    let catalog_dir = tempfile::tempdir().unwrap();
    let reg = make_registry(catalog_dir.path());

    let (registries, _) = compare_with(reg, &storage_of(&op), &evict_all_retention()).await;

    let mut found = Vec::new();
    for tenant in registries.tenant_ids() {
        let files = &registries.get(&tenant).unwrap().catalog_files;
        assert!(files.is_empty(), "no local file");
        for (_, file) in files.by_name_overlapping(&everything()) {
            let key = crate::remote_keys::ParsedCatalogKey::of(&tenant, file);
            found.push((tenant.clone(), key.remote_key("logs")));
        }
    }
    found.sort();
    own.sort();
    assert_eq!(found, own);
    assert!(registries.get(&TenantId::from("t3")).is_none());
}

fn everything() -> file_registry::Query {
    file_registry::Query {
        time_range: 0..u32::MAX,
        partition_keys: Vec::new(),
    }
}

/// Names that are no catalog's are skipped: a bad tenant, a path out of the
/// tree, a wrong number of segments, and a directory placeholder.
#[tokio::test]
async fn hostile_names_are_skipped() {
    let storage = MockStorage {
        list_response: vec![
            "v2/logs/catalog/2026-04-17/bad!tenant/x.catalog".to_owned(),
            "v2/logs/catalog/2026-04-17/../etc/passwd".to_owned(),
            "v2/logs/catalog/2026-04-17".to_owned(),
            "v2/logs/catalog/2026-04-17/t1/".to_owned(),
        ],
        ..MockStorage::default()
    };
    let catalog_dir = tempfile::tempdir().unwrap();
    let reg = make_registry(catalog_dir.path());
    let (registries, _) = compare_with(reg, &storage, &evict_all_retention()).await;
    assert_eq!(registries.tenant_ids(), [tenant1()]);
    let files = &registries.get(&tenant1()).unwrap().catalog_files;
    assert_eq!(files.by_name_overlapping(&everything()).count(), 0);
}

/// Names past the tenant's horizon are not taken, and make no tenant.
#[tokio::test]
async fn names_past_the_horizon_are_not_taken() {
    let today = chrono::Utc::now().date_naive();
    let of = |tenant: &str, days: i64, seq: u64| {
        let date = today - chrono::Duration::days(days);
        catalog_object(&TenantId::from(tenant), date, ident(), &[seq]).0
    };
    let storage = MockStorage {
        list_response: vec![of("tenant1", 8, 1), of("tenant1", 7, 2), of("gone", 8, 3)],
        ..MockStorage::default()
    };
    let week = RetentionConfig {
        horizon: std::time::Duration::from_secs(7 * 86_400),
        ..evict_all_retention()
    };
    let catalog_dir = tempfile::tempdir().unwrap();
    let reg = make_registry(catalog_dir.path());
    let (registries, _) = compare_with(reg, &storage, &week).await;
    let files = &registries.get(&tenant1()).unwrap().catalog_files;
    let held = files.by_name_overlapping(&everything());
    assert_eq!(held.map(|(_, f)| f.max_seq).collect::<Vec<_>>(), [2]);
    assert_eq!(registries.tenant_ids(), [tenant1()]);
}

/// A damaged local catalog is known by name after the comparison, so the query
/// that needs it downloads it.
#[tokio::test]
async fn a_quarantined_catalog_is_known_by_name_again() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let path = place_local_catalog(&mut reg, d(17), 10, 100, 200);
    std::fs::write(&path, b"torn").unwrap();
    let storage = MockStorage {
        list_response: vec![catalog_key(d(17), ident(), 10)],
        ..MockStorage::default()
    };
    let (registries, _) = compare_with(reg, &storage, &evict_all_retention()).await;
    let files = &registries.get(&tenant1()).unwrap().catalog_files;
    assert!(files.is_by_name(&path) && files.is_empty());
    assert!(quarantine_exists(&path));
}

/// A store whose first `failures` LISTs fail or hang, and which then answers
/// that it has nothing: an outage that ends.
struct RecoveringStorage {
    failures: usize,
    hang: bool,
    list_calls: std::sync::atomic::AtomicUsize,
}

impl Storage for RecoveringStorage {
    async fn write(&self, _: &str, _: Vec<u8>) -> Result<WriteMeta, StorageError> {
        unreachable!("the comparison writes nothing")
    }
    async fn list(&self, _prefix: &str) -> Result<Vec<String>, StorageError> {
        let calls = &self.list_calls;
        if calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= self.failures {
            return Ok(Vec::new());
        }
        if self.hang {
            std::future::pending::<()>().await;
        }
        Err(StorageError::Other(anyhow::anyhow!("connection refused")))
    }
    async fn read(&self, _: &str) -> Result<Vec<u8>, StorageError> {
        unreachable!("an empty listing has nothing to read")
    }
    async fn read_soon(&self, _: &str) -> Result<Vec<u8>, StorageError> {
        unreachable!("only queries read so")
    }
    async fn read_range(&self, _: &str, _: std::ops::Range<u64>) -> Result<Vec<u8>, StorageError> {
        unreachable!("the recovery reads whole objects")
    }
    async fn stat(&self, _: &str) -> Result<(), StorageError> {
        unreachable!("no local catalog, so nothing to ask for")
    }
}

/// A store that refuses, or that does not answer in time, is asked again until
/// it answers, and the backlog waits for that.
#[tokio::test(start_paused = true)]
async fn the_remote_is_asked_until_it_answers() {
    for (hang, expected_s) in [(false, 60), (true, 60 + 2 * 300)] {
        let storage = RecoveringStorage {
            failures: 2,
            hang,
            list_calls: Default::default(),
        };
        let catalog_dir = tempfile::tempdir().unwrap();
        let mut reg = make_registry(catalog_dir.path());
        track(&mut reg, remote_sfst_key(1).0);
        let started = tokio::time::Instant::now();
        let (_, requests) = compare_with(reg, &storage, &today_window_retention()).await;
        assert_eq!(in_short(&requests), ["file:1"]);
        assert_eq!(started.elapsed().as_secs(), expected_s, "hang: {hang}");
    }
}

/// The end of the ledger ends the wait for a store that hangs.
#[tokio::test(start_paused = true)]
async fn a_cancel_ends_the_wait_for_the_remote() {
    let storage = RecoveringStorage {
        failures: usize::MAX,
        hang: true,
        list_calls: Default::default(),
    };
    let cancel = CancellationToken::new();
    let local = LocalState::new(0, "logs", machine());
    let (remote, ()) = tokio::join!(
        list_catalogs(&storage, &local, long_timeout(), &cancel),
        async {
            tokio::time::sleep(std::time::Duration::from_secs(1000)).await;
            cancel.cancel();
        }
    );
    assert!(remote.is_none());
}

/// A store that has the catalog of files 1 and 2, of which only file 2 is
/// still local, and refuses something of it.
struct Partly {
    catalog: (String, Vec<u8>),
    /// Refused reads of the catalog before the first that is answered.
    refused_reads: std::sync::atomic::AtomicUsize,
    /// The LISTs of index files do not end.
    slow_days: bool,
}

impl Storage for Partly {
    async fn write(&self, _: &str, _: Vec<u8>) -> Result<WriteMeta, StorageError> {
        unreachable!("recovery only queues uploads")
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        if prefix == crate::remote_keys::catalog_prefix("logs") {
            return Ok(vec![self.catalog.0.clone()]);
        }
        if self.slow_days {
            std::future::pending::<()>().await;
        }
        Ok(Vec::new())
    }
    async fn read(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        assert_eq!(key, self.catalog.0);
        let left = &self.refused_reads;
        let one_less = |n: usize| n.checked_sub(1);
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        match left.fetch_update(relaxed, relaxed, one_less) {
            Ok(_) => Err(StorageError::Other(anyhow::anyhow!("denied"))),
            Err(_) => Ok(self.catalog.1.clone()),
        }
    }
    async fn read_soon(&self, _: &str) -> Result<Vec<u8>, StorageError> {
        unreachable!("no query here")
    }
    async fn read_range(&self, _: &str, _: std::ops::Range<u64>) -> Result<Vec<u8>, StorageError> {
        unreachable!("no query here")
    }
    async fn stat(&self, _: &str) -> Result<(), StorageError> {
        unreachable!("no local catalog here")
    }
}

/// A catalog that cannot be read now is asked for again. Taken as naming
/// nothing, it would be replaced by one of file 2 alone, and file 1, only on
/// the remote, would be in no catalog.
#[tokio::test(start_paused = true)]
async fn a_catalog_whose_read_is_refused_is_not_replaced() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    let summary = sfst::Summary {
        min_timestamp_s: 100,
        max_timestamp_s: 200,
        ..empty_summary()
    };
    reg.sfst.track(remote_sfst_key(2).0, ByteSize(1), summary);
    let today = chrono::Utc::now().date_naive();
    let storage = Partly {
        catalog: catalog_object(&tenant1(), today, ident(), &[1, 2]),
        refused_reads: 2.into(),
        slow_days: false,
    };
    let (registries, requests) = compare_with(reg, &storage, &today_window_retention()).await;
    assert_eq!(in_short(&requests), Vec::<String>::new());
    let reg = registries.get(&tenant1()).unwrap();
    assert!(reg.is_remote_cataloged(sk(2)));
}

/// A catalog that can never be read holds back only the files that it may
/// name: not a later one, and not those of another tenant.
#[tokio::test(start_paused = true)]
async fn a_catalog_that_is_never_readable_holds_back_only_its_files() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let retention = today_window_retention();
    let mut reg = make_registry(catalog_dir.path());
    for seq in [2, 3] {
        let summary = sfst::Summary {
            min_timestamp_s: 100,
            max_timestamp_s: 200,
            ..empty_summary()
        };
        reg.sfst.track(remote_sfst_key(seq).0, ByteSize(1), summary);
    }
    let today = chrono::Utc::now().date_naive();
    let storage = Partly {
        catalog: catalog_object(&tenant1(), today, ident(), &[1, 2]),
        refused_reads: usize::MAX.into(),
        slow_days: false,
    };
    let mut local = snapshot(&mut reg, &retention);
    let mut registries = registries_with(reg);
    let other = TenantId::from("other");
    let second = registries.get_or_create(&other);
    track(second, remote_sfst_key(1).0);
    local.take(second, Vec::new(), &retention, &IngestConfig::default());

    let cancel = CancellationToken::new();
    let listed = list_catalogs(&storage, &local, long_timeout(), &cancel).await;
    let catalogs = listed.unwrap();
    let mut events = Vec::new();
    let ask = ask_remote(
        &storage,
        local,
        &catalogs,
        long_timeout(),
        &cancel,
        |state| {
            events.push(in_short(&state.apply(&mut registries)));
        },
    );
    let day = std::time::Duration::from_secs(86_400);
    assert!(
        tokio::time::timeout(day, ask).await.is_err(),
        "still asking"
    );
    assert_eq!(events[0], ["file:3", "file:1"]);
    assert!(events.len() > 2 && events[1..].iter().all(Vec::is_empty));
    let reg = registries.get(&tenant1()).unwrap();
    assert!(!reg.is_uploaded(sk(2)) && !reg.is_remote_cataloged(sk(2)));
}

/// A day of index files that cannot be listed holds nothing else back: its
/// files are uploaded again.
#[tokio::test(start_paused = true)]
async fn a_day_that_cannot_be_listed_only_repeats_uploads() {
    let catalog_dir = tempfile::tempdir().unwrap();
    let mut reg = make_registry(catalog_dir.path());
    track(&mut reg, remote_sfst_key(3).0);
    let today = chrono::Utc::now().date_naive();
    let storage = Partly {
        catalog: catalog_object(&tenant1(), today, ident(), &[1, 2]),
        refused_reads: 0.into(),
        slow_days: true,
    };
    let (registries, requests) = compare_with(reg, &storage, &today_window_retention()).await;
    assert_eq!(in_short(&requests), ["file:3"]);
    let reg = registries.get(&tenant1()).unwrap();
    let known = reg.remote_plan_input(&[everything()]).by_name.len();
    assert_eq!(known, 1);
}
