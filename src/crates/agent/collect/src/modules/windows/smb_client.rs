// SPDX-License-Identifier: GPL-3.0-or-later
//! The shares of other machines that this one uses over SMB.

use nd_collect_framework::perf::{Object, Query, Reader, Row};
use twox_hash::XxHash3_64;

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

pub(super) const MODULE: ModuleDef = windows_module::<SmbClient>("PerflibSMBClient");

/// Reads without the object after which no share is left. Without a connection Windows may not have it, and a single read
/// without it says little.
const MISSES: u32 = 12;

static SHARES: Object = Object {
    name: "SMB Client Shares",
    counters: &[
        "Read Bytes/sec",
        "Write Bytes/sec",
        "Read Requests/sec",
        "Write Requests/sec",
        "Metadata Requests/sec",
        "Read Bytes transmitted via SMB Direct/sec",
        "Write Bytes transmitted via SMB Direct/sec",
        "Read Requests transmitted via SMB Direct/sec",
        "Write Requests transmitted via SMB Direct/sec",
        "Turbo I/O Reads/sec",
        "Turbo I/O Writes/sec",
        "Credit Stalls/sec",
        "Current Data Queue Length",
        "Avg. Read Queue Length",
        "Avg. Write Queue Length",
        "Avg. sec/Read",
        "Avg. sec/Write",
        "Avg. sec/Data Request",
    ],
};

/// Windows adds up the lengths of the queue in ticks of 100 ns.
const TICKS: i32 = 10_000_000;

const LATENCIES: [&str; 3] = ["Avg. sec/Read", "Avg. sec/Write", "Avg. sec/Data Request"];

/// Microseconds. The three are shown together or not at all.
fn latency(row: &Row, counter: &str) -> Value {
    if LATENCIES.iter().any(|name| row.value(name).is_none()) {
        return Value::Gap;
    }
    row.scaled(counter, 1_000_000.0)
}

const CHART: ChartDef<Row> = ChartDef {
    type_id: "smb",
    family: "client shares",
    ..ChartDef::LINE
};
const AREA: ChartDef<Row> = ChartDef {
    type_id: "smb",
    family: "client shares",
    ..ChartDef::AREA
};

static CHARTS: [ChartDef<Row>; 9] = [
    ChartDef {
        id: "smb_client_{}_traffic",
        context: "smb.client_share_traffic",
        title: "SMB client share traffic",
        units: "bytes/s",
        priority: 21323,
        dims: &[
            dim("read").incremental(|r: &Row| r.raw("Read Bytes/sec")),
            dim("write")
                .scale(-1, 1)
                .incremental(|r: &Row| r.raw("Write Bytes/sec")),
        ],
        ..AREA
    },
    ChartDef {
        id: "smb_client_{}_requests",
        context: "smb.client_share_requests",
        title: "SMB client share requests",
        units: "requests/s",
        priority: 21324,
        dims: &[
            dim("read").incremental(|r: &Row| r.raw("Read Requests/sec")),
            dim("write").incremental(|r: &Row| r.raw("Write Requests/sec")),
            dim("metadata").incremental(|r: &Row| r.raw("Metadata Requests/sec")),
        ],
        ..CHART
    },
    ChartDef {
        id: "smb_client_{}_smbdirect_traffic",
        context: "smb.client_share_smbdirect_traffic",
        title: "SMB client share traffic via SMB Direct",
        units: "bytes/s",
        priority: 21325,
        dims: &[
            dim("read").incremental(|r: &Row| r.raw("Read Bytes transmitted via SMB Direct/sec")),
            dim("write")
                .scale(-1, 1)
                .incremental(|r: &Row| r.raw("Write Bytes transmitted via SMB Direct/sec")),
        ],
        ..AREA
    },
    ChartDef {
        id: "smb_client_{}_smbdirect_requests",
        context: "smb.client_share_smbdirect_requests",
        title: "SMB client share requests via SMB Direct",
        units: "requests/s",
        priority: 21326,
        dims: &[
            dim("read")
                .incremental(|r: &Row| r.raw("Read Requests transmitted via SMB Direct/sec")),
            dim("write")
                .incremental(|r: &Row| r.raw("Write Requests transmitted via SMB Direct/sec")),
        ],
        ..CHART
    },
    ChartDef {
        id: "smb_client_{}_turbo_io",
        context: "smb.client_share_turbo_io",
        title: "SMB client share Turbo I/O requests",
        units: "requests/s",
        priority: 21327,
        dims: &[
            dim("read").incremental(|r: &Row| r.raw("Turbo I/O Reads/sec")),
            dim("write").incremental(|r: &Row| r.raw("Turbo I/O Writes/sec")),
        ],
        ..CHART
    },
    ChartDef {
        id: "smb_client_{}_credit_stalls",
        context: "smb.client_share_credit_stalls",
        title: "SMB client share requests delayed by insufficient credits",
        units: "stalls/s",
        priority: 21328,
        dims: &[dim("stalls").incremental(|r: &Row| r.raw("Credit Stalls/sec"))],
        ..CHART
    },
    ChartDef {
        id: "smb_client_{}_outstanding_requests",
        context: "smb.client_share_outstanding_requests",
        title: "SMB client share outstanding requests",
        units: "requests",
        priority: 21329,
        dims: &[dim("outstanding").absolute(|r: &Row| r.raw("Current Data Queue Length"))],
        ..CHART
    },
    ChartDef {
        id: "smb_client_{}_avg_queue_length",
        context: "smb.client_share_avg_queue_length",
        title: "SMB client share average queue length",
        units: "requests",
        priority: 21330,
        dims: &[
            dim("read")
                .scale(1, TICKS)
                .incremental(|r: &Row| r.raw("Avg. Read Queue Length")),
            dim("write")
                .scale(1, TICKS)
                .incremental(|r: &Row| r.raw("Avg. Write Queue Length")),
        ],
        ..CHART
    },
    ChartDef {
        id: "smb_client_{}_latency",
        context: "smb.client_share_latency",
        title: "SMB client share average request latency",
        units: "milliseconds",
        priority: 21331,
        dims: &[
            dim("read")
                .scale(1, 1000)
                .absolute(|r: &Row| latency(r, "Avg. sec/Read")),
            dim("write")
                .scale(1, 1000)
                .absolute(|r: &Row| latency(r, "Avg. sec/Write")),
            dim("data")
                .scale(1, 1000)
                .absolute(|r: &Row| latency(r, "Avg. sec/Data Request")),
        ],
        ..CHART
    },
];

/// The server and the share of an instance such as `\server\share`.
fn parts(instance: &str) -> Option<(&str, &str)> {
    let mut parts = instance.split('\\').filter(|part| !part.is_empty());
    let pair = (parts.next()?, parts.next()?);
    parts.next().is_none().then_some(pair)
}

/// The id has a part of the hash of the instance, as `C$` and `C_` would have the same charts otherwise.
fn instance(name: &str, server: &str, share: &str) -> Instance {
    let hash = XxHash3_64::oneshot(name.as_bytes()) as u32;
    Instance::new(format!("{server}_{share}_{hash:08x}"))
        .sanitized()
        .label("server", server)
        .label("share", share)
}

struct SmbClient {
    query: Query,
    reader: Reader,
    table: Table<Row>,
    shares: Devices<String, Charts<Row>>,
    misses: u32,
    has_odd_name: bool,
}

impl Collector for SmbClient {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&SHARES]),
            reader: Reader::new(&SHARES),
            table: env.table(&CHARTS),
            shares: Devices::default(),
            misses: 0,
            has_odd_name: false,
        }))
    }
}

impl Module for SmbClient {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            query,
            reader,
            table,
            shares,
            misses,
            has_odd_name,
        } = self;
        let snapshot = query.read(cx.tick.uptime)?;
        let rows = match reader.read(&snapshot)? {
            Some(rows) => rows,
            None => {
                *misses = misses.saturating_add(1);
                // until then the charts get gaps
                if *misses < MISSES {
                    return Ok(());
                }
                &[]
            }
        };
        if !rows.is_empty() {
            *misses = 0;
        }
        shares.scan(|shares| {
            for row in rows.iter().filter(|row| !row.is_total() && row.nth() == 0) {
                let name = row.name();
                let Some((server, share)) = parts(name) else {
                    if !std::mem::replace(has_odd_name, true) {
                        tracing::warn!(
                            "the SMB share '{name}' is left out: not a server and a share"
                        );
                    }
                    continue;
                };
                let new = || table.charts(instance(name, server, share));
                let charts = shares.visit(name, new);
                if row.is_new() {
                    charts.restart_rates();
                }
                charts.update(cx, row);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::{CounterType, FakeObject};

    use super::*;
    use crate::modules::windows::Rig;

    /// `reads` is the number of each counter; the times and the counts of the averages go with it.
    fn shares(instances: &[&str], reads: u64) -> FakeObject {
        let object =
            SHARES
                .counters
                .iter()
                .fold(FakeObject::new("SMB Client Shares"), |object, name| {
                    if LATENCIES.contains(name) {
                        object
                            .counter(name, CounterType::AVERAGE_TIMER)
                            .counter(&format!("{name} Base"), CounterType::AVERAGE_BASE)
                    } else {
                        object.counter(name, CounterType::LARGE_RAWCOUNT)
                    }
                });
        instances.iter().fold(object, |object, name| {
            let values: Vec<u64> = SHARES
                .counters
                .iter()
                .enumerate()
                .flat_map(|(at, counter)| {
                    let value = reads * (at as u64 + 1);
                    if LATENCIES.contains(counter) {
                        // 20 ms for each operation, with a clock of 10 MHz
                        vec![reads * 200_000, reads]
                    } else {
                        vec![value]
                    }
                })
                .collect();
            object.instance(name, &values)
        })
    }

    const FIRST: &str = "smb.smb_client_host_C__";

    #[test]
    fn each_counter_makes_its_dimension() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        machine.set([shares(&[r"\host\C$", "_Total", "odd"], 1)]);
        rig.collect().unwrap();
        // the averages need two reads
        assert_eq!(rig.recorder.live().len(), 8);
        machine.set([shares(&[r"\host\C$", "_Total", "odd"], 3)]);
        rig.after(1).unwrap();
        let live = rig.recorder.live();
        assert_eq!(live.len(), 9, "{live:?}");
        assert!(live.iter().all(|id| id.starts_with(FIRST)), "{live:?}");

        let hash = XxHash3_64::oneshot(br"\host\C$") as u32;
        let chart = |suffix: &str| {
            let id = format!("{FIRST}{hash:08x}{suffix}");
            let chart = rig.recorder.chart(&id);
            chart.unwrap_or_else(|| panic!("{id}: {live:?}"))
        };
        let value = |suffix, dimension| chart(suffix).value(dimension).unwrap();
        assert_eq!(value("_traffic", "read"), 3);
        assert_eq!(value("_traffic", "write"), 6);
        assert_eq!(value("_requests", "metadata"), 15);
        assert_eq!(value("_smbdirect_traffic", "write"), 21);
        assert_eq!(value("_smbdirect_requests", "read"), 24);
        assert_eq!(value("_turbo_io", "write"), 33);
        assert_eq!(value("_credit_stalls", "stalls"), 36);
        assert_eq!(value("_outstanding_requests", "outstanding"), 39);
        assert_eq!(value("_avg_queue_length", "write"), 45);
        assert_eq!(value("_latency", "data"), 20_000);
    }

    #[test]
    fn a_missing_object_ends_the_shares_only_after_a_while() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        let machine = rig.setup.shared.machine.clone();
        machine.set([shares(&[r"\host\C$", r"\host\D$"], 1)]);
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live().len(), 16);
        machine.set([shares(&[r"\host\C$"], 2)]);
        rig.after(1).unwrap();
        assert_eq!(rig.recorder.live().len(), 9);

        machine.set([]);
        for _ in 1..MISSES {
            rig.after(1).unwrap();
        }
        assert_eq!(rig.recorder.live().len(), 9);
        rig.after(1).unwrap();
        assert!(rig.recorder.live().is_empty());
    }

    #[test]
    fn an_instance_is_a_server_and_a_share() {
        assert_eq!(parts(r"\\srv\data"), Some(("srv", "data")));
        for odd in ["", r"\srv", r"\a\b\c", "_Total"] {
            assert_eq!(parts(odd), None, "{odd}");
        }
    }
}
