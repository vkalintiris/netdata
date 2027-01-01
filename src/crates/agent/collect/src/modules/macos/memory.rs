// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory and swap.

use std::io;

use nd_collect_framework::page_size;
use nd_sys::macos::statistics::{Pages, SwapUsage, pages, swap_usage};

use super::{mach_module, sampled, sysctl_module};
use crate::{
    ChartDef, Dim, Env, Factor, Failure, Module, ModuleDef, Start, Switch, Value,
    common::SWAP as COMMON_SWAP, common::Swap, dim,
};

pub(super) const SWAP: ModuleDef = sysctl_module(Start::Module(start_swap));
/// The three charts of one question to Mach.
pub(super) const PAGES: ModuleDef = mach_module(Start::Module(start_pages));

const KIB: i32 = 1024;
const MIB: i32 = 1024 * 1024;

/// Here the chart is also there without any swap file, and stands higher than that of other systems.
static SWAP_CHARTS: [ChartDef<Swap>; 1] = [ChartDef {
    priority: 201,
    switch: Switch::YesNo("system swap", true),
    ..COMMON_SWAP[0]
}];

fn swap(usage: SwapUsage) -> Swap {
    Swap {
        free: usage.free,
        used: usage.used,
    }
}

fn start_swap(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &SWAP_CHARTS, || swap_usage().map(swap))
}

#[derive(Clone, Copy)]
struct Memory {
    page_size: i32,
    pages: Pages,
}

impl Memory {
    fn now() -> io::Result<Self> {
        Ok(Self {
            page_size: i32::try_from(page_size()).unwrap_or(16384),
            pages: pages()?,
        })
    }
}

/// A dimension that counts pages, in MiB.
const fn memory(id: &'static str, get: fn(&Memory) -> Value) -> Dim<Memory> {
    let dim = dim(id).scale(1, MIB).absolute(get);
    Dim {
        multiplier: Factor::Of(|m: &Memory| m.page_size),
        ..dim
    }
}

static CHARTS: [ChartDef<Memory>; 3] = [
    ChartDef {
        type_id: "system",
        id: "ram",
        family: "ram",
        title: "System RAM",
        units: "MiB",
        priority: 200,
        switch: Switch::YesNo("system ram", true),
        dims: &[
            memory("active", |m| m.pages.active.into()),
            memory("wired", |m| m.pages.wired.into()),
            memory("throttled", |m| m.pages.throttled.into()),
            memory("compressor", |m| m.pages.compressor.into()),
            memory("inactive", |m| m.pages.inactive.into()),
            memory("purgeable", |m| m.pages.purgeable.into()),
            memory("speculative", |m| m.pages.speculative.into()),
            memory("free", |m| {
                m.pages.free.saturating_sub(m.pages.speculative).into()
            }),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "swapio",
        family: "swap",
        title: "Swap I/O",
        units: "KiB/s",
        priority: 250,
        switch: Switch::YesNo("swap i/o", true),
        dims: &[
            Dim {
                multiplier: Factor::Of(|m: &Memory| m.page_size),
                ..dim("in")
                    .scale(1, KIB)
                    .incremental(|m: &Memory| m.pages.swapins.into())
            },
            Dim {
                multiplier: Factor::Of(|m: &Memory| -m.page_size),
                ..dim("out")
                    .scale(1, KIB)
                    .incremental(|m: &Memory| m.pages.swapouts.into())
            },
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "mem",
        id: "pgfaults",
        family: "system",
        title: "Memory Page Faults",
        units: "faults/s",
        priority: 1050,
        switch: Switch::YesNo("memory page faults", true),
        dims: &[
            dim("memory").incremental(|m: &Memory| m.pages.faults.into()),
            dim("cow").incremental(|m: &Memory| m.pages.copy_on_write.into()),
            dim("pagein").incremental(|m: &Memory| m.pages.pageins.into()),
            dim("pageout").incremental(|m: &Memory| m.pages.pageouts.into()),
            dim("compress").incremental(|m: &Memory| m.pages.compressions.into()),
            dim("decompress").incremental(|m: &Memory| m.pages.decompressions.into()),
            dim("zero_fill").incremental(|m: &Memory| m.pages.zero_filled.into()),
            dim("reactivate").incremental(|m: &Memory| m.pages.reactivations.into()),
            dim("purge").incremental(|m: &Memory| m.pages.purges.into()),
        ],
        ..ChartDef::LINE
    },
];

fn start_pages(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &CHARTS, Memory::now)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::Rig;

    fn fake() -> io::Result<Memory> {
        Ok(Memory {
            page_size: 16384,
            pages: Pages {
                free: 640,
                speculative: 128,
                swapins: 3,
                ..Pages::default()
            },
        })
    }

    #[test]
    fn free_memory_is_without_the_speculative_pages_and_each_chart_has_its_option() {
        let off = [("plugin:macos:mach_smi", "memory page faults", "no")];
        let start = |env: &Env| sampled(env, &CHARTS, fake);
        let mut rig = Rig::start_with(&PAGES, Path::new(""), off, start).unwrap();
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        assert!(!charts.contains_key("mem.pgfaults"));
        let ram = &charts["system.ram"];
        assert_eq!(ram.value("free"), Some(512));
        let free = ram.dimension("free").unwrap();
        assert_eq!((free.multiplier, free.divisor), (16384, MIB));
        let out = charts["mem.swapio"].dimension("out").unwrap();
        assert_eq!((out.multiplier, out.divisor), (-16384, KIB));
    }

    #[test]
    fn swap_without_a_file_has_its_chart() {
        let start = |env: &Env| sampled(env, &SWAP_CHARTS, || Ok(swap(SwapUsage::default())));
        let mut rig = Rig::start_with(&SWAP, Path::new(""), [], start).unwrap();
        rig.collect().unwrap();
        assert_eq!(rig.recorder.charts()["mem.swap"].value("used"), Some(0));
    }
}
