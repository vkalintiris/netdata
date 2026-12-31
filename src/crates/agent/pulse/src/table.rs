// SPDX-License-Identifier: GPL-3.0-or-later
//! The tables of `nd-collect` for the plugin `netdata`.

use std::{path::PathBuf, sync::Arc};

use nd_collect::{ChartDef, Env, Failure, MemoryOptions, ModuleDef, Setup, Start, Table, dim};

const fn origin(plugin: &'static str, module: &'static str) -> ModuleDef {
    ModuleDef {
        name: "netdata pulse",
        job: "pulse",
        plugin,
        module,
        master_switch: None,
        switch_section: "plugins",
        enabled: true,
        patience: 0,
        own_section: "pulse",
        thread: "PULSE",
        // never started: the daemon calls Pulse::collect
        start: Start::Module(|_| Err(Failure::Disable(String::new()))),
        on_end: None,
    }
}

/// The plugin is `netdata` with the module `pulse` or `stats`, or `registry`: one maker for each.
pub(crate) struct Tables {
    pulse: Env,
    stats: Env,
    registry: Env,
}

impl Tables {
    pub fn new() -> Self {
        // the tables have no switches, so no option is read
        let setup: Arc<Setup> = Setup::bare(MemoryOptions::new([]), PathBuf::new(), 1);
        Self {
            pulse: setup.env(&origin("netdata", "pulse")),
            stats: setup.env(&origin("netdata", "stats")),
            registry: setup.env(&origin("registry", "stats")),
        }
    }
    pub fn pulse<S>(&self, defs: &'static [ChartDef<S>]) -> Table<S> {
        self.pulse.table(defs)
    }
    pub fn stats<S>(&self, defs: &'static [ChartDef<S>]) -> Table<S> {
        self.stats.table(defs)
    }
    pub fn registry<S>(&self, defs: &'static [ChartDef<S>]) -> Table<S> {
        self.registry.table(defs)
    }
}

/// A chart of type `netdata`.
pub(crate) const fn netdata<S>(mut def: ChartDef<S>) -> ChartDef<S> {
    def.type_id = "netdata";
    def
}

/// A dimension of a number as it is.
pub(crate) const fn number<S>(
    id: &'static str,
    get: fn(&S) -> nd_collect::Value,
) -> nd_collect::Dim<S> {
    dim(id).absolute(get)
}

/// A dimension of a counter, shown per second.
pub(crate) const fn counter<S>(
    id: &'static str,
    get: fn(&S) -> nd_collect::Value,
) -> nd_collect::Dim<S> {
    dim(id).incremental(get)
}
