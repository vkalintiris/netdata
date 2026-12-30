// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases: dbengine, SQLite and the registry.

use std::collections::HashMap;

use nd_base::{DbMode, Seconds};
use nd_collect::{ChartDef, Cx, Every, Instance, Table, dim};
use nd_model::Hosts;
use nd_storage::TierStatistics;

use crate::{
    Dbengine, Figures,
    table::{Tables, counter, netdata, number},
};

/// Retention moves slowly, and asking for it looks at all files.
const RETENTION_EVERY: u32 = 10;

pub(crate) struct Retention {
    pub space: u64,
    pub time: u64,
}

impl Retention {
    /// The shares of the space and of the time that a tier may use.
    pub fn of(tier: &TierStatistics, now: Seconds) -> Self {
        let room = match tier.disk_max {
            0 => tier.disk_free.saturating_add(tier.disk_used),
            max => max,
        };
        let space = (u128::from(tier.disk_used) * 100)
            .checked_div(u128::from(room))
            .unwrap_or(0);
        let kept = tier
            .first_time
            .filter(|first| *first > 0)
            .map_or(0, |first| now.saturating_sub(first));
        let time = tier
            .max_retention
            .filter(|max| *max > 0)
            .map_or(0, |max| (kept.saturating_mul(100) / max).clamp(0, 100));
        Self {
            space: u64::try_from(space).unwrap_or(u64::MAX),
            time: u64::try_from(time).unwrap_or(0),
        }
    }
}

pub(crate) static RETENTION: [ChartDef<Retention>; 1] = [netdata(ChartDef {
    id: "dbengine_retention_tier{}",
    context: "netdata.dbengine_tier_retention",
    family: "dbengine retention",
    title: "dbengine space and time retention",
    units: "%",
    priority: 134900,
    min_every: RETENTION_EVERY,
    dims: &[
        number("space", |r: &Retention| r.space.into()),
        number("time", |r: &Retention| r.time.into()),
    ],
    ..ChartDef::LINE
})];

fn total(d: &Dbengine, of: fn(&nd_dbengine::engine::IoStatistics) -> u64) -> u64 {
    d.engine.tiers.iter().map(of).sum()
}

static ERRORS: [ChartDef<Dbengine>; 2] = [
    netdata(ChartDef {
        id: "dbengine_global_errors",
        family: "dbengine io",
        title: "Netdata DB engine errors",
        units: "errors/s",
        priority: 135404,
        dims: &[
            counter("io_errors", |d: &Dbengine| {
                total(d, |t| t.write_errors + t.read_errors).into()
            }),
            counter("fs_errors", |d: &Dbengine| {
                total(d, |t| t.open_errors).into()
            }),
        ],
        ..ChartDef::LINE
    }),
    // C has no such chart: there collection never waits for the disk
    netdata(ChartDef {
        id: "dbengine_collection_waits",
        family: "dbengine io",
        title: "Netdata DB engine samples that waited for a slow disk",
        units: "samples/s",
        priority: 135405,
        dims: &[counter("waited", |d: &Dbengine| {
            total(d, |t| t.collection_waits).into()
        })],
        ..ChartDef::LINE
    }),
];

static ENGINE: [ChartDef<Dbengine>; 4] = [
    netdata(ChartDef {
        id: "dbengine_compression_ratio",
        family: "dbengine io",
        title: "Netdata DB engine data extents' compression savings ratio",
        units: "percentage",
        priority: 135400,
        // negative when compression made the data larger
        dims: &[dim("savings").scale(1, 1000).absolute(|d: &Dbengine| {
            let before = i128::from(total(d, |t| t.bytes_before_compression));
            let after = i128::from(total(d, |t| t.bytes_after_compression));
            let savings = ((before - after) * 100_000).checked_div(before);
            i64::try_from(savings.unwrap_or(0)).unwrap_or(0).into()
        })],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "dbengine_io_throughput",
        family: "dbengine io",
        title: "Netdata DB engine I/O throughput",
        units: "MiB/s",
        priority: 135402,
        dims: &[
            dim("reads")
                .scale(1, 1024 * 1024)
                .incremental(|d: &Dbengine| total(d, |t| t.bytes_read).into()),
            dim("writes")
                .scale(-1, 1024 * 1024)
                .incremental(|d: &Dbengine| total(d, |t| t.bytes_written).into()),
        ],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "dbengine_memory",
        family: "dbengine memory",
        title: "Netdata DB engine memory",
        units: "bytes",
        priority: 135410,
        dims: &[
            number("collected pages", |d: &Dbengine| d.engine.hot_bytes.into()),
            number("unwritten pages", |d: &Dbengine| {
                d.engine.dirty_bytes.into()
            }),
            number("extent cache", |d: &Dbengine| d.engine.cache.bytes.into()),
        ],
        ..ChartDef::STACKED
    }),
    netdata(ChartDef {
        id: "dbengine_extent_cache",
        family: "dbengine memory",
        title: "Netdata DB engine extent cache",
        units: "operations/s",
        priority: 135411,
        dims: &[
            counter("hits", |d: &Dbengine| d.engine.cache.hits.into()),
            counter("misses", |d: &Dbengine| d.engine.cache.misses.into()),
            counter("evictions", |d: &Dbengine| d.engine.cache.evicted.into()),
        ],
        ..ChartDef::LINE
    }),
];

type Sqlite = nd_sqlite::CountersSnapshot;

static SQLITE: [ChartDef<Sqlite>; 3] = [
    netdata(ChartDef {
        id: "sqlite3_queries",
        family: "sqlite3",
        title: "Netdata SQLite3 Queries",
        units: "queries/s",
        priority: 131100,
        when: Some(|s: &Sqlite| s.queries != 0),
        dims: &[counter("queries", |s: &Sqlite| s.queries.into())],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "sqlite3_queries_by_status",
        family: "sqlite3",
        title: "Netdata SQLite3 Queries by status",
        units: "queries/s",
        priority: 131101,
        when: Some(|s: &Sqlite| s.ok != 0 || s.failed != 0),
        dims: &[
            counter("ok", |s: &Sqlite| s.ok.into()),
            dim("failed")
                .scale(-1, 1)
                .incremental(|s: &Sqlite| s.failed.into()),
            dim("busy")
                .scale(-1, 1)
                .incremental(|s: &Sqlite| s.failed_busy.into()),
            dim("locked")
                .scale(-1, 1)
                .incremental(|s: &Sqlite| s.failed_locked.into()),
        ],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "sqlite3_rows",
        family: "sqlite3",
        title: "Netdata SQLite3 Rows",
        units: "rows/s",
        priority: 131102,
        when: Some(|s: &Sqlite| s.rows != 0),
        dims: &[counter("ok", |s: &Sqlite| s.rows.into())],
        ..ChartDef::LINE
    }),
];

type Registry = nd_registry::Statistics;

static REGISTRY: [ChartDef<Registry>; 2] = [
    netdata(ChartDef {
        id: "registry_sessions",
        family: "registry",
        title: "Netdata Registry Sessions",
        units: "sessions",
        priority: 131000,
        dims: &[number("sessions", |r: &Registry| r.sessions.into())],
        ..ChartDef::LINE
    }),
    netdata(ChartDef {
        id: "registry_entries",
        family: "registry",
        title: "Netdata Registry Entries",
        units: "entries",
        priority: 131100,
        dims: &[
            number("persons", |r: &Registry| r.persons.into()),
            number("machines", |r: &Registry| r.machines.into()),
            number("persons_urls", |r: &Registry| r.persons_urls.into()),
            number("machines_urls", |r: &Registry| r.machines_urls.into()),
        ],
        ..ChartDef::LINE
    }),
];

pub(crate) struct Charts {
    retention: Table<Retention>,
    tiers: HashMap<usize, nd_collect::Charts<Retention>>,
    retention_due: Every,
    errors: nd_collect::Charts<Dbengine>,
    engine: nd_collect::Charts<Dbengine>,
    sqlite: nd_collect::Charts<Sqlite>,
    registry: nd_collect::Charts<Registry>,
}

impl Charts {
    pub fn new(tables: &Tables) -> Self {
        let once = Instance::default;
        Self {
            // C names another module for this one
            retention: tables.stats(&RETENTION),
            tiers: HashMap::new(),
            retention_due: Every::new(RETENTION_EVERY),
            errors: tables.pulse(&ERRORS).charts(once()),
            engine: tables.pulse(&ENGINE).charts(once()),
            sqlite: tables.pulse(&SQLITE).charts(once()),
            registry: tables.registry(&REGISTRY).charts(once()),
        }
    }

    pub fn collect(&mut self, cx: &Cx<'_>, hosts: &Hosts, figures: &Figures, extended: bool) {
        if self.retention_due.due(&cx.tick)
            && let Some(localhost) = hosts.localhost()
        {
            let now = Seconds::try_from(cx.tick.now / 1_000_000).unwrap_or(Seconds::MAX);
            for (number, tier) in localhost.tiers.iter().enumerate() {
                if tier.engine.mode() != DbMode::DbEngine {
                    continue;
                }
                let table = &self.retention;
                let sample = Retention::of(&tier.engine.statistics(), now);
                self.tiers
                    .entry(number)
                    .or_insert_with(|| {
                        let tier = number.to_string();
                        table.charts(Instance::new(tier.as_str()).label("tier", tier.as_str()))
                    })
                    .update(cx, &sample);
            }
        }
        if let Some(dbengine) = &figures.dbengine {
            self.errors.update(cx, dbengine);
            if extended {
                self.engine.update(cx, dbengine);
            }
        }
        if extended && let Some(sqlite) = &figures.sqlite {
            self.sqlite.update(cx, sqlite);
        }
        if let Some(registry) = &figures.registry {
            self.registry.update(cx, registry);
        }
    }
}
