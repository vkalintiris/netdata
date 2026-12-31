// SPDX-License-Identifier: GPL-3.0-or-later
//! The caches of the kernel, one dimension each.
//!
//! ```text
//! slabinfo - version: 2.1
//! # name  <active_objs> <num_objs> <objsize> <objperslab> <pagesperslab> : tunables ... : slabdata <active_slabs> <num_slabs> <sharedavail>
//! dentry     227361 235158 192 42 2 : tunables 0 0 0 : slabdata 5599 5599 0
//! ```
//!
//! A kernel built to debug its caches adds statistics at the end of each line.

use nd_plugin::{
    ChartDef, Cx, DynChart, DynDim, Env, Failure, Instance, KeptFile, Module, ModuleDef,
    Separators, Start, dyn_dim, number, page_size,
};

pub const MODULE: ModuleDef = ModuleDef {
    module: "",
    ..ModuleDef::new("slabinfo.plugin", "slabinfo", Start::Module(start))
};

const CHART: ChartDef<()> = ChartDef {
    type_id: "mem",
    family: "slab",
    ..ChartDef::LINE
};

static MEMORY: ChartDef<()> = ChartDef {
    id: "slabmemory",
    title: "Memory Usage",
    units: "B",
    priority: 3000,
    ..CHART
};

static FILLING: ChartDef<()> = ChartDef {
    id: "slabfilling",
    title: "Object Filling",
    units: "%",
    priority: 3001,
    ..CHART
};

static WASTE: ChartDef<()> = ChartDef {
    id: "slabwaste",
    title: "Memory waste",
    units: "B",
    priority: 3002,
    ..CHART
};

/// The columns of a line up to the statistics.
const COLUMNS: usize = 14;

/// `N` is the name: a part of the line that was read, or a text of its own in the list that is kept.
#[derive(Default)]
struct Slab<N> {
    name: N,
    /// Bytes of its pages.
    memory: u64,
    /// The part of its objects that is in use, in percent.
    filling: u64,
    /// Bytes of its pages that hold no object in use.
    waste: u64,
}

impl<'a> Slab<&'a str> {
    /// None for the two lines of the head, and for a line that is not complete.
    fn parse(line: &'a str, separators: &Separators, page_size: u64) -> Option<Self> {
        let words: [&str; COLUMNS] = separators.first(line)?;
        let [name, active, objects, object_size, _, slab_pages, ..] = words;
        let [.., "slabdata", _, slabs, _] = words else {
            return None;
        };
        let (active, objects) = (number(active), number(objects));
        let memory = number(slabs)
            .saturating_mul(number(slab_pages))
            .saturating_mul(page_size);
        Some(Self {
            name,
            memory,
            filling: active.saturating_mul(100).checked_div(objects).unwrap_or(0),
            // the kernel counts objects and slabs at different moments
            waste: memory.saturating_sub(active.saturating_mul(number(object_size))),
        })
    }
}

impl Slab<String> {
    fn dimension(&self, value: u64) -> DynDim<'_> {
        dyn_dim(&self.name).absolute(value)
    }

    /// Takes over another reading, in the room that the name has already.
    fn set(&mut self, read: &Slab<&str>) {
        self.name.clear();
        self.name.push_str(read.name);
        (self.memory, self.filling, self.waste) = (read.memory, read.filling, read.waste);
    }
}

struct Slabs {
    file: KeptFile,
    separators: Separators,
    page_size: u64,
    /// Those of the last reading. Kept for its memory: some allocators give it back to the kernel each time.
    slabs: Vec<Slab<String>>,
    memory: DynChart,
    filling: DynChart,
    waste: DynChart,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let chart = |def| env.dynamic(def).chart(Instance::default());
    Ok(Box::new(Slabs {
        file: KeptFile::open(env.host_path("/proc/slabinfo")).map_err(Failure::disable)?,
        separators: Separators::new(":"),
        page_size: page_size(),
        slabs: Vec::new(),
        memory: chart(&MEMORY),
        filling: chart(&FILLING),
        waste: chart(&WASTE),
    }))
}

impl Module for Slabs {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?;
        let lines = text.lines();
        let read = lines.filter_map(|line| Slab::parse(line, &self.separators, self.page_size));
        let mut count = 0;
        for slab in read {
            if count == self.slabs.len() {
                self.slabs.push(Slab::default());
            }
            if let Some(kept) = self.slabs.get_mut(count) {
                kept.set(&slab);
            }
            count += 1;
        }
        self.slabs.truncate(count);
        let slabs = || self.slabs.iter();
        self.memory
            .update(cx, slabs().map(|slab| slab.dimension(slab.memory)));
        self.filling
            .update(cx, slabs().map(|slab| slab.dimension(slab.filling)));
        self.waste
            .update(cx, slabs().map(|slab| slab.dimension(slab.waste)));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
