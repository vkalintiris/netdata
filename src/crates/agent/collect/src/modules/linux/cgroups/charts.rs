// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of one cgroup: one table for containers and one for services, and small tables for the charts that begin and
//! end on their own.
//!
//! The type of the charts is that of the cgroup. In contexts `{}` stands for `k8s.` or nothing, in titles for what a whole
//! CPU is called.

use nd_base::ChartType;

use crate::{ChartDef, Dim, Factor, Value, Var, dim};

use super::read::{CPU, FULL, IO, IRQ, MEMORY, SOME, Values};

/// The priorities of containers and of services start here.
pub(super) const CONTAINERS: i32 = 40000;
pub(super) const SERVICES: i32 = 19000;

const MIB: i32 = 1024 * 1024;

/// What the charts of one cgroup are made of.
#[derive(Debug, Default)]
pub(super) struct Sample {
    pub unified: bool,
    /// Ticks of the CPU time of version 1 in a second.
    pub hz: i32,
    pub page_size: i32,
    pub values: Values,
    /// The CPU that was used, in percent of the limit.
    pub used_of_limit: i64,
    /// Of CPU and of memory in MiB, for alerts.
    pub cpu_limit: Option<f64>,
    pub memory_limit: Option<f64>,
    /// The limit of memory in bytes, never more than the host has.
    pub ram_limit: u64,
}

fn cpu_divisor(s: &Sample) -> i32 {
    if s.unified { 1_000_000 } else { s.hz }
}

/// A dimension that one version of cgroups has.
fn of_version(s: &Sample, unified: bool, value: impl Into<Value>) -> Value {
    if s.unified != unified {
        Value::Absent
    } else if s.values.detail.updated {
        value.into()
    } else {
        Value::Gap
    }
}

fn detail(s: &Sample, value: u64) -> Value {
    Value::or_gap(s.values.detail.updated.then_some(value))
}

/// Dirty memory, writeback and swap of the details exist only where the kernel counts them.
fn if_counted(s: &Sample, value: Option<u64>) -> Value {
    match value {
        None => Value::Absent,
        Some(value) => detail(s, value),
    }
}

fn io(s: &Sample, chart: usize, direction: usize) -> Value {
    let sums = s.values.io.get(chart).copied().flatten();
    Value::or_gap(sums.and_then(|sums| sums.get(direction).copied()))
}

fn share(s: &Sample, resource: usize, side: usize, window: usize) -> Value {
    let stall = s.values.pressure.get(resource).and_then(|p| p.side(side));
    stall
        .and_then(|stall| stall.share.get(window))
        .map_or(Value::Gap, |share| Value::scaled(*share, 100.0))
}

fn total(s: &Sample, resource: usize, side: usize) -> Value {
    let stall = s.values.pressure.get(resource).and_then(|p| p.side(side));
    Value::or_gap(stall.map(|stall| stall.total))
}

const CPU_DIMS: [Dim<Sample>; 2] = [
    Dim {
        divisor: Factor::Of(cpu_divisor),
        ..dim("user").scale(100, 1).incremental(|s: &Sample| {
            Value::or_gap(s.values.cpu.updated.then_some(s.values.cpu.user))
        })
    },
    Dim {
        divisor: Factor::Of(cpu_divisor),
        ..dim("system").scale(100, 1).incremental(|s: &Sample| {
            Value::or_gap(s.values.cpu.updated.then_some(s.values.cpu.system))
        })
    },
];

const MEM_DIMS: [Dim<Sample>; 11] = [
    dim("cache")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, false, s.values.detail.cache)),
    dim("rss").scale(1, MIB).absolute(|s: &Sample| {
        let detail = &s.values.detail;
        of_version(s, false, detail.rss.saturating_sub(detail.rss_huge))
    }),
    dim("swap")
        .scale(1, MIB)
        .absolute(|s: &Sample| match s.values.detail.swap {
            Some(swap) => of_version(s, false, swap),
            None => Value::Absent,
        }),
    dim("rss_huge")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, false, s.values.detail.rss_huge)),
    dim("mapped_file")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, false, s.values.detail.mapped_file)),
    dim("anon")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, true, s.values.detail.anon)),
    dim("kernel_stack")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, true, s.values.detail.kernel_stack)),
    dim("slab")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, true, s.values.detail.slab)),
    dim("sock")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, true, s.values.detail.sock)),
    dim("anon_thp")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, true, s.values.detail.anon_thp)),
    dim("file")
        .scale(1, MIB)
        .absolute(|s: &Sample| of_version(s, true, s.values.detail.mapped_file)),
];

const WRITEBACK_DIMS: [Dim<Sample>; 2] = [
    dim("dirty")
        .scale(1, MIB)
        .absolute(|s: &Sample| if_counted(s, s.values.detail.dirty)),
    dim("writeback")
        .scale(1, MIB)
        .absolute(|s: &Sample| if_counted(s, s.values.detail.writeback)),
];

/// Version 2 does not count pages that were paged.
const ACTIVITY_DIMS: [Dim<Sample>; 2] = [
    Dim {
        multiplier: Factor::Of(|s: &Sample| s.page_size),
        ..dim("pgpgin")
            .named("in")
            .scale(1, MIB)
            .incremental(|s: &Sample| of_version(s, false, s.values.detail.pgpgin))
    },
    Dim {
        multiplier: Factor::Of(|s: &Sample| -s.page_size),
        ..dim("pgpgout")
            .named("out")
            .scale(1, MIB)
            .incremental(|s: &Sample| of_version(s, false, s.values.detail.pgpgout))
    },
];

const FAULT_DIMS: [Dim<Sample>; 2] = [
    Dim {
        multiplier: Factor::Of(|s: &Sample| s.page_size),
        ..dim("pgfault")
            .scale(1, MIB)
            .incremental(|s: &Sample| detail(s, s.values.detail.pgfault))
    },
    Dim {
        multiplier: Factor::Of(|s: &Sample| -s.page_size),
        ..dim("pgmajfault")
            .named("swap")
            .scale(1, MIB)
            .incremental(|s: &Sample| detail(s, s.values.detail.pgmajfault))
    },
];

const USAGE_DIMS: [Dim<Sample>; 2] = [
    dim("ram")
        .scale(1, MIB)
        .absolute(|s: &Sample| Value::or_gap(s.values.usage)),
    dim("swap")
        .scale(1, MIB)
        .absolute(|s: &Sample| Value::or_gap(s.values.usage.map(|_| s.values.swap(s.unified)))),
];

const FAILURE_DIMS: [Dim<Sample>; 1] =
    [dim("failures").incremental(|s: &Sample| Value::or_gap(s.values.failures))];

/// Read and write of one of the figures of [`Values::io`].
macro_rules! io_dims {
    ($chart:literal, $divisor:expr, $make:ident) => {
        [
            dim("read")
                .scale(1, $divisor)
                .$make(|s: &Sample| io(s, $chart, 0)),
            dim("write")
                .scale(-1, $divisor)
                .$make(|s: &Sample| io(s, $chart, 1)),
        ]
    };
}

const IO_DIMS: [Dim<Sample>; 2] = io_dims!(0, 1024, incremental);
const OPS_DIMS: [Dim<Sample>; 2] = io_dims!(1, 1, incremental);
const THROTTLE_IO_DIMS: [Dim<Sample>; 2] = io_dims!(2, 1024, incremental);
const THROTTLE_OPS_DIMS: [Dim<Sample>; 2] = io_dims!(3, 1, incremental);
/// The divisor of the merged operations is that of bytes; history and alerts have these numbers.
const MERGED_DIMS: [Dim<Sample>; 2] = io_dims!(4, 1024, incremental);
const QUEUED_DIMS: [Dim<Sample>; 2] = io_dims!(5, 1, absolute);

const PIDS_DIMS: [Dim<Sample>; 1] =
    [dim("pids").absolute(|s: &Sample| Value::or_gap(s.values.pids))];

macro_rules! share_dims {
    ($resource:ident, $side:ident, $name:literal) => {
        [
            dim(concat!($name, " 10"))
                .scale(1, 100)
                .absolute(|s: &Sample| share(s, $resource, $side, 0)),
            dim(concat!($name, " 60"))
                .scale(1, 100)
                .absolute(|s: &Sample| share(s, $resource, $side, 1)),
            dim(concat!($name, " 300"))
                .scale(1, 100)
                .absolute(|s: &Sample| share(s, $resource, $side, 2)),
        ]
    };
}

macro_rules! time_dims {
    ($resource:ident, $side:ident) => {
        [dim("time").incremental(|s: &Sample| total(s, $resource, $side))]
    };
}

/// What a chart of a container and one of a service have in common.
struct Common {
    id: &'static str,
    family: &'static str,
    units: &'static str,
    kind: ChartType,
    dims: &'static [Dim<Sample>],
}

const fn chart(
    common: Common,
    context: &'static str,
    title: &'static str,
    priority: i32,
) -> ChartDef<Sample> {
    ChartDef {
        type_id: "{}",
        id: common.id,
        context,
        family: common.family,
        title,
        units: common.units,
        priority,
        kind: common.kind,
        dims: common.dims,
        ..ChartDef::LINE
    }
}

const fn common(
    id: &'static str,
    family: &'static str,
    units: &'static str,
    kind: ChartType,
    dims: &'static [Dim<Sample>],
) -> Common {
    Common {
        id,
        family,
        units,
        kind,
        dims,
    }
}

use ChartType::{Area, Line, Stacked};

const USE_OF_CPU: Common = common("cpu", "cpu", "percentage", Stacked, &CPU_DIMS);
const MEM: Common = common("mem", "mem", "MiB", Stacked, &MEM_DIMS);
const WRITEBACK: Common = common("writeback", "mem", "MiB", Area, &WRITEBACK_DIMS);
const ACTIVITY: Common = common("mem_activity", "mem", "MiB/s", Line, &ACTIVITY_DIMS);
const FAULTS: Common = common("pgfaults", "mem", "MiB/s", Line, &FAULT_DIMS);
const USAGE: Common = common("mem_usage", "mem", "MiB", Stacked, &USAGE_DIMS);
const FAILURES: Common = common("mem_failcnt", "mem", "count", Line, &FAILURE_DIMS);
const BANDWIDTH: Common = common("io", "disk", "KiB/s", Area, &IO_DIMS);
const OPERATIONS: Common = common("serviced_ops", "disk", "operations/s", Line, &OPS_DIMS);
const THROTTLE_IO: Common = common("throttle_io", "disk", "KiB/s", Area, &THROTTLE_IO_DIMS);
const THROTTLE_OPS: Common = common(
    "throttle_serviced_ops",
    "disk",
    "operations/s",
    Line,
    &THROTTLE_OPS_DIMS,
);
const QUEUED: Common = common("queued_ops", "disk", "operations", Line, &QUEUED_DIMS);
const MERGED: Common = common("merged_ops", "disk", "operations/s", Line, &MERGED_DIMS);
const PIDS: Common = common("pids_current", "pids", "pids", Line, &PIDS_DIMS);

macro_rules! pressure {
    ($id:literal, $context:literal, $family:literal, $title:literal, $priority:literal, $dims:expr) => {
        ChartDef {
            type_id: "{}",
            id: $id,
            context: concat!("{}cgroup.", $context),
            family: $family,
            title: $title,
            units: "percentage",
            priority: CONTAINERS + $priority,
            dims: &$dims,
            ..ChartDef::LINE
        }
    };
}

macro_rules! stall_time {
    ($id:literal, $family:literal, $title:literal, $priority:literal, $dims:expr) => {
        ChartDef {
            type_id: "{}",
            id: $id,
            context: concat!("{}cgroup.", $id),
            family: $family,
            title: $title,
            units: "ms",
            priority: CONTAINERS + $priority,
            dims: &$dims,
            ..ChartDef::LINE
        }
    };
}

/// The charts of containers and virtual machines.
pub(super) static CONTAINER: [ChartDef<Sample>; 33] = [
    ChartDef {
        vars: &[Var {
            name: "cpu_limit",
            get: |s| s.cpu_limit,
        }],
        ..chart(
            USE_OF_CPU,
            "{}cgroup.cpu",
            "CPU Usage (100%% = {})",
            CONTAINERS,
        )
    },
    chart(
        common(
            "throttled",
            "cpu",
            "percentage",
            Line,
            &[dim("throttled").absolute(|s: &Sample| {
                let t = &s.values.throttling;
                Value::or_gap(t.updated.then_some(t.percent))
            })],
        ),
        "{}cgroup.throttled",
        "CPU Throttled Runnable Periods",
        CONTAINERS + 10,
    ),
    chart(
        common(
            "throttled_duration",
            "cpu",
            "ms",
            Line,
            &[dim("duration")
                .scale(1, 1_000_000)
                .incremental(|s: &Sample| {
                    let t = &s.values.throttling;
                    Value::or_gap(t.updated.then_some(t.time))
                })],
        ),
        "{}cgroup.throttled_duration",
        "CPU Throttled Time Duration",
        CONTAINERS + 15,
    ),
    chart(
        common(
            "cpu_shares",
            "cpu",
            "shares",
            Line,
            &[dim("shares").absolute(|s: &Sample| Value::or_gap(s.values.shares))],
        ),
        "{}cgroup.cpu_shares",
        "CPU Time Relative Share",
        CONTAINERS + 20,
    ),
    chart(MEM, "{}cgroup.mem", "Memory Usage", CONTAINERS + 220),
    chart(
        WRITEBACK,
        "{}cgroup.writeback",
        "Writeback Memory",
        CONTAINERS + 300,
    ),
    chart(
        ACTIVITY,
        "{}cgroup.mem_activity",
        "Memory Activity",
        CONTAINERS + 400,
    ),
    chart(
        FAULTS,
        "{}cgroup.pgfaults",
        "Memory Page Faults",
        CONTAINERS + 500,
    ),
    ChartDef {
        vars: &[Var {
            name: "memory_limit",
            get: |s| s.memory_limit,
        }],
        ..chart(USAGE, "{}cgroup.mem_usage", "Used Memory", CONTAINERS + 210)
    },
    chart(
        FAILURES,
        "{}cgroup.mem_failcnt",
        "Memory Limit Failures",
        CONTAINERS + 250,
    ),
    chart(
        BANDWIDTH,
        "{}cgroup.io",
        "I/O Bandwidth (all disks)",
        CONTAINERS + 1200,
    ),
    chart(
        OPERATIONS,
        "{}cgroup.serviced_ops",
        "Serviced I/O Operations (all disks)",
        CONTAINERS + 1200,
    ),
    chart(
        THROTTLE_IO,
        "{}cgroup.throttle_io",
        "Throttle I/O Bandwidth (all disks)",
        CONTAINERS + 1200,
    ),
    chart(
        THROTTLE_OPS,
        "{}cgroup.throttle_serviced_ops",
        "Throttle Serviced I/O Operations (all disks)",
        CONTAINERS + 1200,
    ),
    chart(
        QUEUED,
        "{}cgroup.queued_ops",
        "Queued I/O Operations (all disks)",
        CONTAINERS + 2000,
    ),
    chart(
        MERGED,
        "{}cgroup.merged_ops",
        "Merged I/O Operations (all disks)",
        CONTAINERS + 2100,
    ),
    chart(
        PIDS,
        "{}cgroup.pids_current",
        "Number of processes",
        CONTAINERS + 2150,
    ),
    pressure!(
        "cpu_some_pressure",
        "cpu_some_pressure",
        "cpu",
        "CPU some pressure",
        2200,
        share_dims!(CPU, SOME, "some")
    ),
    stall_time!(
        "cpu_some_pressure_stall_time",
        "cpu",
        "CPU some pressure stall time",
        2220,
        time_dims!(CPU, SOME)
    ),
    pressure!(
        "cpu_full_pressure",
        "cpu_full_pressure",
        "cpu",
        "CPU full pressure",
        2240,
        share_dims!(CPU, FULL, "full")
    ),
    stall_time!(
        "cpu_full_pressure_stall_time",
        "cpu",
        "CPU full pressure stall time",
        2260,
        time_dims!(CPU, FULL)
    ),
    pressure!(
        "mem_some_pressure",
        "memory_some_pressure",
        "mem",
        "Memory some pressure",
        2300,
        share_dims!(MEMORY, SOME, "some")
    ),
    stall_time!(
        "memory_some_pressure_stall_time",
        "mem",
        "Memory some pressure stall time",
        2320,
        time_dims!(MEMORY, SOME)
    ),
    pressure!(
        "mem_full_pressure",
        "memory_full_pressure",
        "mem",
        "Memory full pressure",
        2340,
        share_dims!(MEMORY, FULL, "full")
    ),
    stall_time!(
        "memory_full_pressure_stall_time",
        "mem",
        "Memory full pressure stall time",
        2360,
        time_dims!(MEMORY, FULL)
    ),
    pressure!(
        "irq_some_pressure",
        "irq_some_pressure",
        "interrupts",
        "IRQ some pressure",
        2310,
        share_dims!(IRQ, SOME, "some")
    ),
    stall_time!(
        "irq_some_pressure_stall_time",
        "interrupts",
        "IRQ some pressure stall time",
        2330,
        time_dims!(IRQ, SOME)
    ),
    pressure!(
        "irq_full_pressure",
        "irq_full_pressure",
        "interrupts",
        "IRQ full pressure",
        2350,
        share_dims!(IRQ, FULL, "full")
    ),
    stall_time!(
        "irq_full_pressure_stall_time",
        "interrupts",
        "IRQ full pressure stall time",
        2370,
        time_dims!(IRQ, FULL)
    ),
    pressure!(
        "io_some_pressure",
        "io_some_pressure",
        "disk",
        "I/O some pressure",
        2400,
        share_dims!(IO, SOME, "some")
    ),
    stall_time!(
        "io_some_pressure_stall_time",
        "disk",
        "I/O some pressure stall time",
        2420,
        time_dims!(IO, SOME)
    ),
    pressure!(
        "io_full_pressure",
        "io_full_pressure",
        "disk",
        "I/O full pressure",
        2440,
        share_dims!(IO, FULL, "full")
    ),
    stall_time!(
        "io_full_pressure_stall_time",
        "disk",
        "I/O full pressure stall time",
        2460,
        time_dims!(IO, FULL)
    ),
];

/// It is there while a limit can be told.
pub(super) static CPU_LIMIT: [ChartDef<Sample>; 1] = [chart(
    common(
        "cpu_limit",
        "cpu",
        "percentage",
        Line,
        &[Dim {
            divisor: Factor::Of(cpu_divisor),
            ..dim("used").absolute(|s: &Sample| Value::from(s.used_of_limit))
        }],
    ),
    "{}cgroup.cpu_limit",
    "CPU Usage within the limits",
    CONTAINERS - 1,
)];

/// They are there while the file of the limit can be read.
pub(super) static MEMORY_LIMIT: [ChartDef<Sample>; 2] = [
    chart(
        common(
            "mem_usage_limit",
            "mem",
            "MiB",
            Stacked,
            &[
                dim("available").scale(1, MIB).absolute(|s: &Sample| {
                    Value::or_gap(s.values.usage.map(|used| s.ram_limit.wrapping_sub(used)))
                }),
                dim("used")
                    .scale(1, MIB)
                    .absolute(|s: &Sample| Value::or_gap(s.values.usage)),
            ],
        ),
        "{}cgroup.mem_usage_limit",
        "Used RAM within the limits",
        CONTAINERS + 200,
    ),
    chart(
        common(
            "mem_utilization",
            "mem",
            "percentage",
            Area,
            &[dim("utilization").absolute(|s: &Sample| {
                let percent = |used: u64| used.saturating_mul(100).checked_div(s.ram_limit);
                Value::or_gap(s.values.usage.and_then(percent))
            })],
        ),
        "{}cgroup.mem_utilization",
        "Memory Utilization",
        CONTAINERS + 199,
    ),
];

/// The charts of systemd services. Their module is `systemd`.
pub(super) static SERVICE: [ChartDef<Sample>; 14] = [
    chart(
        USE_OF_CPU,
        "systemd.service.cpu.utilization",
        "Systemd Services CPU utilization (100%% = 1 core)",
        SERVICES,
    ),
    chart(
        USAGE,
        "systemd.service.memory.usage",
        "Systemd Services Used Memory",
        SERVICES + 5,
    ),
    chart(
        FAILURES,
        "systemd.service.memory.failcnt",
        "Systemd Services Memory Limit Failures",
        SERVICES + 10,
    ),
    chart(
        MEM,
        "systemd.service.memory.ram.usage",
        "Systemd Services Memory",
        SERVICES + 15,
    ),
    chart(
        WRITEBACK,
        "systemd.service.memory.writeback",
        "Systemd Services Writeback Memory",
        SERVICES + 20,
    ),
    chart(
        FAULTS,
        "systemd.service.memory.paging.faults",
        "Systemd Services Memory Page Faults",
        SERVICES + 25,
    ),
    chart(
        ACTIVITY,
        "systemd.service.memory.paging.io",
        "Systemd Services Memory Paging IO",
        SERVICES + 30,
    ),
    chart(
        BANDWIDTH,
        "systemd.service.disk.io",
        "Systemd Services Disk Read/Write Bandwidth",
        SERVICES + 35,
    ),
    chart(
        OPERATIONS,
        "systemd.service.disk.iops",
        "Systemd Services Disk Read/Write Operations",
        SERVICES + 40,
    ),
    chart(
        THROTTLE_IO,
        "systemd.service.disk.throttle.io",
        "Systemd Services Throttle Disk Read/Write Bandwidth",
        SERVICES + 45,
    ),
    chart(
        THROTTLE_OPS,
        "systemd.service.disk.throttle.iops",
        "Systemd Services Throttle Disk Read/Write Operations",
        SERVICES + 50,
    ),
    chart(
        QUEUED,
        "systemd.service.disk.queued_iops",
        "Systemd Services Queued Disk Read/Write Operations",
        SERVICES + 55,
    ),
    chart(
        MERGED,
        "systemd.service.disk.merged_iops",
        "Systemd Services Merged Disk Read/Write Operations",
        SERVICES + 60,
    ),
    chart(
        PIDS,
        "systemd.service.pids.current",
        "Systemd Services Number of Processes",
        SERVICES + 70,
    ),
];

/// Apart from the others, because its rate starts again alone.
pub(super) static SERVICE_STALL: [ChartDef<Sample>; 1] = [ChartDef {
    type_id: "{}",
    id: "io_some_pressure_stall_time",
    context: "systemd.service.io_some_pressure_stall_time",
    family: "disk",
    title: "Systemd service I/O stall time",
    units: "milliseconds/s",
    priority: SERVICES + 65,
    dims: &time_dims!(IO, SOME),
    ..ChartDef::LINE
}];
