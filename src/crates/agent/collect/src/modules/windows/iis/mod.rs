// SPDX-License-Identifier: GPL-3.0-or-later
//! IIS: its web sites, application pools, worker processes and caches. The objects come with the role; without it
//! there is nothing, and a role that is installed later is found.

mod cache;
mod pools;
mod sites;
#[cfg(test)]
mod tests;
mod workers;

use indexmap::IndexMap;
use nd_collect_framework::perf::{Query, Reader, Row};

use super::{Absence, Collector, Env, ModuleDef, summed::Sum, windows_module};
use crate::{Charts, Cx, Device, Devices, Failure, Instance, Module, Scan, Table};
use pools::Pool;

pub(super) const MODULE: ModuleDef = windows_module::<Iis>("PerflibWebService");

/// The instance that Windows adds up by itself is not charted: the Cloud adds up.
fn without_total(rows: &[Row]) -> impl Iterator<Item = &Row> {
    rows.iter().filter(|row| !row.is_total())
}

/// The charts of one site or pool, which come and go with its instance.
fn charts_of<'a, S>(
    devices: &'a mut Scan<'_, String, Charts<S>>,
    table: &Table<S>,
    row: &Row,
    label: &str,
) -> &'a mut Charts<S> {
    let name = row.name();
    let new = || table.charts(Instance::new(name).sanitized().label(label, name));
    let charts = devices.visit(name, new);
    if row.is_new() {
        charts.restart_rates();
    }
    charts
}

struct Iis {
    query: Query,
    sites: Reader,
    pools: Reader,
    workers: Reader,
    cache: Reader,
    /// For how long each of the four objects is missing, in the order of the readers.
    absences: [Absence; 4],

    site_table: Table<Row>,
    pool_table: Table<Pool>,
    worker_table: Table<Sum>,

    site_charts: Devices<String, Charts<Row>>,
    pool_charts: Devices<String, Charts<Pool>>,
    /// By pool: what its workers are together.
    worker_charts: Devices<String, Workers>,
    cache_charts: Charts<Row>,
}

struct Workers {
    sum: Sum,
    charts: Charts<Sum>,
}

impl Device for Workers {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Collector for Iis {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let objects = [
            &sites::SITES,
            &pools::POOLS,
            &workers::WORKERS,
            &cache::CACHE,
        ];
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&objects),
            sites: Reader::new(&sites::SITES),
            pools: Reader::new(&pools::POOLS),
            workers: Reader::new(&workers::WORKERS),
            cache: Reader::new(&cache::CACHE),
            absences: Default::default(),
            site_table: env.table(&sites::SITE_CHARTS),
            pool_table: env.table(&pools::POOL_CHARTS),
            worker_table: env.table(&workers::WORKER_CHARTS),
            site_charts: Devices::default(),
            pool_charts: Devices::default(),
            worker_charts: Devices::default(),
            cache_charts: env.table(&cache::CACHE_CHARTS).charts(Instance::default()),
        }))
    }
}

impl Module for Iis {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;

        let [no_sites, no_pools, no_workers, no_cache] = &mut self.absences;

        if let Some(rows) = no_sites.rows(self.sites.read(&snapshot)?) {
            let table = &self.site_table;
            self.site_charts.scan(|found| {
                for row in without_total(rows) {
                    charts_of(found, table, row, "website").update(cx, row);
                }
                Ok::<_, Failure>(())
            })?;
        }

        let pools = no_pools.rows(self.pools.read(&snapshot)?);
        if let Some(rows) = pools {
            let table = &self.pool_table;
            self.pool_charts.scan(|found| {
                for row in without_total(rows) {
                    let pool = Pool {
                        row: row.clone(),
                        now: cx.tick.now,
                    };
                    charts_of(found, table, row, "app_pool").update(cx, &pool);
                }
                Ok::<_, Failure>(())
            })?;
        }

        if let Some(rows) = no_workers.rows(self.workers.read(&snapshot)?) {
            let is_pool = |name: &str| pools.into_iter().flatten().any(|row| row.name() == name);
            let mut of_pool: IndexMap<&str, Vec<&Row>> = IndexMap::new();
            for row in without_total(rows).filter(|row| row.nth() == 0) {
                if let Some(pool) = workers::pool_of(row.name(), is_pool, rows) {
                    of_pool.entry(pool).or_default().push(row);
                }
            }
            let table = &self.worker_table;
            self.worker_charts.scan(|found| {
                for (pool, processes) in &of_pool {
                    let new = || Workers {
                        sum: Sum::new(&workers::WORKERS),
                        charts: table.charts(Instance::new(*pool).sanitized().label("app", *pool)),
                    };
                    let workers = found.visit(*pool, new);
                    workers.sum.add(processes, false);
                    workers.charts.update(cx, &workers.sum);
                }
                Ok::<_, Failure>(())
            })?;
        }

        // the charts are of the server: its only row, or `_Total` among several
        match no_cache.rows(self.cache.read(&snapshot)?) {
            Some([]) => self.cache_charts.obsolete(),
            Some([only]) => self.cache_charts.update(cx, only),
            Some(rows) => {
                if let Some(total) = rows.iter().find(|row| row.is_total()) {
                    self.cache_charts.update(cx, total);
                }
            }
            None => {}
        }
        Ok(())
    }
}
