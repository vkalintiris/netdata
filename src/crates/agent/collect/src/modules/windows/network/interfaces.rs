// SPDX-License-Identifier: GPL-3.0-or-later
//! The interfaces. Those of `Network Interface` are `real` ones; those which only `Network Adapter` knows, `virtual`.
//! An interface has charts from its first traffic on. `system.net` adds up all real ones.

use std::{sync::Arc, time::Duration};

use nd_collect_framework::perf::{Object, Reader, Row, Snapshot};
use nd_text::pattern::SimplePattern;

use super::{
    super::Env,
    adapters::{self, Adapter},
};
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Failure, Instance, Table, Value, Var, dim,
    network_interfaces::{Row as FunctionRow, Traffic},
};

const COUNTERS: &[&str] = &[
    "Bytes Received/sec",
    "Bytes Sent/sec",
    "Packets Received/sec",
    "Packets Sent/sec",
    "Current Bandwidth",
    "Packets Received Errors",
    "Packets Outbound Errors",
    "Packets Received Discarded",
    "Packets Outbound Discarded",
    "Packets Received Unknown",
    "Output Queue Length",
    "TCP Active RSC Connections",
    "TCP RSC Coalesced Packets/sec",
    "TCP RSC Exceptions/sec",
    "TCP RSC Average Packet Size",
    "Offloaded Connections",
];

static INTERFACE: Object = Object {
    name: "Network Interface",
    counters: COUNTERS,
};
static ADAPTER: Object = Object {
    name: "Network Adapter",
    counters: COUNTERS,
};
pub(super) const OBJECTS: [&Object; 2] = [&INTERFACE, &ADAPTER];

/// A chart of one interface; `{}` is its name.
const fn chart(
    type_id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
) -> ChartDef<Row> {
    ChartDef {
        type_id,
        id: "{}",
        context,
        family: "{}",
        title,
        units,
        priority,
        ..ChartDef::LINE
    }
}

static CHARTS: [ChartDef<Row>; 12] = [
    ChartDef {
        dims: &[
            dim("received")
                .scale(8, 1000)
                .incremental(|i: &Row| i.raw("Bytes Received/sec")),
            dim("sent")
                .scale(-8, 1000)
                .incremental(|i: &Row| i.raw("Bytes Sent/sec")),
        ],
        // kilobits, for the alerts of overflows
        vars: &[Var {
            name: "nic_speed_max",
            get: |i: &Row| {
                i.sample("Current Bandwidth")
                    .map(|bits| bits.value as f64 / 1000.0)
            },
        }],
        kind: ChartDef::<Row>::AREA.kind,
        ..chart("net", "net.net", "Bandwidth", "kilobits/s", 7000)
    },
    ChartDef {
        dims: &[
            dim("received").incremental(|i: &Row| i.raw("Packets Received/sec")),
            dim("sent")
                .scale(-1, 1)
                .incremental(|i: &Row| i.raw("Packets Sent/sec")),
        ],
        ..chart("net_packets", "net.packets", "Packets", "packets/s", 7001)
    },
    ChartDef {
        dims: &[dim("speed")
            .scale(1, 1000)
            .absolute(|i: &Row| i.raw("Current Bandwidth"))],
        ..chart(
            "net_speed",
            "net.speed",
            "Interface Speed",
            "kilobits/s",
            7002,
        )
    },
    ChartDef {
        dims: &[
            dim("inbound").incremental(|i: &Row| i.raw("Packets Received Errors")),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|i: &Row| i.raw("Packets Outbound Errors")),
        ],
        ..chart(
            "net_errors",
            "net.errors",
            "Interface Errors",
            "errors/s",
            7003,
        )
    },
    ChartDef {
        dims: &[
            dim("inbound").incremental(|i: &Row| i.raw("Packets Received Discarded")),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|i: &Row| i.raw("Packets Outbound Discarded")),
        ],
        ..chart("net_drops", "net.drops", "Interface Drops", "drops/s", 7004)
    },
    ChartDef {
        dims: &[dim("inbound").incremental(|i: &Row| i.raw("Packets Received Unknown"))],
        ..chart(
            "net_unknown_protocol_packets",
            "net.unknown_protocol_packets",
            "Packets Received with Unknown Protocol",
            "packets/s",
            7011,
        )
    },
    ChartDef {
        dims: &[dim("length").absolute(|i: &Row| i.raw("Output Queue Length"))],
        ..chart(
            "net_queue_length",
            "net.queue_length",
            "Interface Output Queue Length",
            "packets",
            7005,
        )
    },
    ChartDef {
        dims: &[dim("connections").absolute(|i: &Row| i.raw("TCP Active RSC Connections"))],
        ..chart(
            "net_rsc_connections",
            "net.rsc_connections",
            "Active TCP Connections Offloaded by RSC",
            "connections",
            7006,
        )
    },
    ChartDef {
        dims: &[dim("packets").incremental(|i: &Row| i.raw("TCP RSC Coalesced Packets/sec"))],
        ..chart(
            "net_rsc_packets",
            "net.rsc_packets",
            "TCP RSC Coalesced Packets",
            "packets/s",
            7007,
        )
    },
    ChartDef {
        dims: &[dim("exceptions").incremental(|i: &Row| i.raw("TCP RSC Exceptions/sec"))],
        ..chart(
            "net_rsc_exceptions",
            "net.rsc_exceptions",
            "TCP RSC Exceptions",
            "exceptions/s",
            7008,
        )
    },
    ChartDef {
        dims: &[dim("average").absolute(|i: &Row| i.raw("TCP RSC Average Packet Size"))],
        ..chart(
            "net_rsc_average_packet_size",
            "net.rsc_average_packet_size",
            "TCP RSC Average Packet Size",
            "bytes",
            7009,
        )
    },
    ChartDef {
        dims: &[dim("connections").absolute(|i: &Row| i.raw("Offloaded Connections"))],
        ..chart(
            "net_chimney_connections",
            "net.chimney_connections",
            "Active TCP Connections Offloaded with Chimney",
            "connections",
            7010,
        )
    },
];

/// Bytes of all real interfaces.
#[derive(Default)]
struct Total {
    received: u64,
    sent: u64,
}

static SYSTEM: [ChartDef<Total>; 1] = [ChartDef {
    type_id: "system",
    id: "net",
    context: "system.net",
    family: "network",
    title: "Physical Network Interfaces Aggregated Bandwidth",
    units: "kilobits/s",
    priority: 500,
    dims: &[
        dim("received")
            .scale(8, 1000)
            .incremental(|t: &Total| Value::from(t.received)),
        dim("sent")
            .scale(-8, 1000)
            .incremental(|t: &Total| Value::from(t.sent)),
    ],
    ..ChartDef::AREA
}];

struct Interface {
    name: Arc<str>,
    charts: Charts<Row>,
    /// The user wants no charts and no row of it; it still counts in `system.net`.
    is_disabled: bool,
    has_charts: bool,
    traffic: Arc<Traffic>,
    /// Of the charts, when `traffic` was taken.
    generation: u32,
}

impl Device for Interface {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Interface {
    fn update(&mut self, cx: &Cx<'_>, row: &Row) {
        if self.is_disabled {
            return;
        }
        let moved = |counter| row.sample(counter).map(|bytes| bytes.value);
        let traffic = (moved("Bytes Received/sec"), moved("Bytes Sent/sec"));
        // one that never moved a byte is not worth its charts
        self.has_charts |=
            matches!(traffic, (Some(received), Some(sent)) if received != 0 || sent != 0);
        if !self.has_charts {
            return;
        }
        if row.is_new() {
            self.charts.restart_rates();
        }
        self.charts.update(cx, row);
        if self.generation != self.charts.generation() {
            self.generation = self.charts.generation();
            let reading = |context, dimension| self.charts.reading(context, dimension);
            self.traffic = Arc::new(Traffic {
                received: reading("net.net", "received"),
                sent: reading("net.net", "sent"),
                packets_received: reading("net.packets", "received"),
                packets_sent: reading("net.packets", "sent"),
                drops_inbound: reading("net.drops", "inbound"),
                drops_outbound: reading("net.drops", "outbound"),
                speed: reading("net.speed", "speed"),
                ..Traffic::default()
            });
        }
    }
}

/// The interfaces of one of the two objects.
struct Kind {
    reader: Reader,
    interfaces: Devices<String, Interface>,
    /// The type in the Function and in the labels of the charts.
    function_type: &'static str,
    label: &'static str,
    /// The object was there at the last read.
    is_there: bool,
}

impl Kind {
    fn new(object: &'static Object, function_type: &'static str, label: &'static str) -> Self {
        Self {
            reader: Reader::new(object),
            interfaces: Devices::default(),
            function_type,
            label,
            is_there: false,
        }
    }

    /// Adds its rows of the Function.
    fn rows(&self, adapters: &[Adapter], into: &mut Vec<FunctionRow>) {
        for (_, interface) in self.interfaces.iter() {
            if interface.is_disabled {
                continue;
            }
            let adapter = adapters::find(adapters, &interface.name);
            into.push(FunctionRow {
                name: interface.name.clone(),
                kind: self.function_type,
                in_container: false,
                // C has no source for these, and no column of Windows shows them
                carrier: "",
                operstate: adapter.map_or("", |a| adapters::oper_state(a.oper_status)),
                duplex: "",
                speed: None,
                mtu: adapter.map(|a| a.mtu.into()),
                traffic: if self.is_there {
                    interface.traffic.clone()
                } else {
                    Arc::default()
                },
                friendly_name: adapter
                    .map(|a| a.friendly_name.as_str())
                    .filter(|name| !name.is_empty())
                    .map(Arc::from),
            });
        }
    }
}

/// What the two kinds share.
struct Rules {
    table: Table<Row>,
    /// Names whose charts and rows the user does not want.
    disabled: SimplePattern,
}

impl Rules {
    /// Shows the interfaces of `rows`, but those that `is_elsewhere` names. Returns whether one of them is new.
    fn update(
        &self,
        cx: &Cx<'_>,
        interfaces: &mut Devices<String, Interface>,
        label: &str,
        rows: &[Row],
        is_elsewhere: impl Fn(&str) -> bool,
    ) -> Result<bool, Failure> {
        interfaces.scan(|interfaces| {
            let mut has_new = false;
            let wanted =
                |row: &&Row| !row.is_total() && row.nth() == 0 && !is_elsewhere(row.name());
            for row in rows.iter().filter(wanted) {
                has_new |= row.is_new();
                let name = row.name();
                let new = || {
                    let instance = Instance::new(name)
                        .label("device", name)
                        .label("interface_type", label);
                    Interface {
                        name: name.into(),
                        charts: self.table.charts(instance),
                        is_disabled: self.disabled.matches(name),
                        has_charts: false,
                        traffic: Arc::default(),
                        generation: 0,
                    }
                };
                interfaces.visit(name, new).update(cx, row);
            }
            Ok(has_new)
        })
    }
}

pub(super) struct Interfaces {
    env: Env,
    rules: Rules,
    real: Kind,
    virtual_ones: Kind,
    system: Charts<Total>,
    /// How many rows the real ones had, without `_Total`.
    real_rows: usize,
    source: adapters::Source,
    adapters: Vec<Adapter>,
    /// The uptime at which the adapters are asked again.
    ask_at: Duration,
    /// The memory of the rows of the Function.
    rows: Vec<FunctionRow>,
}

/// Between two questions for the state of the adapters.
const ASK_EVERY: Duration = Duration::from_secs(10);

impl Interfaces {
    pub fn new(env: &Env, source: adapters::Source) -> Self {
        let disabled = env
            .options()
            .text("disable by default interfaces matching", "");
        let rules = Rules {
            table: env.table(&CHARTS),
            disabled: SimplePattern::words(&disabled),
        };
        Self {
            env: env.clone(),
            rules,
            real: Kind::new(&INTERFACE, "physical", "real"),
            virtual_ones: Kind::new(&ADAPTER, "virtual", "virtual"),
            system: env.table(&SYSTEM).charts(Instance::default()),
            real_rows: 0,
            source,
            adapters: Vec::new(),
            ask_at: Duration::ZERO,
            rows: Vec::new(),
        }
    }

    pub fn collect(&mut self, cx: &Cx<'_>, snapshot: &Snapshot<'_>) -> Result<(), Failure> {
        let mut has_new = false;
        // without an object its charts stay and get a gap
        let kind = &mut self.real;
        let rows = kind.reader.read(snapshot)?;
        kind.is_there = rows.is_some();
        if let Some(rows) = rows {
            add_up(&mut self.system, &mut self.real_rows, cx, rows);
            has_new |= self
                .rules
                .update(cx, &mut kind.interfaces, kind.label, rows, |_| false)?;
        }
        let kind = &mut self.virtual_ones;
        let rows = kind.reader.read(snapshot)?;
        kind.is_there = rows.is_some();
        if let Some(rows) = rows {
            let real = &self.real.interfaces;
            // one that has both names is shown once
            let is_real = |name: &str| real.iter().any(|(known, _)| known == name);
            has_new |= self
                .rules
                .update(cx, &mut kind.interfaces, kind.label, rows, is_real)?;
        }
        self.publish(cx, has_new);
        Ok(())
    }

    fn publish(&mut self, cx: &Cx<'_>, has_new: bool) {
        if has_new || cx.tick.uptime >= self.ask_at {
            self.ask_at = cx.tick.uptime + ASK_EVERY;
            match (self.source)() {
                Ok(adapters) => self.adapters = adapters,
                // the last answer is better than none
                Err(error) => tracing::warn!("cannot list the network adapters: {error}"),
            }
        }
        self.rows.clear();
        self.real.rows(&self.adapters, &mut self.rows);
        self.virtual_ones.rows(&self.adapters, &mut self.rows);
        self.env.shared().network_interfaces.publish(&mut self.rows);
    }
}

/// `system.net`: the bytes of all real interfaces, also of those without charts.
fn add_up(system: &mut Charts<Total>, known: &mut usize, cx: &Cx<'_>, rows: &[Row]) {
    let mut total = Total::default();
    let (mut count, mut has_new) = (0, false);
    for row in rows.iter().filter(|row| !row.is_total()) {
        count += 1;
        has_new |= row.is_new();
        if let (Some(received), Some(sent)) = (
            row.sample("Bytes Received/sec"),
            row.sample("Bytes Sent/sec"),
        ) {
            total.received = total.received.wrapping_add(received.value);
            total.sent = total.sent.wrapping_add(sent.value);
        }
    }
    // the sum of another set of interfaces differs by what they moved before, which is no traffic
    if has_new || count != *known {
        system.restart_rates();
    }
    *known = count;
    system.update(cx, &total);
}
