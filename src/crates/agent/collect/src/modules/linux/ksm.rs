// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/kernel/mm/ksm`: the pages that the kernel merged because they are the same.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Value, dim, number, sys,
};

pub(super) const MODULE: ModuleDef = proc_module("/sys/kernel/mm/ksm", "ksm", Start::Module(start));

/// In bytes.
struct Ksm {
    shared: u64,
    sharing: u64,
    unshared: u64,
    volatile: u64,
}

impl Ksm {
    fn offered(&self) -> u64 {
        [self.shared, self.sharing, self.unshared, self.volatile]
            .into_iter()
            .fold(0, u64::wrapping_add)
    }
}

const MIB: i32 = 1024 * 1024;

static CHARTS: [ChartDef<Ksm>; 3] = [
    ChartDef {
        type_id: "mem",
        id: "ksm",
        family: "ksm",
        title: "Kernel Same Page Merging",
        units: "MiB",
        priority: 1300,
        dims: &[
            dim("shared")
                .scale(1, MIB)
                .absolute(|k: &Ksm| k.shared.into()),
            dim("unshared")
                .scale(-1, MIB)
                .absolute(|k: &Ksm| k.unshared.into()),
            dim("sharing")
                .scale(1, MIB)
                .absolute(|k: &Ksm| k.sharing.into()),
            dim("volatile")
                .scale(-1, MIB)
                .absolute(|k: &Ksm| k.volatile.into()),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "ksm_savings",
        family: "ksm",
        title: "Kernel Same Page Merging Savings",
        units: "MiB",
        priority: 1301,
        dims: &[
            dim("savings")
                .scale(-1, MIB)
                .absolute(|k: &Ksm| k.sharing.into()),
            dim("offered")
                .scale(1, MIB)
                .absolute(|k: &Ksm| k.offered().into()),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "mem",
        id: "ksm_ratios",
        family: "ksm",
        title: "Kernel Same Page Merging Effectiveness",
        units: "percentage",
        priority: 1302,
        dims: &[dim("savings").scale(1, 10000).absolute(|k: &Ksm| {
            let ratio = k.sharing.saturating_mul(1_000_000).checked_div(k.offered());
            Value::or_gap(ratio)
        })],
        ..ChartDef::LINE
    },
];

struct Collector {
    /// shared, sharing, unshared, volatile
    files: [KeptFile; 4],
    page_size: u64,
    charts: Charts<Ksm>,
}

/// The names of the options are the paths.
fn open(env: &Env, path: &str) -> Result<KeptFile, Failure> {
    Ok(KeptFile::open(env.path(path, path))?)
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Collector {
        files: [
            open(env, "/sys/kernel/mm/ksm/pages_shared")?,
            open(env, "/sys/kernel/mm/ksm/pages_sharing")?,
            open(env, "/sys/kernel/mm/ksm/pages_unshared")?,
            open(env, "/sys/kernel/mm/ksm/pages_volatile")?,
        ],
        page_size: sys::page_size(),
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut pages = [0; 4];
        for (file, pages) in self.files.iter_mut().zip(&mut pages) {
            let [count] = Separators::SPACE.first(file.read()?).unwrap_or_default();
            *pages = number(count).wrapping_mul(self.page_size);
        }
        let [shared, sharing, unshared, volatile] = pages;
        let ksm = Ksm {
            shared,
            sharing,
            unshared,
            volatile,
        };
        // nothing was offered: KSM does not run
        if ksm.offered() > 0 {
            self.charts.update(cx, &ksm);
        }
        Ok(())
    }
}
