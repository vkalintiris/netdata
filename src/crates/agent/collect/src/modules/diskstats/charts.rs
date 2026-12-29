// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of a disk that only Linux has. Those that every system has are in [`crate::common`].

use crate::{ChartDef, Value, dim};

const SECTOR: i32 = 512;

/// The discard, flush, merge and backlog charts. A field is None when the kernel does not have it, or an option switches its
/// chart off.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Extra {
    pub discarded_sectors: Option<u64>,
    pub discards: Option<u64>,
    pub flushes: Option<u64>,
    pub backlog_ms: Option<u64>,
    /// Reads and writes.
    pub merged: Option<(u64, u64)>,
    pub merged_discards: Option<u64>,
    pub discard_ms: Option<u64>,
    pub flush_ms: Option<u64>,
    /// These need two samples.
    pub discard_await_ms: Option<f64>,
    pub flush_await_ms: Option<f64>,
    pub discard_average_sectors: Option<u64>,
}

fn milliseconds(value: Option<f64>) -> Value {
    value.map_or(Value::Absent, |value| Value::scaled(value, 1000.0))
}

const CHART: ChartDef<Extra> = ChartDef {
    id: "{}",
    family: "{}",
    ..ChartDef::LINE
};

pub(super) static EXTRA: [ChartDef<Extra>; 8] = [
    ChartDef {
        type_id: "disk_ext",
        context: "disk_ext.io",
        title: "Amount of Discarded Data",
        units: "KiB/s",
        priority: 2001,
        kind: nd_base::ChartType::Area,
        dims: &[dim("discards")
            .scale(SECTOR, 1024)
            .incremental(|e: &Extra| Value::or_absent(e.discarded_sectors))],
        ..CHART
    },
    ChartDef {
        type_id: "disk_ext_ops",
        context: "disk_ext.ops",
        title: "Disk Completed Extended I/O Operations",
        units: "operations/s",
        priority: 2011,
        dims: &[
            dim("discards").incremental(|e: &Extra| Value::or_absent(e.discards)),
            dim("flushes").incremental(|e: &Extra| Value::or_absent(e.flushes)),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_backlog",
        context: "disk.backlog",
        title: "Disk Backlog",
        units: "milliseconds",
        priority: 2020,
        kind: nd_base::ChartType::Area,
        dims: &[dim("backlog").incremental(|e: &Extra| Value::or_absent(e.backlog_ms))],
        ..CHART
    },
    ChartDef {
        type_id: "disk_mops",
        context: "disk.mops",
        title: "Disk Merged Operations",
        units: "merged operations/s",
        priority: 2080,
        dims: &[
            dim("reads").incremental(|e: &Extra| Value::or_absent(e.merged.map(|m| m.0))),
            dim("writes")
                .scale(-1, 1)
                .incremental(|e: &Extra| Value::or_absent(e.merged.map(|m| m.1))),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_ext_mops",
        context: "disk_ext.mops",
        title: "Disk Merged Discard Operations",
        units: "merged operations/s",
        priority: 2081,
        dims: &[dim("discards").incremental(|e: &Extra| Value::or_absent(e.merged_discards))],
        ..CHART
    },
    ChartDef {
        type_id: "disk_ext_iotime",
        context: "disk_ext.iotime",
        title: "Disk Total I/O Time for Extended Operations",
        units: "milliseconds/s",
        priority: 2091,
        dims: &[
            dim("discards").incremental(|e: &Extra| Value::or_absent(e.discard_ms)),
            dim("flushes").incremental(|e: &Extra| Value::or_absent(e.flush_ms)),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_ext_await",
        context: "disk_ext.await",
        title: "Average Completed Extended I/O Operation Time",
        units: "milliseconds/operation",
        priority: 2051,
        dims: &[
            dim("discards")
                .scale(1, 1000)
                .absolute(|e: &Extra| milliseconds(e.discard_await_ms)),
            dim("flushes")
                .scale(1, 1000)
                .absolute(|e: &Extra| milliseconds(e.flush_await_ms)),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_ext_avgsz",
        context: "disk_ext.avgsz",
        title: "Average Amount of Discarded Data",
        units: "KiB/operation",
        priority: 2060,
        kind: nd_base::ChartType::Area,
        dims: &[dim("discards")
            .scale(SECTOR, 1024)
            .absolute(|e: &Extra| Value::or_absent(e.discard_average_sectors))],
        ..CHART
    },
];
