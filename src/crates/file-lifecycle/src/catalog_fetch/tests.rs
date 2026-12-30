//! Tests of the downloads of catalogs: what a plan gets, how often the store is
//! asked, and what is left in the registries, the directory and the state of
//! the fetcher.

use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::NaiveDate;
use file_registry::{FileId, InstanceId, Query, SeqKey, TenantId, TimestampNs};

use super::*;
use crate::query::RemotePlan;
use crate::storage::WriteMeta;

fn machine() -> MachineId {
    MachineId::new(uuid::Uuid::from_u128(1)).unwrap()
}

fn identity() -> Identity {
    Identity::new(
        machine(),
        InstanceId::new(uuid::Uuid::from_u128(2)).unwrap(),
    )
}

fn tenant() -> TenantId {
    TenantId::from("tenant1")
}

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 4, 17).unwrap()
}

/// The catalog of the one index file `seq`, whose records are of the seconds
/// `100 * seq` to `100 * seq + 50`.
fn catalog(seq: u64) -> (ParsedCatalogKey, Vec<u8>) {
    let (partition_key, content_meta) = crate::test_helpers::identity_for("prod", "api");
    let id = FileId::new(identity(), 0, seq, partition_key);
    let min_timestamp_s = 100 * seq as u32;
    let max_timestamp_s = min_timestamp_s + 50;
    let mut catalog = Catalog::new(tenant(), date(), identity());
    catalog.add(CatalogEntry {
        id,
        remote_key: crate::remote_keys::sfst("logs", &tenant(), date(), id),
        min_timestamp_s,
        max_timestamp_s,
        record_count: 1,
        content_meta,
        size: ByteSize(1),
        uploaded_at_ns: TimestampNs(0),
        remote_etag: None,
    });
    let key = ParsedCatalogKey {
        date: date(),
        tenant_id: tenant(),
        identity: identity(),
        max_seq: seq,
        min_timestamp_s,
        max_timestamp_s,
    };
    (key, catalog.to_container_bytes().unwrap())
}

/// What the store does when it is asked for a catalog.
#[derive(Clone)]
enum Does {
    Gives(Vec<u8>),
    HasNone,
    Refuses,
    Denies,
    Hangs,
}

/// A store of catalogs that says how often it was asked, and how many
/// questions were on their way at once.
#[derive(Clone, Default)]
struct Store {
    does: Arc<Mutex<HashMap<String, Does>>>,
    asked: Arc<AtomicUsize>,
    now: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
}

impl Store {
    fn set(&self, key: &ParsedCatalogKey, does: Does) {
        let key = key.remote_key("logs");
        self.does.lock().unwrap().insert(key, does);
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }
}

impl Storage for Store {
    async fn write(&self, _: &str, _: Vec<u8>) -> Result<WriteMeta, StorageError> {
        unreachable!("a query writes nothing")
    }
    async fn list(&self, _: &str) -> Result<Vec<String>, StorageError> {
        unreachable!("a query lists nothing")
    }
    async fn read(&self, _: &str) -> Result<Vec<u8>, StorageError> {
        unreachable!("a query does not wait out the long retries")
    }
    async fn read_soon(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let now = self.now.fetch_add(1, Ordering::Relaxed) + 1;
        self.most.fetch_max(now, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let does = self.does.lock().unwrap()[key].clone();
        if matches!(does, Does::Hangs) {
            std::future::pending::<()>().await;
        }
        self.now.fetch_sub(1, Ordering::Relaxed);
        match does {
            Does::Gives(bytes) => Ok(bytes),
            Does::HasNone => Err(StorageError::NotFound),
            Does::Refuses => Err(StorageError::Unavailable(anyhow::anyhow!("refused"))),
            Does::Denies | Does::Hangs => Err(StorageError::Other(anyhow::anyhow!("denied"))),
        }
    }
    async fn read_range(&self, _: &str, _: std::ops::Range<u64>) -> Result<Vec<u8>, StorageError> {
        unreachable!("catalogs are read whole")
    }
    async fn stat(&self, _: &str) -> Result<(), StorageError> {
        unreachable!("a query asks for no presence")
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    registries: Arc<RwLock<TenantRegistries>>,
    fetch: CatalogFetch<Store>,
}

impl Fixture {
    /// The catalogs of `seqs` on the remote, known by name and nothing local.
    async fn new(seqs: impl IntoIterator<Item = u64>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = |name: &str| dir.path().join(name);
        let mut registries = TenantRegistries::new(base("wal"), base("index"), base("catalog"));
        let store = Store::default();
        let files = &mut registries.get_or_create(&tenant()).catalog_files;
        for seq in seqs {
            let (key, bytes) = catalog(seq);
            files.add_by_name(
                key.date,
                key.identity,
                key.max_seq,
                key.min_timestamp_s,
                key.max_timestamp_s,
            );
            store.set(&key, Does::Gives(bytes));
        }
        let registries = Arc::new(RwLock::new(registries));
        let fetch = CatalogFetch::new(store.clone(), Arc::clone(&registries), "logs", machine());
        Self {
            dir,
            store,
            registries,
            fetch,
        }
    }

    async fn plan(&self, window: std::ops::Range<u32>) -> RemotePlan {
        self.plan_until(window, &CancellationToken::new()).await
    }

    async fn plan_until(
        &self,
        time_range: std::ops::Range<u32>,
        cancel: &CancellationToken,
    ) -> RemotePlan {
        let query = Query {
            time_range,
            partition_keys: Vec::new(),
        };
        let input = {
            let registries = self.registries.read().await;
            registries.remote_plan_input(&tenant(), &[query])
        };
        self.fetch.complete(input, cancel).await.plan()
    }

    /// Where the catalog of `seq` is installed.
    fn path(&self, seq: u64) -> PathBuf {
        let (key, _) = catalog(seq);
        let base = self.dir.path().join("catalog");
        otel_catalog::Registry::new(&base, tenant()).file_path(
            key.date,
            key.identity,
            key.max_seq,
            key.min_timestamp_s,
            key.max_timestamp_s,
        )
    }

    /// Every file under the catalog directory.
    fn files(&self) -> Vec<PathBuf> {
        let Ok(dir) = std::fs::read_dir(self.path(1).parent().unwrap()) else {
            return Vec::new();
        };
        dir.map(|entry| entry.unwrap().path()).collect()
    }

    fn running(&self) -> usize {
        self.fetch.shared.state().running.len()
    }
}

const ALL: std::ops::Range<u32> = 0..u32::MAX;

fn seqs(plan: &RemotePlan) -> Vec<u64> {
    plan.union.iter().map(|e| SeqKey::from(&e.id).seq).collect()
}

#[tokio::test]
async fn a_query_downloads_the_catalogs_of_its_window_once() {
    let f = Fixture::new(1..=5).await;

    let plan = f.plan(200..320).await;
    assert_eq!(seqs(&plan), [2, 3]);
    assert!(plan.unreadable.is_empty());
    assert_eq!(f.store.asked(), 2, "only those of the window");
    for seq in [2, 3] {
        assert_eq!(std::fs::read(f.path(seq)).unwrap(), catalog(seq).1);
    }
    assert_eq!(f.files().len(), 2, "no temporary file is left");

    // They are local files now, and the next start finds them.
    assert_eq!(seqs(&f.plan(200..320).await), [2, 3]);
    assert_eq!(f.store.asked(), 2);
    let registries = f.registries.read().await;
    let mut again = otel_catalog::Registry::new(&f.dir.path().join("catalog"), tenant());
    again.recover();
    assert_eq!(again.len(), 2);
    let files = &registries.get(&tenant()).unwrap().catalog_files;
    let sizes = |files: &otel_catalog::Registry| -> Vec<_> {
        files.iter().map(|(p, f)| (p.clone(), f.size)).collect()
    };
    assert_eq!(sizes(files), sizes(&again));
}

/// The plan of a wiped disk is the one of a disk that has every catalog.
#[tokio::test]
async fn the_plan_is_that_of_local_catalogs() {
    let f = Fixture::new(1..=5).await;
    let fetched = f.plan(ALL).await;
    let local = f.plan(ALL).await;
    assert_eq!(f.store.asked(), 5);
    assert_eq!(fetched.per_range, local.per_range);
    assert_eq!(fetched.union, local.union);
}

#[tokio::test]
async fn queries_at_once_share_a_download() {
    let f = Fixture::new(1..=3).await;
    let plans = futures::future::join_all((0..8).map(|_| f.plan(ALL))).await;
    for plan in plans {
        assert_eq!(seqs(&plan), [1, 2, 3]);
    }
    assert_eq!(f.store.asked(), 3);
    assert_eq!(f.running(), 0);
}

#[tokio::test(start_paused = true)]
async fn downloads_run_together_up_to_their_limit() {
    let f = Fixture::new(1..=600).await;
    let plan = f.plan(ALL).await;
    assert_eq!(plan.union.len(), 600);
    assert_eq!(f.store.most.load(Ordering::Relaxed), FETCHES_AT_ONCE);
}

/// Without the download, what the remote has is reported, never missing in
/// silence.
#[tokio::test]
async fn a_plan_without_the_download_reports_the_catalogs() {
    let f = Fixture::new([1, 2]).await;
    let query = Query {
        time_range: 100..160,
        partition_keys: Vec::new(),
    };
    let mut registries = f.registries.write().await;
    let input = registries.remote_plan_input(&tenant(), std::slice::from_ref(&query));
    let plan = input.plan();
    assert_eq!(plan.unreadable.len(), 1);
    assert_eq!(plan.unreadable[0].path, f.path(1));
    assert!(!plan.not_listed);

    registries.set_remote_catalogs_listed(false);
    for tenant in [tenant(), TenantId::from("unknown")] {
        let input = registries.remote_plan_input(&tenant, std::slice::from_ref(&query));
        assert!(input.plan().not_listed);
    }
}

#[tokio::test]
async fn one_that_is_gone_is_forgotten() {
    let f = Fixture::new([1, 2]).await;
    f.store.set(&catalog(1).0, Does::HasNone);
    for _ in 0..2 {
        let plan = f.plan(ALL).await;
        assert_eq!(seqs(&plan), [2]);
        assert!(plan.unreadable.is_empty());
    }
    assert_eq!(f.store.asked(), 2);
}

/// One that fails its check is unreadable, and not asked for again.
#[tokio::test(start_paused = true)]
async fn one_that_fails_its_check_is_asked_for_once() {
    let f = Fixture::new([1, 2]).await;
    f.store.set(&catalog(1).0, Does::Gives(catalog(3).1));
    for _ in 0..3 {
        let plan = f.plan(ALL).await;
        assert_eq!(seqs(&plan), [2]);
        assert_eq!(plan.unreadable.len(), 1);
        tokio::time::sleep(2 * QUIET_TIME).await;
    }
    assert_eq!(f.store.asked(), 2);
    assert!(!f.path(1).exists());
}

/// A store that does not answer, or that refuses, costs one wait however many
/// catalogs a query needs, and is left alone for a while. When it is back, its
/// catalogs are too.
#[tokio::test(start_paused = true)]
async fn a_store_that_does_not_answer_is_left_alone() {
    // One more download can begin between the first failure and the second.
    for (does, at_most) in [
        (Does::Hangs, Duration::from_secs(21)),
        (Does::Refuses, Duration::from_secs(1)),
    ] {
        let f = Fixture::new(1..=1000).await;
        for seq in 1..=1000 {
            f.store.set(&catalog(seq).0, does.clone());
        }
        let started = Instant::now();
        let plan = f.plan(ALL).await;
        assert_eq!(plan.unreadable.len(), 1000);
        assert!(started.elapsed() < at_most, "{:?}", started.elapsed());
        let asked = f.store.asked();
        assert!(asked <= FETCHES_AT_ONCE + 1, "{asked}");

        let started = Instant::now();
        assert_eq!(f.plan(ALL).await.unreadable.len(), 1000);
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(f.store.asked(), asked);

        for seq in 1..=1000 {
            f.store.set(&catalog(seq).0, Does::Gives(catalog(seq).1));
        }
        tokio::time::sleep(QUIET_TIME).await;
        assert_eq!(f.plan(ALL).await.union.len(), 1000);
    }
}

/// A store that answers for others is not left alone for one that fails; that
/// one is, for a while.
#[tokio::test(start_paused = true)]
async fn one_that_fails_costs_no_other() {
    for does in [Does::Hangs, Does::Denies] {
        let f = Fixture::new([1, 2, 3]).await;
        f.store.set(&catalog(1).0, does);
        let plan = f.plan(0..260).await;
        assert_eq!((seqs(&plan), plan.unreadable.len()), (vec![2], 1));
        let plan = f.plan(ALL).await;
        assert_eq!((seqs(&plan), plan.unreadable.len()), (vec![2, 3], 1));
        assert_eq!(f.store.asked(), 3);
        f.store.set(&catalog(1).0, Does::Gives(catalog(1).1));
        tokio::time::sleep(QUIET_TIME).await;
        assert_eq!(seqs(&f.plan(ALL).await), [1, 2, 3]);
    }
}

/// The only catalog that queries ask for, and that the store cannot give, says
/// nothing of the others, however often it is tried.
#[tokio::test(start_paused = true)]
async fn one_that_always_fails_does_not_silence_the_store() {
    for does in [Does::Hangs, Does::Refuses] {
        let f = Fixture::new([1, 2, 3]).await;
        f.store.set(&catalog(1).0, does);
        for seq in [2, 3] {
            assert_eq!(f.plan(100..160).await.unreadable.len(), 1);
            let others = 100 * seq..100 * seq + 60;
            assert_eq!(seqs(&f.plan(others).await), [u64::from(seq)]);
            tokio::time::sleep(QUIET_TIME).await;
        }
    }
}

/// A call that is cancelled returns at once and says what it lacks; one that
/// is dropped leaves nothing behind. The next query is not held up by either.
#[tokio::test(start_paused = true)]
async fn a_call_that_ends_early_leaves_nothing_behind() {
    let f = Fixture::new([1]).await;
    f.store.set(&catalog(1).0, Does::Hangs);
    let cancel = CancellationToken::new();
    let started = Instant::now();
    let (plan, ()) = tokio::join!(f.plan_until(ALL, &cancel), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        cancel.cancel();
    });
    assert_eq!(started.elapsed(), Duration::from_secs(1));
    assert_eq!(plan.unreadable.len(), 1);

    let dropped = tokio::time::timeout(Duration::from_secs(1), f.plan(ALL)).await;
    assert!(dropped.is_err());
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(f.running(), 0, "its download ended with it");

    f.store.set(&catalog(1).0, Does::Gives(catalog(1).1));
    assert_eq!(seqs(&f.plan(ALL).await), [1]);
    assert_eq!(f.running(), 0);
    assert_eq!(f.files(), [f.path(1)]);
}

/// A query that joins a download does not lose it to the end of the query that
/// started it.
#[tokio::test(start_paused = true)]
async fn a_download_lives_as_long_as_one_query_waits() {
    let f = Fixture::new([1]).await;
    let first = tokio::time::timeout(Duration::from_millis(20), f.plan(ALL));
    let (first, second) = tokio::join!(first, f.plan(ALL));
    assert!(first.is_err());
    assert_eq!(seqs(&second), [1]);
    assert_eq!(f.store.asked(), 1);
}

/// Retention forgets the catalog while it is downloaded: no file is left that
/// nobody would delete.
#[tokio::test(start_paused = true)]
async fn retention_wins_over_a_download() {
    let f = Fixture::new([1]).await;
    let (plan, ()) = tokio::join!(f.plan(ALL), async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut registries = f.registries.write().await;
        let files = &mut registries.get_mut(&tenant()).unwrap().catalog_files;
        files.drop_by_name_older(0, date() + chrono::Duration::days(1));
    });
    assert!(plan.union.is_empty() && plan.unreadable.is_empty());
    assert!(f.files().is_empty());
    let registries = f.registries.read().await;
    assert!(registries.get(&tenant()).unwrap().catalog_files.is_empty());
}

/// A catalog that cannot be installed still answers the query.
#[tokio::test]
async fn a_failed_install_does_not_lose_the_answer() {
    let f = Fixture::new([1, 2]).await;
    // A file where the date's directory should be.
    let day = f.path(1).parent().unwrap().parent().unwrap().to_path_buf();
    std::fs::create_dir_all(day.parent().unwrap()).unwrap();
    std::fs::write(&day, b"in the way").unwrap();
    let plan = f.plan(ALL).await;
    assert_eq!((seqs(&plan), plan.unreadable.len()), (vec![1, 2], 0));
    std::fs::remove_file(&day).unwrap();
    assert_eq!(seqs(&f.plan(ALL).await), [1, 2]);
    assert!(f.path(1).exists());
}
