// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases of a daemon in a directory of their own, and the rows that the tests write.

use std::{
    collections::HashSet,
    fs,
    ops::ControlFlow,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use nd_base::{Algorithm, ChartType, DbMode};
use nd_metadata::{
    ArchivedHost, Chart, ChartSummary, Context, Dimension, DimensionData, DimensionRetention,
    DimensionSummary, Host, Label, Limits, LoadPolicy, Loaded, Reader, Store, Write,
};
use nd_sqlite::{Config, Database, Location, Settings, open_context, open_meta};
use tempfile::TempDir;
use uuid::Uuid;

pub(crate) const PARENT: Uuid = Uuid::from_u128(0x11111111_1111_4111_8111_111111111111);

pub(crate) const CHILD: Uuid = Uuid::from_u128(0x22222222_2222_4222_8222_222222222222);

pub(crate) const ANY_TIME: LoadPolicy = LoadPolicy {
    now: 1_800_000_000,
    cleanup_ephemeral_after: 0,
};

/// The engine of the tests: these dimensions have no data.
#[derive(Default)]
pub(crate) struct Engine {
    pub(crate) gone: Mutex<HashSet<Uuid>>,
    pub(crate) none_at_all: bool,
}

impl DimensionData for Engine {
    fn retention(&self, dimension: Uuid) -> DimensionRetention {
        if self.none_at_all {
            DimensionRetention::NoEngine
        } else if self.gone.lock().unwrap().contains(&dimension) {
            DimensionRetention::Gone
        } else {
            DimensionRetention::Stored
        }
    }
}

pub(crate) struct Daemon {
    pub(crate) store: Arc<Store>,
    pub(crate) meta: Arc<Database>,
    pub(crate) context: Arc<Database>,
    pub(crate) dir: TempDir,
}

pub(crate) fn open(dir: TempDir) -> Daemon {
    let config = Config::new(Location::Directory(dir.path().into()), Settings::default());
    let meta = Arc::new(open_meta(&config).unwrap());
    let context = Arc::new(open_context(&config).unwrap());
    Daemon {
        store: Arc::new(Store::new(Arc::clone(&meta), Arc::clone(&context))),
        meta,
        context,
        dir,
    }
}

pub(crate) fn empty() -> Daemon {
    open(TempDir::new().unwrap())
}

pub(crate) fn from_c() -> Daemon {
    let dir = TempDir::new().unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/c-parent");
    for file in ["netdata-meta.db", "context-meta.db"] {
        fs::copy(fixtures.join(file), dir.path().join(file)).unwrap();
    }
    open(dir)
}

impl Daemon {
    pub(crate) fn apply(&self, batch: &[Write]) {
        self.store.apply(batch, &Engine::default()).unwrap();
    }

    pub(crate) fn reader(&self) -> Reader {
        self.store.reader().unwrap()
    }

    pub(crate) fn count(&self, sql: &str) -> i64 {
        let db = self.meta.lock().unwrap();
        db.query_first(sql, [], |row| row.get(0).unwrap())
            .unwrap()
            .unwrap()
    }

    pub(crate) fn hosts(&self, policy: LoadPolicy) -> (Vec<ArchivedHost>, Loaded) {
        let mut hosts = Vec::new();
        let loaded = self
            .reader()
            .for_each_archived_host(policy, |host| {
                hosts.push(host);
                ControlFlow::Continue(())
            })
            .unwrap();
        (hosts, loaded)
    }

    pub(crate) fn charts(&self, host: Uuid) -> Vec<ChartSummary> {
        let mut charts = Vec::new();
        self.reader()
            .for_each_chart(host, |chart| {
                charts.push(chart);
                ControlFlow::Continue(())
            })
            .unwrap();
        charts
    }

    pub(crate) fn dimensions(&self, host: Uuid) -> Vec<DimensionSummary> {
        let mut dimensions = Vec::new();
        self.reader()
            .for_each_dimension(host, |dimension| {
                dimensions.push(dimension);
                ControlFlow::Continue(())
            })
            .unwrap();
        dimensions
    }

    pub(crate) fn contexts(&self, host: Uuid) -> Vec<Context> {
        let mut contexts = Vec::new();
        self.reader()
            .for_each_context(host, |context| {
                contexts.push(context);
                ControlFlow::Continue(())
            })
            .unwrap();
        contexts
    }
}

pub(crate) fn host(id: Uuid, hops: i32) -> Host {
    Host {
        id,
        hostname: format!("host-{hops}"),
        registry_hostname: "registry".into(),
        update_every: 2,
        os: "linux".into(),
        timezone: "Etc/UTC".into(),
        hops,
        memory_mode: DbMode::DbEngine,
        abbrev_timezone: "UTC".into(),
        utc_offset: 3600,
        program_name: "netdata".into(),
        program_version: "v2".into(),
        history_entries: 3600,
        health_enabled: true,
        last_connected: 1_700_000_000,
    }
}

pub(crate) fn chart(id: u128, host: Uuid) -> Chart {
    Chart {
        id: Uuid::from_u128(id),
        host,
        type_: "disk".into(),
        name_in_type: format!("c{id}"),
        name: Some(String::new()),
        family: "family".into(),
        context: "disk.io".into(),
        title: "Title".into(),
        units: "KiB/s".into(),
        plugin: "proc.plugin".into(),
        module: String::new(),
        priority: 200,
        update_every: 1,
        chart_type: ChartType::Area,
        memory_mode: DbMode::DbEngine,
        history_entries: 0,
    }
}

pub(crate) fn dimension(id: u128, chart: u128) -> Dimension {
    Dimension {
        id: Uuid::from_u128(id),
        chart: Uuid::from_u128(chart),
        dimension_id: format!("d{id}"),
        name: "reads".into(),
        multiplier: -1,
        divisor: 1024,
        algorithm: Algorithm::Incremental,
        hidden: false,
    }
}

pub(crate) fn label(name: &str, value: &str) -> Label {
    Label {
        name: name.into(),
        value: value.into(),
        source: 2,
    }
}

pub(crate) fn stored_host(id: Uuid, hops: i32) -> Write {
    Write::Host(Box::new(host(id, hops)))
}

pub(crate) fn stored_chart(id: u128, host: Uuid) -> Write {
    Write::Chart(Box::new(chart(id, host)))
}

pub(crate) fn stored_dimension(id: u128, chart: u128) -> Write {
    Write::Dimension(Box::new(dimension(id, chart)))
}

pub(crate) fn limits() -> Limits {
    Limits {
        first_check_after: Duration::from_secs(10),
        context_first_after: Duration::from_secs(10),
        rows_per_step: 2,
        ..Limits::default()
    }
}

/// A queued context of one host, with this many dimensions.
pub(crate) fn queued(dimensions: u128) -> Daemon {
    let daemon = empty();
    let mut batch = vec![stored_chart(1, CHILD)];
    batch.extend((0..dimensions).map(|id| stored_dimension(100 + id, 1)));
    batch.push(Write::ScheduleContextCleanup {
        host: CHILD,
        context: "disk.io".into(),
    });
    daemon.apply(&batch);
    daemon
}
