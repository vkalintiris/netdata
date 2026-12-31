// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of `/proc/meminfo`, besides those of memory and swap that other programs make too.

use crate::{ChartDef, Dim, Factor, Switch, Toggle, Value, dim};

use super::Meminfo;

/// The file has KiB.
const MIB: i32 = 1024;

const fn on_demand(name: &'static str) -> Switch {
    Switch::OnDemand(name, Toggle::Auto)
}

const fn chart(
    id: &'static str,
    family: &'static str,
    title: &'static str,
    priority: i32,
    switch: Switch,
    dims: &'static [Dim<Meminfo>],
) -> ChartDef<Meminfo> {
    ChartDef {
        type_id: "mem",
        id,
        family,
        title,
        units: "MiB",
        priority,
        switch,
        dims,
        ..ChartDef::LINE
    }
}

const fn stacked(def: ChartDef<Meminfo>) -> ChartDef<Meminfo> {
    ChartDef {
        kind: ChartDef::<Meminfo>::STACKED.kind,
        ..def
    }
}

const fn area(def: ChartDef<Meminfo>) -> ChartDef<Meminfo> {
    ChartDef {
        kind: ChartDef::<Meminfo>::AREA.kind,
        ..def
    }
}

/// A part of a huge page pool, in pages.
const fn huge(id: &'static str, get: fn(&Meminfo) -> Value) -> Dim<Meminfo> {
    Dim {
        multiplier: Factor::Of(|m| i32::try_from(m.huge_size).unwrap_or(i32::MAX)),
        ..dim(id).scale(1, MIB).absolute(get)
    }
}

/// The host has a pool of huge pages.
fn pooled(m: &Meminfo, value: u64) -> Value {
    match m.huge_total {
        Some(total) if total > 0 => value.into(),
        _ => Value::Absent,
    }
}

fn high(m: &Meminfo, value: u64) -> Value {
    Value::or_absent(m.high_total.map(|_| value))
}

fn cma(m: &Meminfo, value: u64) -> Value {
    Value::or_absent((m.cma_total > 0).then_some(value))
}

/// Only with swap.
pub(super) static SWAPPING: [ChartDef<Meminfo>; 2] = [
    area(chart(
        "swap_cached",
        "swap",
        "Swap Memory Cached in RAM",
        1036,
        on_demand("system swap"),
        &[dim("cached")
            .scale(1, MIB)
            .absolute(|m: &Meminfo| m.swap_cached.into())],
    )),
    stacked(chart(
        "zswap",
        "zswap",
        "Zswap Usage",
        1036,
        on_demand("system swap"),
        &[
            dim("zswap")
                .named("in-ram")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.zswap.filter(|_| m.zswap_enabled))),
            dim("zswapped")
                .named("on-disk")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| {
                    Value::or_absent(m.zswap.filter(|_| m.zswap_enabled).map(|_| m.zswapped))
                }),
        ],
    )),
];

pub(super) static CHARTS: [ChartDef<Meminfo>; 12] = [
    chart(
        "hwcorrupt",
        "ecc",
        "Corrupted Memory, detected by ECC",
        1500,
        on_demand("hardware corrupted ECC"),
        &[dim("HardwareCorrupted")
            .scale(1, MIB)
            .absolute(|m: &Meminfo| Value::or_absent(m.corrupted))],
    ),
    area(chart(
        "committed",
        "overview",
        "Committed (Allocated) Memory",
        1030,
        Switch::YesNo("committed memory", true),
        &[dim("Committed_AS")
            .scale(1, MIB)
            .absolute(|m: &Meminfo| m.committed.into())],
    )),
    chart(
        "writeback",
        "writeback",
        "Writeback Memory",
        1100,
        Switch::YesNo("writeback memory", true),
        &[
            dim("Dirty")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.dirty.into()),
            dim("Writeback")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.writeback.into()),
            dim("FuseWriteback")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.fuse_writeback.into()),
            dim("NfsWriteback")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.nfs_unstable.into()),
            dim("Bounce")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.bounce.into()),
        ],
    ),
    stacked(chart(
        "kernel",
        "kernel",
        "Memory Used by Kernel",
        1101,
        Switch::YesNo("kernel memory", true),
        &[
            dim("Slab")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.slab.into()),
            dim("KernelStack")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.kernel_stack.into()),
            dim("PageTables")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.page_tables.into()),
            dim("VmallocUsed")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.vmalloc_used.into()),
            dim("Percpu")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.percpu)),
            dim("KReclaimable")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.reclaimable)),
        ],
    )),
    stacked(chart(
        "slab",
        "slab",
        "Reclaimable Kernel Memory",
        1200,
        Switch::YesNo("slab memory", true),
        &[
            dim("reclaimable")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.slab_reclaimable.into()),
            dim("unreclaimable")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.slab_unreclaimable.into()),
        ],
    )),
    stacked(chart(
        "hugepages",
        "hugepages",
        "Dedicated HugePages Memory",
        1250,
        on_demand("hugepages"),
        &[
            huge("free", |m| pooled(m, m.huge_free)),
            huge("used", |m| {
                pooled(
                    m,
                    m.huge_total
                        .unwrap_or(0)
                        .saturating_sub(m.huge_free)
                        .saturating_sub(m.huge_reserved),
                )
            }),
            huge("surplus", |m| pooled(m, m.huge_surplus)),
            huge("reserved", |m| pooled(m, m.huge_reserved)),
        ],
    )),
    stacked(chart(
        "thp",
        "hugepages",
        "Transparent HugePages Memory",
        1251,
        on_demand("transparent hugepages"),
        &[
            dim("anonymous")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.anon_huge.into()),
            dim("shmem")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.shmem_huge)),
        ],
    )),
    chart(
        "thp_details",
        "hugepages",
        "Details of Transparent HugePages Usage",
        1251,
        on_demand("transparent hugepages"),
        &[
            dim("shmem_pmd")
                .named("ShmemPmdMapped")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.shmem_pmd)),
            dim("file")
                .named("FileHugePages")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.file_huge)),
            dim("file_pmd")
                .named("FilePmdMapped")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.file_pmd)),
        ],
    ),
    chart(
        "reclaiming",
        "reclaiming",
        "Memory Reclaiming",
        1210,
        Switch::YesNo("memory reclaiming", true),
        &[
            dim("active")
                .named("Active")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.active.into()),
            dim("inactive")
                .named("Inactive")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.inactive.into()),
            dim("active_anon")
                .named("Active(anon)")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.active_anon.into()),
            dim("inactive_anon")
                .named("Inactive(anon)")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.inactive_anon.into()),
            dim("active_file")
                .named("Active(file)")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.active_file.into()),
            dim("inactive_file")
                .named("Inactive(file)")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.inactive_file.into()),
            dim("unevictable")
                .named("Unevictable")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.unevictable.into()),
            dim("mlocked")
                .named("Mlocked")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| m.mlocked.into()),
        ],
    ),
    stacked(chart(
        "high_low",
        "high_low",
        "High and Low Used and Free Memory Areas",
        1211,
        Switch::YesNo("high low memory", true),
        &[
            dim("high_used").scale(1, MIB).absolute(|m: &Meminfo| {
                high(m, m.high_total.unwrap_or(0).saturating_sub(m.high_free))
            }),
            dim("low_used")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| high(m, m.low_total.saturating_sub(m.low_free))),
            dim("high_free")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| high(m, m.high_free)),
            dim("low_free")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| high(m, m.low_free)),
        ],
    )),
    stacked(chart(
        "cma",
        "cma",
        "Contiguous Memory Allocator (CMA) Memory",
        1212,
        on_demand("cma memory"),
        &[
            dim("used")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| cma(m, m.cma_total.saturating_sub(m.cma_free))),
            dim("free")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| cma(m, m.cma_free)),
        ],
    )),
    stacked(chart(
        "directmaps",
        "overview",
        "Direct Memory Mappings",
        1260,
        Switch::YesNo("direct maps", true),
        &[
            dim("4k")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.direct_4k)),
            dim("2m")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.direct_2m)),
            dim("4m")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.direct_4m)),
            dim("1g")
                .scale(1, MIB)
                .absolute(|m: &Meminfo| Value::or_absent(m.direct_1g)),
        ],
    )),
];
