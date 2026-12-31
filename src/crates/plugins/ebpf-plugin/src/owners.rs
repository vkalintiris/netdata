// SPDX-License-Identifier: GPL-3.0-or-later
//! The applications, cgroups and services that have counters, and their charts.

use std::collections::BTreeMap;

use nd_plugin::{ChartDef, Charts, Cx, Env, Instance, Table};

use crate::{
    Shared,
    scopes::{
        apps::{AppId, Apps, Processes},
        cgroups::{Cgroup, Known},
    },
};

/// The charts of a module for each kind of owner. `[u64; N]` are the counters of its rows.
pub struct Defs<const N: usize> {
    /// `{}` in the ids is the application.
    pub app: &'static [ChartDef<[u64; N]>],
    /// `{}` is the type of the charts of the cgroup, as in the charts of the daemon.
    pub cgroup: &'static [ChartDef<[u64; N]>],
    pub service: &'static [ChartDef<[u64; N]>],
}

impl<const N: usize> Defs<N> {
    pub const NONE: Self = Self {
        app: &[],
        cgroup: &[],
        service: &[],
    };
}

/// The counters of one application, cgroup or service, and their charts.
pub struct Owner<const N: usize> {
    pub total: [u64; N],
    charts: Vec<Charts<[u64; N]>>,
}

impl<const N: usize> Owner<N> {
    fn new(tables: &[Table<[u64; N]>], instance: &Instance) -> Self {
        let charts = tables.iter().map(|table| table.charts(instance.clone()));
        Self {
            total: [0; N],
            charts: charts.collect(),
        }
    }

    fn show(&mut self, cx: &Cx<'_>) {
        for charts in &mut self.charts {
            charts.update(cx, &self.total);
        }
    }
}

pub fn add<const N: usize>(total: &mut [u64; N], growth: &[u64; N]) {
    for (total, growth) in total.iter_mut().zip(growth) {
        *total = total.wrapping_add(*growth);
    }
}

pub struct PerApp<const N: usize> {
    tables: Vec<Table<[u64; N]>>,
    owners: BTreeMap<AppId, Owner<N>>,
}

pub struct PerCgroup<const N: usize> {
    cgroups: Vec<Table<[u64; N]>>,
    services: Vec<Table<[u64; N]>>,
    /// By the name of the cgroup.
    owners: BTreeMap<Box<str>, Owner<N>>,
}

fn tables<const N: usize>(
    env: &Env<Shared>,
    defs: &[&'static Defs<N>],
    of: fn(&Defs<N>) -> &'static [ChartDef<[u64; N]>],
) -> Vec<Table<[u64; N]>> {
    defs.iter().map(|defs| env.table(of(defs))).collect()
}

impl<const N: usize> PerApp<N> {
    pub fn new(env: &Env<Shared>, defs: &[&'static Defs<N>]) -> Self {
        Self {
            tables: tables(env, defs, |defs| defs.app),
            owners: BTreeMap::new(),
        }
    }

    pub fn owner(&mut self, app: AppId, apps: &Apps) -> &mut Owner<N> {
        self.owners.entry(app).or_insert_with(|| {
            let app = apps.all.get(app);
            let (id, name) = app.map_or(("", ""), |app| (&*app.id, &*app.name));
            Owner::new(&self.tables, &Instance::new(id).label("app_group", name))
        })
    }

    /// For counters of one interval.
    pub fn begin_again(&mut self) {
        self.owners
            .values_mut()
            .for_each(|owner| owner.total = [0; N]);
    }

    /// Applications that did nothing yet have charts too.
    pub fn show(&mut self, cx: &Cx<'_>, apps: &Apps, running: &Processes) {
        for app in running.apps() {
            self.owner(app, apps);
        }
        self.owners.values_mut().for_each(|owner| owner.show(cx));
    }
}

impl<const N: usize> PerCgroup<N> {
    pub fn new(env: &Env<Shared>, defs: &[&'static Defs<N>]) -> Self {
        Self {
            cgroups: tables(env, defs, |defs| defs.cgroup),
            services: tables(env, defs, |defs| defs.service),
            owners: BTreeMap::new(),
        }
    }

    pub fn owner(&mut self, cgroup: &Cgroup) -> &mut Owner<N> {
        let owner = self.owners.entry(cgroup.name.clone());
        owner.or_insert_with(|| {
            let instance = Instance::default().type_id(&*cgroup.name);
            if cgroup.is_service {
                Owner::new(
                    &self.services,
                    &instance.label("service_name", cgroup.label()),
                )
            } else {
                Owner::new(
                    &self.cgroups,
                    &instance.label("cgroup_name", cgroup.label()),
                )
            }
        })
    }

    /// For counters of one interval.
    pub fn begin_again(&mut self) {
        self.owners
            .values_mut()
            .for_each(|owner| owner.total = [0; N]);
    }

    /// Those that the daemon does not know any more lose their charts.
    pub fn show(&mut self, cx: &Cx<'_>, known: &Known) {
        for cgroup in &known.all {
            self.owner(cgroup).show(cx);
        }
        self.owners.retain(|name, owner| {
            let is_known = known.all.iter().any(|cgroup| cgroup.name == *name);
            if !is_known {
                owner.charts.iter_mut().for_each(Charts::obsolete);
            }
            is_known
        });
    }
}
