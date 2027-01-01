// SPDX-License-Identifier: GPL-3.0-or-later
//! Charts that the daemon makes on every operating system, and other programs make too. Their contexts must stay the same
//! everywhere, so modules do not write them again. All values are in base units.

use crate::{ChartDef, Dim, Switch, Toggle, Value, Var, dim};

const MIB: i32 = 1024 * 1024;

const fn on_demand(name: &'static str) -> Switch {
    Switch::OnDemand(name, Toggle::Auto)
}

/// One disk. The instance has the id of the disk and its name.
#[derive(Clone, Copy, Debug, Default)]
pub struct Disk {
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub reads: u64,
    pub writes: u64,
    pub queued: u64,
    pub busy_ms: u64,
    pub read_ms: u64,
    pub write_ms: u64,
    pub utilization: u64,
    /// These come from two samples, and each also depends on `operations`: None when that option is off.
    pub await_ms: Option<(f64, f64)>,
    pub average_bytes: Option<(u64, u64)>,
    pub service_ms: Option<f64>,
}

const fn first(pair: Option<(u64, u64)>) -> Value {
    match pair {
        Some((value, _)) => Value::Is(value.cast_signed()),
        None => Value::Absent,
    }
}
const fn second(pair: Option<(u64, u64)>) -> Value {
    match pair {
        Some((_, value)) => Value::Is(value.cast_signed()),
        None => Value::Absent,
    }
}
fn milliseconds(value: Option<f64>) -> Value {
    value.map_or(Value::Absent, |value| Value::scaled(value, 1000.0))
}

/// `disk.*`. Their plugin is `proc`, not `proc.plugin`: users have that in alerts and filters.
pub static DISK: [ChartDef<Disk>; 9] = [
    ChartDef {
        type_id: "disk",
        id: "{}",
        context: "disk.io",
        family: "io",
        title: "Disk I/O Bandwidth",
        units: "KiB/s",
        priority: 2000,
        plugin: "proc",
        switch: on_demand("bandwidth for all disks"),
        device_option: "bandwidth",
        dims: &[
            dim("reads")
                .scale(1, 1024)
                .incremental(|d| d.read_bytes.into()),
            dim("writes")
                .scale(-1, 1024)
                .incremental(|d| d.written_bytes.into()),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "disk_ops",
        id: "{}",
        context: "disk.ops",
        family: "ops",
        title: "Disk Completed I/O Operations",
        units: "operations/s",
        priority: 2010,
        plugin: "proc",
        switch: on_demand("operations for all disks"),
        device_option: "operations",
        dims: &[
            dim("reads").incremental(|d| d.reads.into()),
            dim("writes").scale(-1, 1).incremental(|d| d.writes.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "disk_qops",
        id: "{}",
        context: "disk.qops",
        family: "ops",
        title: "Disk Current I/O Operations",
        units: "operations",
        priority: 2015,
        plugin: "proc",
        switch: on_demand("queued operations for all disks"),
        device_option: "queued operations",
        dims: &[dim("operations").absolute(|d| d.queued.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "disk_busy",
        id: "{}",
        context: "disk.busy",
        family: "utilization",
        title: "Disk Busy Time",
        units: "milliseconds",
        priority: 2030,
        plugin: "proc",
        switch: on_demand("utilization percentage for all disks"),
        device_option: "utilization percentage",
        dims: &[dim("busy").incremental(|d| d.busy_ms.into())],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "disk_util",
        id: "{}",
        context: "disk.util",
        family: "utilization",
        title: "Disk Utilization Time",
        units: "% of time working",
        priority: 2040,
        plugin: "proc",
        switch: on_demand("utilization percentage for all disks"),
        device_option: "utilization percentage",
        dims: &[dim("utilization").absolute(|d| d.utilization.into())],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "disk_iotime",
        id: "{}",
        context: "disk.iotime",
        family: "utilization",
        title: "Disk Total I/O Time",
        units: "milliseconds/s",
        priority: 2090,
        plugin: "proc",
        switch: on_demand("i/o time for all disks"),
        device_option: "i/o time",
        dims: &[
            dim("reads").incremental(|d| d.read_ms.into()),
            dim("writes")
                .scale(-1, 1)
                .incremental(|d| d.write_ms.into()),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "disk_await",
        id: "{}",
        context: "disk.await",
        family: "latency",
        title: "Average Completed I/O Operation Time",
        units: "milliseconds/operation",
        priority: 2050,
        plugin: "proc",
        switch: on_demand("i/o time for all disks"),
        device_option: "i/o time",
        dims: &[
            dim("reads")
                .scale(1, 1000)
                .absolute(|d| milliseconds(d.await_ms.map(|m| m.0))),
            dim("writes")
                .scale(-1, 1000)
                .absolute(|d| milliseconds(d.await_ms.map(|m| m.1))),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "disk_avgsz",
        id: "{}",
        context: "disk.avgsz",
        family: "io",
        title: "Average Completed I/O Operation Bandwidth",
        units: "KiB/operation",
        priority: 2060,
        plugin: "proc",
        switch: on_demand("bandwidth for all disks"),
        device_option: "bandwidth",
        dims: &[
            dim("reads")
                .scale(1, 1024)
                .absolute(|d| first(d.average_bytes)),
            dim("writes")
                .scale(-1, 1024)
                .absolute(|d| second(d.average_bytes)),
        ],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "disk_svctm",
        id: "{}",
        context: "disk.svctm",
        family: "latency",
        title: "Average Service Time",
        units: "milliseconds/operation",
        priority: 2070,
        plugin: "proc",
        switch: on_demand("utilization percentage for all disks"),
        device_option: "utilization percentage",
        dims: &[dim("svctm")
            .scale(1, 1000)
            .absolute(|d| milliseconds(d.service_ms))],
        ..ChartDef::LINE
    },
];

/// All disks together.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemIo {
    pub read_bytes: u64,
    pub written_bytes: u64,
}

pub static SYSTEM_IO: [ChartDef<SystemIo>; 1] = [ChartDef {
    type_id: "system",
    id: "io",
    family: "disk",
    title: "Disk I/O",
    units: "KiB/s",
    priority: 150,
    plugin: "proc",
    dims: &[
        dim("in")
            .named("reads")
            .scale(1, 1024)
            .incremental(|s| s.read_bytes.into()),
        dim("out")
            .named("writes")
            .scale(-1, 1024)
            .incremental(|s| s.written_bytes.into()),
    ],
    ..ChartDef::AREA
}];

/// In bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    pub free: u64,
    pub used: u64,
    /// Windows has neither of these.
    pub cached: Option<u64>,
    pub buffers: Option<u64>,
    /// Old kernels do not say.
    pub available: Option<u64>,
}

pub static MEMORY: [ChartDef<Memory>; 2] = [
    ChartDef {
        type_id: "system",
        id: "ram",
        family: "ram",
        title: "System RAM",
        units: "MiB",
        priority: 200,
        switch: Switch::YesNo("system ram", true),
        dims: &[
            dim("free").scale(1, MIB).absolute(|m| m.free.into()),
            dim("used").scale(1, MIB).absolute(|m| m.used.into()),
            dim("cached")
                .scale(1, MIB)
                .absolute(|m| Value::or_absent(m.cached)),
            dim("buffers")
                .scale(1, MIB)
                .absolute(|m| Value::or_absent(m.buffers)),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "mem",
        id: "available",
        family: "overview",
        title: "Available RAM for applications",
        units: "MiB",
        priority: 1010,
        switch: Switch::YesNo("system ram", true),
        dims: &[dim("avail")
            .scale(1, MIB)
            .absolute(|m| Value::or_absent(m.available))],
        ..ChartDef::AREA
    },
];

/// In bytes. End the chart when the swap is gone.
#[derive(Clone, Copy, Debug, Default)]
pub struct Swap {
    pub free: u64,
    pub used: u64,
}

pub static SWAP: [ChartDef<Swap>; 1] = [ChartDef {
    type_id: "mem",
    id: "swap",
    family: "swap",
    title: "System Swap",
    units: "MiB",
    priority: 1035,
    switch: on_demand("system swap"),
    dims: &[
        dim("free").scale(1, MIB).absolute(|s| s.free.into()),
        dim("used").scale(1, MIB).absolute(|s| s.used.into()),
    ],
    ..ChartDef::STACKED
}];

#[derive(Clone, Copy, Debug, Default)]
pub struct PageFaults {
    pub minor: u64,
    pub major: u64,
}

pub static PAGE_FAULTS: [ChartDef<PageFaults>; 1] = [ChartDef {
    type_id: "mem",
    id: "pgfaults",
    family: "page faults",
    title: "Memory Page Faults",
    units: "faults/s",
    priority: 1050,
    switch: Switch::YesNo("memory page faults", true),
    dims: &[
        dim("minor").incremental(|f| f.minor.into()),
        dim("major").scale(-1, 1).incremental(|f| f.major.into()),
    ],
    ..ChartDef::LINE
}];

#[derive(Clone, Copy, Debug, Default)]
pub struct Processes {
    pub interrupts: u64,
    pub context_switches: u64,
    pub running: u64,
    /// Windows does not count them.
    pub blocked: Option<u64>,
}

/// The common charts of `/proc/stat`.
pub static PROCESSES: [ChartDef<Processes>; 3] = [
    ChartDef {
        type_id: "system",
        id: "intr",
        family: "interrupts",
        title: "CPU Interrupts",
        units: "interrupts/s",
        priority: 900,
        switch: Switch::YesNo("cpu interrupts", true),
        dims: &[dim("interrupts").incremental(|p| p.interrupts.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "ctxt",
        family: "processes",
        title: "CPU Context Switches",
        units: "context switches/s",
        priority: 800,
        switch: Switch::YesNo("context switches", true),
        dims: &[dim("switches").incremental(|p| p.context_switches.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "system",
        id: "processes",
        family: "processes",
        title: "System Processes",
        units: "processes",
        priority: 600,
        switch: Switch::YesNo("processes running", true),
        dims: &[
            dim("running").absolute(|p| p.running.into()),
            dim("blocked")
                .scale(-1, 1)
                .absolute(|p| Value::or_absent(p.blocked)),
        ],
        ..ChartDef::LINE
    },
];

pub static SEMAPHORES: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "ipc_semaphores",
    family: "ipc semaphores",
    title: "IPC Semaphores",
    units: "semaphores",
    priority: 1203,
    switch: Switch::YesNo("semaphore totals", true),
    dims: &[dim("semaphores").absolute(|n| (*n).into())],
    ..ChartDef::AREA
}];

pub static SEMAPHORE_ARRAYS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "ipc_semaphore_arrays",
    family: "ipc semaphores",
    title: "IPC Semaphore Arrays",
    units: "arrays",
    priority: 1204,
    switch: Switch::YesNo("semaphore totals", true),
    dims: &[dim("arrays").absolute(|n| (*n).into())],
    ..ChartDef::AREA
}];

/// The load of the last 1, 5 and 15 minutes.
pub type Load = [f64; 3];

pub static LOAD: [ChartDef<Load>; 1] = [ChartDef {
    type_id: "system",
    id: "load",
    family: "load",
    title: "System Load Average",
    units: "load",
    priority: 100,
    // the kernels calculate it every 5 seconds
    min_every: 5,
    switch: Switch::YesNo("enable load average", true),
    dims: &[
        dim("load1")
            .scale(1, 1000)
            .absolute(|l: &Load| Value::scaled(l[0], 1000.0)),
        dim("load5")
            .scale(1, 1000)
            .absolute(|l: &Load| Value::scaled(l[1], 1000.0)),
        dim("load15")
            .scale(1, 1000)
            .absolute(|l: &Load| Value::scaled(l[2], 1000.0)),
    ],
    ..ChartDef::LINE
}];

#[derive(Clone, Copy, Debug, Default)]
pub struct ActiveProcesses {
    pub active: u64,
    /// The variable of alerts, where the system has it.
    pub pid_max: Option<u64>,
}

pub static ACTIVE_PROCESSES: [ChartDef<ActiveProcesses>; 1] = [ChartDef {
    type_id: "system",
    id: "active_processes",
    family: "processes",
    title: "System Active Processes",
    units: "processes",
    priority: 750,
    switch: Switch::YesNo("enable total processes", true),
    dims: &[dim("active").absolute(|p: &ActiveProcesses| p.active.into())],
    vars: &[Var {
        name: "pidmax",
        get: |p| p.pid_max.map(|max| max as f64),
    }],
    ..ChartDef::LINE
}];

/// Processes started since the boot.
pub static FORKS: [ChartDef<u64>; 1] = [ChartDef {
    type_id: "system",
    id: "forks",
    family: "processes",
    title: "Started Processes",
    units: "processes/s",
    priority: 700,
    switch: Switch::YesNo("processes started", true),
    dims: &[dim("started").incremental(|n| Value::from(*n))],
    ..ChartDef::LINE
}];

/// The time since the boot, in milliseconds.
pub static UPTIME: [ChartDef<i64>; 1] = [ChartDef {
    type_id: "system",
    id: "uptime",
    family: "uptime",
    title: "System Uptime",
    units: "seconds",
    priority: 1000,
    dims: &[dim("uptime").scale(1, 1000).absolute(|u| Value::from(*u))],
    ..ChartDef::LINE
}];

/// Charts of one property of a power supply. The instance has the name of the supply and a label `device`.
pub const fn power_supply(
    property: &'static str,
    type_id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    dims: &'static [Dim<i64>],
) -> ChartDef<i64> {
    ChartDef {
        type_id,
        id: "{}",
        context,
        family: property,
        title,
        units,
        priority,
        dims,
        ..ChartDef::LINE
    }
}
