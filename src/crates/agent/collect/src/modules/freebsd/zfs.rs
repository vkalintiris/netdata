// SPDX-License-Identifier: GPL-3.0-or-later
//! The cache of ZFS, and what it trims.

use std::ffi::CString;

use nd_sys::freebsd::sysctl;

use super::{super::common::zfs, freebsd_module};
use crate::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, ModuleDef, Start, dim};

pub(super) const ARC: ModuleDef = ModuleDef {
    module: "zfs",
    ..freebsd_module(
        "kstat.zfs.misc.arcstats",
        "arcstats",
        Start::Module(start_arc),
    )
};
pub(super) const TRIM: ModuleDef = ModuleDef {
    module: "zfs",
    ..freebsd_module("kstat.zfs.misc.zio_trim", "trim", Start::Module(start_trim))
};

struct Cache {
    /// The name of the value of each counter.
    names: Vec<CString>,
    stats: zfs::Arcstats,
    /// Nothing is shown until the cache was read from, which needs a pool.
    had_pool: bool,
    charts: Charts<zfs::Arcstats>,
}

fn start_arc(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let name = |(key, _): &(&str, _)| CString::new(format!("kstat.zfs.misc.arcstats.{key}"));
    let names = zfs::KEYS.iter().map(name).collect::<Result<_, _>>();
    let stats = zfs::Arcstats {
        throttled_only: true,
        ..zfs::Arcstats::default()
    };
    Ok(Box::new(Cache {
        names: names.map_err(Failure::disable)?,
        stats,
        had_pool: false,
        charts: env.table(&zfs::CHARTS).charts(Instance::default()),
    }))
}

impl Module for Cache {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut found = 0;
        for ((_, set), name) in zfs::KEYS.iter().zip(&self.names) {
            if let Some(value) = sysctl::number(name) {
                set(&mut self.stats, value);
                found += 1;
            }
        }
        // ZFS may be loaded later
        if found == 0 {
            return Ok(());
        }
        self.stats.l2 = self.stats.l2_size > 0;
        self.had_pool |= self.stats.hits > 0 || self.stats.misses > 0;
        if self.had_pool {
            self.charts.update(cx, &self.stats);
        }
        Ok(())
    }
}

/// Requests to discard blocks that are free.
struct Trimmed {
    bytes: u64,
    success: u64,
    failed: u64,
    unsupported: u64,
}

static TRIM_CHARTS: [ChartDef<Trimmed>; 2] = [
    ChartDef {
        type_id: "zfs",
        id: "trim_bytes",
        family: "trim",
        title: "Successfully TRIMmed bytes",
        units: "bytes",
        priority: 2320,
        dims: &[dim("TRIMmed").incremental(|t: &Trimmed| t.bytes.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "zfs",
        id: "trim_requests",
        family: "trim",
        title: "TRIM requests",
        units: "requests",
        priority: 2321,
        dims: &[
            dim("successful").incremental(|t: &Trimmed| t.success.into()),
            dim("failed").incremental(|t: &Trimmed| t.failed.into()),
            dim("unsupported").incremental(|t: &Trimmed| t.unsupported.into()),
        ],
        ..ChartDef::STACKED
    },
];

/// Only the ZFS of FreeBSD before release 13 had these values.
fn trimmed() -> Option<Trimmed> {
    Some(Trimmed {
        bytes: sysctl::number(c"kstat.zfs.misc.zio_trim.bytes")?,
        success: sysctl::number(c"kstat.zfs.misc.zio_trim.success")?,
        failed: sysctl::number(c"kstat.zfs.misc.zio_trim.failed")?,
        unsupported: sysctl::number(c"kstat.zfs.misc.zio_trim.unsupported")?,
    })
}

struct Trim(Charts<Trimmed>);

fn start_trim(env: &Env) -> Result<Box<dyn Module>, Failure> {
    if trimmed().is_none() {
        return Err(Failure::disable("no kstat.zfs.misc.zio_trim"));
    }
    Ok(Box::new(Trim(
        env.table(&TRIM_CHARTS).charts(Instance::default()),
    )))
}

impl Module for Trim {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if let Some(trimmed) = trimmed() {
            self.0.update(cx, &trimmed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rig;

    #[test]
    fn the_cache_of_this_system_has_charts() {
        let mut rig = Rig::start(&ARC, std::path::Path::new(""), []).unwrap();
        rig.collect().unwrap();
        let size = rig.recorder.chart("zfs.arc_size").unwrap();
        assert_eq!(
            (size.plugin.as_str(), size.module.as_str()),
            ("freebsd.plugin", "zfs")
        );
        let memory = rig.recorder.chart("zfs.memory_ops").unwrap();
        let ids: Vec<&str> = memory.dimensions.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["throttled"]);
        let parts = rig.recorder.chart("zfs.arc_size_breakdown").unwrap();
        assert!(parts.value("recent") <= size.value("size").max(size.value("target")));
    }
}
