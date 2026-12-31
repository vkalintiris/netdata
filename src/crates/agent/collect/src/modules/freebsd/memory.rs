// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory and swap.

use std::io;

use nd_sys::freebsd::memory::{SwapDevice, SwapDevices, counter};

use super::{freebsd_module, sampled};
use crate::{
    ChartDef, Charts, Cx, Dim, Env, Factor, Failure, Instance, Module, ModuleDef, Start, Value,
    common::{SWAP as SWAP_CHARTS, Swap},
    dim, sys,
};

pub(super) const RAM: ModuleDef =
    freebsd_module("system.ram", "system_ram", Start::Module(start_ram));
pub(super) const SWAP: ModuleDef =
    freebsd_module("vm.swap_info", "swap", Start::Module(start_swap));
pub(super) const SWAP_RESERVED: ModuleDef = freebsd_module(
    "vm.swap_reserved",
    "swap_reserved",
    Start::Module(start_reserved),
);
pub(super) const SWAP_IO: ModuleDef = freebsd_module(
    "vm.stats.vm.v_swappgs",
    "swap_io",
    Start::Module(start_swap_io),
);
pub(super) const PAGE_FAULTS: ModuleDef = freebsd_module(
    "vm.stats.vm.v_pgfaults",
    "pgfaults",
    Start::Module(start_faults),
);

const KIB: i32 = 1024;
const MIB: i32 = 1024 * 1024;

fn page_size() -> i32 {
    i32::try_from(sys::page_size()).unwrap_or(4096)
}

/// What the module of the RAM reads. Pages are counted, other sizes are in bytes.
#[derive(Clone, Copy, Debug, Default)]
struct Read {
    free_pages: u64,
    active_pages: u64,
    inactive_pages: u64,
    laundry_pages: u64,
    wired_pages: u64,
    buffers: u64,
    /// The part of the cache of ZFS that it gives back when memory is needed.
    arc_shrinkable: u64,
}

/// The values of the two charts. The kernel counts the cache of ZFS as wired memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Ram {
    page_size: i32,
    free_pages: u64,
    active_pages: u64,
    inactive_pages: u64,
    laundry_pages: u64,
    wired: u64,
    cache: u64,
    buffers: u64,
    available_pages: u64,
}

impl Read {
    fn ram(self, page_size: i32) -> Ram {
        let size = u64::try_from(page_size).unwrap_or(0).max(1);
        Ram {
            page_size,
            free_pages: self.free_pages,
            active_pages: self.active_pages,
            inactive_pages: self.inactive_pages,
            laundry_pages: self.laundry_pages,
            wired: self
                .wired_pages
                .saturating_mul(size)
                .saturating_sub(self.arc_shrinkable),
            cache: self.arc_shrinkable,
            buffers: self.buffers,
            available_pages: self
                .inactive_pages
                .saturating_add(self.free_pages)
                .saturating_add(self.arc_shrinkable / size),
        }
    }

    fn now() -> io::Result<Self> {
        // without ZFS there is no such cache
        let arc = |name| counter(name).ok().unwrap_or(0);
        Ok(Self {
            free_pages: counter(c"vm.stats.vm.v_free_count")?,
            active_pages: counter(c"vm.stats.vm.v_active_count")?,
            inactive_pages: counter(c"vm.stats.vm.v_inactive_count")?,
            laundry_pages: counter(c"vm.stats.vm.v_laundry_count")?,
            wired_pages: counter(c"vm.stats.vm.v_wire_count")?,
            buffers: counter(c"vfs.bufspace")?,
            arc_shrinkable: arc(c"kstat.zfs.misc.arcstats.size")
                .saturating_sub(arc(c"kstat.zfs.misc.arcstats.c_min")),
        })
    }
}

/// A dimension that counts pages.
const fn pages(id: &'static str, get: fn(&Ram) -> Value) -> Dim<Ram> {
    let dim = dim(id).scale(1, MIB).absolute(get);
    Dim {
        multiplier: Factor::Of(|r: &Ram| r.page_size),
        ..dim
    }
}

/// A dimension in bytes.
const fn bytes(id: &'static str, get: fn(&Ram) -> Value) -> Dim<Ram> {
    dim(id).scale(1, MIB).absolute(get)
}

static RAM_CHARTS: [ChartDef<Ram>; 2] = [
    ChartDef {
        type_id: "system",
        id: "ram",
        family: "ram",
        title: "System RAM",
        units: "MiB",
        priority: 200,
        dims: &[
            pages("free", |r| r.free_pages.into()),
            pages("active", |r| r.active_pages.into()),
            pages("inactive", |r| r.inactive_pages.into()),
            bytes("wired", |r| r.wired.into()),
            bytes("cache", |r| r.cache.into()),
            pages("laundry", |r| r.laundry_pages.into()),
            bytes("buffers", |r| r.buffers.into()),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "available",
        family: "system",
        title: "Available RAM for applications",
        units: "MiB",
        priority: 1010,
        dims: &[Dim {
            name: "avail",
            ..pages("MemAvailable", |r| r.available_pages.into())
        }],
        ..ChartDef::AREA
    },
];

fn start_ram(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &RAM_CHARTS, || Ok(Read::now()?.ram(page_size())))
}

/// All devices together; None without any.
fn swap(devices: &[SwapDevice], page_size: u64) -> Option<Swap> {
    if devices.is_empty() {
        return None;
    }
    let (mut total, mut used) = (0u64, 0u64);
    for device in devices {
        total = total.saturating_add(device.pages);
        used = used.saturating_add(device.used_pages);
    }
    Some(Swap {
        free: total.saturating_sub(used).saturating_mul(page_size),
        used: used.saturating_mul(page_size),
    })
}

struct SwapSpace {
    devices: SwapDevices,
    page_size: u64,
    charts: Charts<Swap>,
}

fn start_swap(env: &Env) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(SwapSpace {
        devices: SwapDevices::new().map_err(Failure::disable)?,
        page_size: sys::page_size(),
        charts: env.table(&SWAP_CHARTS).charts(Instance::default()),
    }))
}

impl Module for SwapSpace {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        match swap(&self.devices.read()?, self.page_size) {
            Some(swap) => self.charts.update(cx, &swap),
            None => self.charts.obsolete(),
        }
        Ok(())
    }
}

/// Bytes of anonymous memory that are reserved against swap.
static COMMITTED: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "mem",
    id: "committed",
    family: "overview",
    title: "Committed (Allocated) Memory",
    units: "MiB",
    priority: 1030,
    dims: &[dim("Committed_AS")
        .scale(1, MIB)
        .absolute(|bytes: &u64| (*bytes).into())],
    ..ChartDef::AREA
}];

fn start_reserved(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &COMMITTED, || counter(c"vm.swap_reserved"))
}

/// Pages that went to and came from swap since the boot.
#[derive(Clone, Copy)]
struct Moved {
    page_size: i32,
    pages_in: u64,
    pages_out: u64,
}

impl Moved {
    fn now() -> io::Result<Self> {
        Ok(Self {
            page_size: page_size(),
            pages_in: counter(c"vm.stats.vm.v_swappgsin")?,
            pages_out: counter(c"vm.stats.vm.v_swappgsout")?,
        })
    }
}

static MOVED: [ChartDef<Moved>; 1] = [ChartDef {
    type_id: "mem",
    id: "swapio",
    family: "swap",
    title: "Swap I/O",
    units: "KiB/s",
    priority: 1038,
    dims: &[
        Dim {
            multiplier: Factor::Of(|m: &Moved| m.page_size),
            ..dim("in")
                .scale(1, KIB)
                .incremental(|m: &Moved| m.pages_in.into())
        },
        Dim {
            multiplier: Factor::Of(|m: &Moved| -m.page_size),
            ..dim("out")
                .scale(1, KIB)
                .incremental(|m: &Moved| m.pages_out.into())
        },
    ],
    ..ChartDef::AREA
}];

fn start_swap_io(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &MOVED, Moved::now)
}

/// Counters since the boot.
#[derive(Clone, Copy)]
struct Faults {
    all: u64,
    needing_io: u64,
    copy_on_write: u64,
    copy_on_write_optimized: u64,
    in_transit: u64,
}

impl Faults {
    fn now() -> io::Result<Self> {
        Ok(Self {
            all: counter(c"vm.stats.vm.v_vm_faults")?,
            needing_io: counter(c"vm.stats.vm.v_io_faults")?,
            copy_on_write: counter(c"vm.stats.vm.v_cow_faults")?,
            copy_on_write_optimized: counter(c"vm.stats.vm.v_cow_optim")?,
            in_transit: counter(c"vm.stats.vm.v_intrans")?,
        })
    }
}

static FAULTS: [ChartDef<Faults>; 1] = [ChartDef {
    type_id: "mem",
    id: "pgfaults",
    family: "system",
    title: "Memory Page Faults",
    units: "page faults/s",
    priority: 1050,
    dims: &[
        dim("memory").incremental(|f: &Faults| f.all.into()),
        dim("io_requiring").incremental(|f: &Faults| f.needing_io.into()),
        dim("cow").incremental(|f: &Faults| f.copy_on_write.into()),
        dim("cow_optimized").incremental(|f: &Faults| f.copy_on_write_optimized.into()),
        dim("in_transit").incremental(|f: &Faults| f.in_transit.into()),
    ],
    ..ChartDef::LINE
}];

fn start_faults(env: &Env) -> Result<Box<dyn Module>, Failure> {
    sampled(env, &FAULTS, Faults::now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_of_zfs_is_not_wired_and_is_available() {
        let read = Read {
            free_pages: 100,
            inactive_pages: 10,
            wired_pages: 50,
            arc_shrinkable: 8 * 4096,
            ..Read::default()
        };
        let ram = read.ram(4096);
        assert_eq!(ram.wired, 42 * 4096);
        assert_eq!(ram.cache, 8 * 4096);
        assert_eq!(ram.available_pages, 118);
        // the two values are not read at the same moment
        let ram = Read {
            wired_pages: 4,
            ..read
        }
        .ram(4096);
        assert_eq!(ram.wired, 0);
    }

    #[test]
    fn swap_of_all_devices() {
        let device = |pages, used_pages| SwapDevice { pages, used_pages };
        assert!(swap(&[], 4096).is_none());
        let both = swap(&[device(10, 3), device(20, 5)], 4096).map(|s| (s.free, s.used));
        assert_eq!(both, Some((22 * 4096, 8 * 4096)));
    }
}
