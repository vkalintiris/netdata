// SPDX-License-Identifier: GPL-3.0-or-later
//! From what the kernel counted for each process to charts for each application, cgroup and service.
//!
//! The rows of processes come and go, but a chart must only grow. So what each process added since the last time is added to the application
//! and to the cgroup it is in; what an ended process did stays there.

use std::sync::Arc;

use nd_plugin::{Cx, Env};
use rustc_hash::FxHashMap;

use crate::{
    Shared,
    config::Settings,
    owners::{Defs, PerApp, PerCgroup, add},
    process_rows::Rows,
    scopes::{apps::AppId, cgroups::Cgroup},
};
struct Process<const N: usize> {
    /// As in the kernel at the last reading.
    counts: [u64; N],
    app: Option<AppId>,
    cgroup: Option<Arc<Cgroup>>,
    /// Counted before its cgroup was known.
    without_cgroup: [u64; N],
}

impl<const N: usize> Default for Process<N> {
    fn default() -> Self {
        Self {
            counts: [0; N],
            app: None,
            cgroup: None,
            without_cgroup: [0; N],
        }
    }
}

pub struct PerProcess<const N: usize> {
    growth: Growth<N>,
    processes: FxHashMap<u32, Process<N>>,
    apps: Option<PerApp<N>>,
    cgroups: Option<PerCgroup<N>>,
}

/// What the rows tell about processes.
#[derive(Debug, Default)]
pub struct Changes {
    /// How many have a row for the first time.
    pub new: usize,
    /// They ended, and all that they did is counted: nobody needs their rows any more.
    pub gone: Vec<u32>,
}

/// How much was counted between two readings.
pub type Growth<const N: usize> = Box<dyn Fn(&[u64; N], &[u64; N]) -> [u64; N] + Send>;

impl<const N: usize> PerProcess<N> {
    pub fn new(
        env: &Env<Shared>,
        settings: &Settings,
        defs: &[&'static Defs<N>],
        growth: Growth<N>,
    ) -> Self {
        Self {
            growth,
            processes: FxHashMap::default(),
            apps: settings.apps.then(|| PerApp::new(env, defs)),
            cgroups: settings.cgroups.then(|| PerCgroup::new(env, defs)),
        }
    }

    /// Takes the rows of the kernel into the charts.
    pub fn update(&mut self, cx: &Cx<'_>, shared: &Shared, rows: &Rows<N>) -> Changes {
        let apps = &shared.apps;
        let running = apps.processes();
        let known = shared.cgroups.known();

        let mut changes = Changes::default();
        for (id, row) in rows {
            changes.new += usize::from(!self.processes.contains_key(id));
            let process = self.processes.entry(*id).or_default();
            if process.counts == row.counts {
                if !apps.is_running(*id) {
                    changes.gone.push(*id);
                }
                continue;
            }
            let growth = (self.growth)(&process.counts, &row.counts);
            process.counts = row.counts;
            if let Some(per_app) = &mut self.apps {
                let app = running.app_of(*id).or(process.app);
                let app = app.unwrap_or_else(|| apps.of_other(*id, name(&row.name)));
                process.app = Some(app);
                add(&mut per_app.owner(app, apps).total, &growth);
            }
            if let Some(per_cgroup) = &mut self.cgroups {
                add(&mut process.without_cgroup, &growth);
                if let Some(cgroup) = known.of(*id) {
                    process.cgroup = Some(cgroup.clone());
                }
                if let Some(cgroup) = &process.cgroup {
                    let growth = std::mem::replace(&mut process.without_cgroup, [0; N]);
                    add(&mut per_cgroup.owner(cgroup).total, &growth);
                }
            }
        }
        self.processes.retain(|id, _| rows.contains_key(id));
        for id in &changes.gone {
            self.processes.remove(id);
        }

        if let Some(per_app) = &mut self.apps {
            per_app.show(cx, apps, &running);
        }
        if let Some(per_cgroup) = &mut self.cgroups {
            per_cgroup.show(cx, &known);
        }
        changes
    }
}

/// The name of a process as the kernel keeps it, up to its zero.
fn name(bytes: &[u8; 16]) -> &[u8] {
    bytes.split(|byte| *byte == 0).next().unwrap_or_default()
}
