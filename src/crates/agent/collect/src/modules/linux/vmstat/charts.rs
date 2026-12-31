// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of `/proc/vmstat`, besides that of page faults that other programs make too.

use crate::{ChartDef, Dim, Factor, Switch, Toggle, Value, dim};

use super::VmStat;

const fn on_demand(name: &'static str) -> Switch {
    Switch::OnDemand(name, Toggle::Auto)
}

const fn chart(
    id: &'static str,
    family: &'static str,
    title: &'static str,
    priority: i32,
    switch: Switch,
    dims: &'static [Dim<VmStat>],
) -> ChartDef<VmStat> {
    ChartDef {
        type_id: "mem",
        id,
        family,
        title,
        units: "events/s",
        priority,
        switch,
        dims,
        ..ChartDef::LINE
    }
}

/// A chart of memory in KiB/s, from counters of pages.
const fn pages(def: ChartDef<VmStat>) -> ChartDef<VmStat> {
    ChartDef {
        units: "KiB/s",
        ..def
    }
}

const fn area(def: ChartDef<VmStat>) -> ChartDef<VmStat> {
    ChartDef {
        kind: ChartDef::<VmStat>::AREA.kind,
        ..def
    }
}

/// The multiplier is the size of a page, the divisor makes KiB.
const fn page(id: &'static str, sign: i32, get: fn(&VmStat) -> Value) -> Dim<VmStat> {
    let multiplier: fn(&VmStat) -> i32 = if sign < 0 {
        |v| -v.page_size
    } else {
        |v| v.page_size
    };
    Dim {
        multiplier: Factor::Of(multiplier),
        ..dim(id).scale(1, 1024).incremental(get)
    }
}

/// Only when the thing that the chart is about is there.
fn with(enabled: bool, value: u64) -> Value {
    Value::or_absent(enabled.then_some(value))
}

/// With KSM, on a kernel that counts it.
fn of_ksm(v: &VmStat, value: Option<u64>) -> Value {
    Value::or_absent(value.filter(|_| v.ksm))
}

pub(super) static CHARTS: [ChartDef<VmStat>; 14] = [
    pages(area(chart(
        "swapio",
        "swap",
        "Swap I/O",
        1038,
        on_demand("swap i/o"),
        &[
            page("in", 1, |v| with(v.swap, v.pswpin)),
            page("out", -1, |v| with(v.swap, v.pswpout)),
        ],
    ))),
    ChartDef {
        type_id: "system",
        units: "KiB/s",
        ..area(chart(
            "pgpgio",
            "disk",
            "Memory Paged from/to disk",
            151,
            Switch::YesNo("disk i/o", true),
            &[
                dim("in").incremental(|v: &VmStat| v.pgpgin.into()),
                dim("out")
                    .scale(-1, 1)
                    .incremental(|v: &VmStat| v.pgpgout.into()),
            ],
        ))
    },
    ChartDef {
        units: "kills/s",
        ..chart(
            "oom_kill",
            "OOM kills",
            "Out of Memory Kills",
            1020,
            Switch::YesNo("out of memory kills", true),
            &[dim("kills").incremental(|v: &VmStat| Value::or_absent(v.oom_kill))],
        )
    },
    ChartDef {
        when: Some(|v| v.numa_active),
        ..chart(
            "numa",
            "numa",
            "NUMA events",
            1400,
            on_demand("system-wide numa metric summary"),
            &[
                dim("local").incremental(|v: &VmStat| v.numa_local.into()),
                dim("foreign").incremental(|v: &VmStat| v.numa_foreign.into()),
                dim("interleave").incremental(|v: &VmStat| v.numa_interleave.into()),
                dim("other").incremental(|v: &VmStat| v.numa_other.into()),
                dim("pte_updates").incremental(|v: &VmStat| v.numa_pte_updates.into()),
                dim("huge_pte_updates").incremental(|v: &VmStat| v.numa_huge_pte_updates.into()),
                dim("hint_faults").incremental(|v: &VmStat| v.numa_hint_faults.into()),
                dim("hint_faults_local").incremental(|v: &VmStat| v.numa_hint_faults_local.into()),
                dim("pages_migrated").incremental(|v: &VmStat| v.numa_pages_migrated.into()),
            ],
        )
    },
    pages(chart(
        "balloon",
        "balloon",
        "Memory Ballooning Operations",
        1350,
        on_demand("memory ballooning"),
        &[
            page("inflate", 1, |v| v.balloon_inflate.into()),
            page("deflate", -1, |v| v.balloon_deflate.into()),
            page("migrate", 1, |v| v.balloon_migrate.into()),
        ],
    )),
    pages(area(chart(
        "zswapio",
        "zswap",
        "ZSwap I/O",
        1037,
        on_demand("zswap i/o"),
        &[
            page("in", 1, |v| Value::or_absent(v.zswpin.filter(|_| v.zswap))),
            page("out", -1, |v| {
                Value::or_absent(v.zswpout.filter(|_| v.zswap))
            }),
        ],
    ))),
    pages(chart(
        "ksm_cow",
        "ksm",
        "KSM Copy On Write Operations",
        1303,
        on_demand("kernel same memory"),
        &[
            page("swapin", 1, |v| of_ksm(v, v.ksm_swpin_copy)),
            page("write", 1, |v| of_ksm(v, v.cow_ksm)),
        ],
    )),
    chart(
        "thp_faults",
        "hugepages",
        "Transparent Huge Page Fault Allocations",
        1252,
        on_demand("transparent huge pages"),
        &[
            dim("alloc").incremental(|v: &VmStat| Value::or_absent(v.thp_fault_alloc)),
            dim("fallback")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_fault_fallback)),
            dim("fallback_charge")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_fault_fallback_charge)),
        ],
    ),
    chart(
        "thp_file",
        "hugepages",
        "Transparent Huge Page File Allocations",
        1253,
        on_demand("transparent huge pages"),
        &[
            dim("alloc").incremental(|v: &VmStat| Value::or_absent(v.thp_file_alloc)),
            dim("fallback")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_file_fallback)),
            dim("mapped").incremental(|v: &VmStat| Value::or_absent(v.thp_file_mapped)),
            dim("fallback_charge")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_file_fallback_charge)),
        ],
    ),
    chart(
        "thp_zero",
        "hugepages",
        "Transparent Huge Zero Page Allocations",
        1254,
        on_demand("transparent huge pages"),
        &[
            dim("alloc").incremental(|v: &VmStat| Value::or_absent(v.thp_zero_page_alloc)),
            dim("failed")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_zero_page_alloc_failed)),
        ],
    ),
    chart(
        "thp_collapse",
        "hugepages",
        "Transparent Huge Pages Collapsed by khugepaged",
        1255,
        on_demand("transparent huge pages"),
        &[
            dim("alloc").incremental(|v: &VmStat| Value::or_absent(v.thp_collapse_alloc)),
            dim("failed")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_collapse_alloc_failed)),
        ],
    ),
    chart(
        "thp_split",
        "hugepages",
        "Transparent Huge Page Splits",
        1256,
        on_demand("transparent huge pages"),
        &[
            dim("split").incremental(|v: &VmStat| Value::or_absent(v.thp_split_page)),
            dim("failed")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_split_page_failed)),
            dim("split_pmd").incremental(|v: &VmStat| Value::or_absent(v.thp_split_pmd)),
            dim("split_deferred")
                .incremental(|v: &VmStat| Value::or_absent(v.thp_deferred_split_page)),
        ],
    ),
    chart(
        "thp_swapout",
        "hugepages",
        "Transparent Huge Pages Swap Out",
        1257,
        on_demand("transparent huge pages"),
        &[
            dim("swapout").incremental(|v: &VmStat| Value::or_absent(v.thp_swpout)),
            dim("fallback")
                .scale(-1, 1)
                .incremental(|v: &VmStat| Value::or_absent(v.thp_swpout_fallback)),
        ],
    ),
    chart(
        "thp_compact",
        "hugepages",
        "Transparent Huge Pages Compaction",
        1258,
        on_demand("transparent huge pages"),
        &[
            dim("success").incremental(|v: &VmStat| v.compact_success.into()),
            dim("fail")
                .scale(-1, 1)
                .incremental(|v: &VmStat| v.compact_fail.into()),
            dim("stall").incremental(|v: &VmStat| v.compact_stall.into()),
        ],
    ),
];
