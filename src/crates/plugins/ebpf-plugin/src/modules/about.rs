// SPDX-License-Identifier: GPL-3.0-or-later
//! What the plugin tells about itself. It starts after all others of their thread, so it also knows whether any of them works.

use nd_plugin::{
    ChartDef, Charts, Cx, DynChart, Ending, Env, Failure, Instance, Module, ModuleDef, Number,
    Start, dim, dyn_dim,
};

use super::MODULES;
use crate::{Active, Shared};

pub const MODULE: ModuleDef<Shared> = ModuleDef::new("ebpf.plugin", "main", Start::Module(start));

const EVERY: u32 = 10;

/// One dimension for each module.
const FOR_MODULES: ChartDef<()> = ChartDef {
    type_id: "netdata",
    family: "ebpf",
    ..ChartDef::LINE
};

static RUNNING: ChartDef<()> = ChartDef {
    id: "ebpf_threads",
    title: "Threads running.",
    units: "boolean",
    priority: 140_000,
    ..FOR_MODULES
};

static INSERTED: ChartDef<()> = ChartDef {
    id: "ebpf_hash_tables_insert_pid_elements",
    title: "Elements inserted into PID table",
    units: "rows",
    priority: 140_009,
    ..FOR_MODULES
};

static REMOVED: ChartDef<()> = ChartDef {
    id: "ebpf_hash_tables_remove_pid_elements",
    title: "Elements removed from PID table",
    units: "rows",
    priority: 140_010,
    ..FOR_MODULES
};

/// Of all modules.
#[derive(Clone, Copy, Debug, Default)]
struct Sums {
    /// Processes that run.
    running: u64,
    /// Rows for processes.
    rows: u64,
    legacy: u64,
    core: u64,
    memory: u64,
    maps: u64,
    /// Files by whether the kernel keeps their counters for each processor.
    per_processor: u64,
    one_for_all: u64,
}

const CHART: ChartDef<Sums> = ChartDef {
    type_id: "netdata",
    family: "ebpf",
    ..ChartDef::LINE
};

static SUMS: [ChartDef<Sums>; 5] = [
    ChartDef {
        id: "monitoring_pid",
        context: "netdata.ebpf_pids",
        title: "Total number of monitored PIDs",
        units: "pids",
        priority: 140_001,
        dims: &[
            dim("user").absolute(|s| s.running.into()),
            dim("kernel").absolute(|s| s.rows.into()),
        ],
        ..CHART
    },
    ChartDef {
        id: "ebpf_load_methods",
        title: "Load info.",
        units: "methods",
        priority: 140_004,
        dims: &[
            dim("legacy").absolute(|s| s.legacy.into()),
            dim("co-re").absolute(|s| s.core.into()),
        ],
        ..CHART
    },
    ChartDef {
        id: "ebpf_kernel_memory",
        title: "Memory allocated for hash tables.",
        units: "bytes",
        priority: 140_005,
        dims: &[dim("memory_locked").absolute(|s| s.memory.into())],
        ..CHART
    },
    ChartDef {
        id: "ebpf_hash_tables_count",
        title: "Number of hash tables loaded.",
        units: "hash tables",
        priority: 140_006,
        dims: &[dim("hash_table").absolute(|s| s.maps.into())],
        ..CHART
    },
    ChartDef {
        id: "ebpf_hash_tables_per_core",
        title: "How threads are loading hash/array tables.",
        units: "threads",
        priority: 140_007,
        dims: &[
            dim("per_core").absolute(|s| s.per_processor.into()),
            dim("unique").absolute(|s| s.one_for_all.into()),
        ],
        ..CHART
    },
];

struct About {
    env: Env<Shared>,
    /// None when the user does not want charts about Netdata.
    charts: Option<AboutCharts>,
}

struct AboutCharts {
    sums: Charts<Sums>,
    running: DynChart,
    inserted: DynChart,
    removed: DynChart,
}

fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let shared = env.shared();
    shared.programs.forget_types();
    if !shared.modules.iter().any(|module| module.is_open()) {
        return Err(Failure::End(Ending::disable(
            "the kernel took no program of any module",
        )));
    }
    let of_modules = |def| env.dynamic(def).chart(Instance::default());
    let charts = shared.internals_monitoring.then(|| AboutCharts {
        sums: env.table(&SUMS).charts(Instance::default()),
        running: of_modules(&RUNNING),
        inserted: of_modules(&INSERTED),
        removed: of_modules(&REMOVED),
    });
    Ok(Box::new(About {
        env: env.clone(),
        charts,
    }))
}

impl Module for About {
    fn every(&self) -> u32 {
        EVERY
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Some(charts) = &mut self.charts else {
            return Ok(());
        };
        let shared = self.env.shared();
        charts.sums.update(cx, &Sums::of(shared));

        let active = |name| shared.modules.iter().find(|module| module.name == name);
        let running = MODULES.iter().map(|module| {
            let is_open = active(module.name).is_some_and(Active::is_open);
            dyn_dim(module.name).absolute(is_open)
        });
        charts.running.update(cx, running);

        let rows = |number: fn(&Active) -> &Number| {
            let with_rows = MODULES.iter().filter(|module| module.has_rows);
            with_rows.map(move |module| {
                let number = active(module.name).map_or(0, |module| number(module).get());
                dyn_dim(module.name).incremental(number)
            })
        };
        charts.inserted.update(cx, rows(|module| &module.inserted));
        charts.removed.update(cx, rows(|module| &module.removed));
        Ok(())
    }
}

impl Sums {
    fn of(shared: &Shared) -> Self {
        let mut sums = Self {
            running: shared.apps.processes().count() as u64,
            ..Self::default()
        };
        for module in &shared.modules {
            sums.rows += module.rows.get();
            for opened in module.opened().iter() {
                sums.memory += opened.memory;
                sums.maps += opened.maps;
                sums.core += u64::from(opened.is_core);
                sums.legacy += u64::from(!opened.is_core);
                sums.per_processor += u64::from(opened.per_processor);
                sums.one_for_all += u64::from(!opened.per_processor);
            }
        }
        sums
    }
}
