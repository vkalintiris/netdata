// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts, as data. Who writes them to Netdata decides how.

/// The module name of every chart.
pub const MODULE: &str = "jvm";

#[derive(Debug, PartialEq, Eq)]
pub struct Dimension {
    pub name: &'static str,
    /// The algorithm: `incremental` if set, else `absolute`. The multiplier is always 1.
    pub incremental: bool,
    pub divisor: u32,
}

/// A line chart. Its context is `jvm.<name>`.
#[derive(Debug, PartialEq, Eq)]
pub struct ChartDef {
    pub name: &'static str,
    pub context: &'static str,
    pub title: &'static str,
    pub units: &'static str,
    pub family: &'static str,
    pub priority: u32,
    pub dimensions: &'static [Dimension],
}

const fn gauge(name: &'static str) -> Dimension {
    Dimension {
        name,
        incremental: false,
        divisor: 1,
    }
}

const fn counter(name: &'static str) -> Dimension {
    Dimension {
        name,
        incremental: true,
        divisor: 1,
    }
}

macro_rules! chart {
    ($name:literal, $title:literal, $units:literal, $family:literal, $priority:literal, $dimensions:expr) => {
        ChartDef {
            name: $name,
            context: concat!("jvm.", $name),
            title: $title,
            units: $units,
            family: $family,
            priority: $priority,
            dimensions: $dimensions,
        }
    };
}

/// One instance of each of these for every JVM.
pub static HEAP: ChartDef = chart!(
    "heap_used",
    "Estimated JVM heap used",
    "bytes",
    "runtime",
    91000,
    &[gauge("estimated")]
);
pub static COLLECTIONS: ChartDef = chart!(
    "collections",
    "JVM garbage collections",
    "collections/s",
    "runtime",
    91001,
    &[counter("young"), counter("full")]
);
pub static PHASES: ChartDef = chart!(
    "g1_concurrent_phases",
    "G1 concurrent phases",
    "phases/s",
    "runtime",
    91002,
    &[counter("phases")]
);
pub static THREADS: ChartDef = chart!(
    "platform_threads",
    "Live JVM platform threads",
    "threads",
    "runtime",
    91003,
    &[gauge("live")]
);
pub static CLASSES: ChartDef = chart!(
    "classes_loaded",
    "Total JVM classes loaded",
    "classes",
    "runtime",
    91004,
    &[gauge("loaded")]
);
/// Seconds since boot: a Unix time would lose the digits that tell two restarts apart.
pub static STARTED: ChartDef = chart!(
    "process_start_time",
    "JVM process start time since host boot",
    "seconds",
    "runtime",
    91005,
    &[Dimension {
        name: "started",
        incremental: false,
        divisor: 1000
    }]
);

/// The order of the per-JVM charts, which is also the order of their bits.
pub static PER_JVM: [&ChartDef; 6] = [&HEAP, &COLLECTIONS, &PHASES, &THREADS, &CLASSES, &STARTED];

/// One instance of these for the host.
pub static DISCOVERY: ChartDef = chart!(
    "discovery",
    "JVM discovery",
    "state",
    "coverage",
    91100,
    &[
        gauge("complete"),
        gauge("partial"),
        gauge("failed"),
        gauge("clipped")
    ]
);
pub static READER: ChartDef = chart!(
    "reader",
    "JVM reader",
    "state",
    "coverage",
    91101,
    &[
        gauge("offline"),
        gauge("online"),
        gauge("lost"),
        gauge("incompatible"),
        gauge("stopped")
    ]
);
pub static OMISSIONS: ChartDef = chart!(
    "omissions",
    "JVM monitoring omissions",
    "omissions",
    "coverage",
    91102,
    &[gauge("capacity"), gauge("admission"), gauge("output")]
);
pub static COVERAGE: ChartDef = chart!(
    "coverage",
    "Detected JVMs",
    "JVMs",
    "coverage",
    91103,
    &[
        gauge("complete"),
        gauge("partial"),
        gauge("unavailable"),
        gauge("waiting"),
        gauge("excluded"),
        gauge("expired")
    ]
);
pub static FAILURES: ChartDef = chart!(
    "reader_failures",
    "JVM reader failures since plugin start",
    "failures",
    "coverage",
    91104,
    &[
        gauge("timeouts"),
        gauge("exits"),
        gauge("invalid_replies"),
        gauge("startup"),
        gauge("transport")
    ]
);
