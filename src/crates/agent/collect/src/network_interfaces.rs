// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `network-interfaces`: what the module of the interfaces last saw, as a table. Each system answers with
//! the columns that C has there: a [`Layout`] says which they are.

use std::sync::{Arc, Mutex};

use nd_functions::{Access, Definition, HostFunctions, Origin, Reply, local, status};
use nd_text::{
    JsonOptions, JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, add_field, finalize_with_expiry, table_begin,
    },
};

use crate::{Reading, Setup};

const NAME: &str = "network-interfaces";

/// The stored rates of one interface, from its own side: in a container, "received" is what the container received.
#[derive(Default)]
pub(crate) struct Traffic {
    /// Kilobits per second.
    pub received: Reading,
    pub sent: Reading,
    /// Packets per second.
    pub packets_received: Reading,
    pub packets_sent: Reading,
    pub multicast: Reading,
    pub drops_inbound: Reading,
    pub drops_outbound: Reading,
    /// Kilobits per second; Windows reads the speed of the link from its chart.
    pub speed: Reading,
}

pub(crate) struct Row {
    pub name: Arc<str>,
    /// `physical`, `virtual` or `unknown`.
    pub kind: &'static str,
    pub in_container: bool,
    /// `up`, `down` or `unknown`.
    pub carrier: &'static str,
    pub operstate: &'static str,
    pub duplex: &'static str,
    /// Megabits per second.
    pub speed: Option<u64>,
    pub mtu: Option<u64>,
    pub traffic: Arc<Traffic>,
    /// The name that the user of Windows sees and can change.
    pub friendly_name: Option<Arc<str>>,
}

/// The interfaces that the Function shows.
pub struct NetworkInterfaces {
    rows: Mutex<Vec<Row>>,
    layout: &'static Layout,
}

impl Default for NetworkInterfaces {
    /// With the columns of Linux and FreeBSD.
    fn default() -> Self {
        Self::with(&UNIX)
    }
}

/// What a column holds of a row.
#[derive(Clone, Copy)]
enum Cell {
    Name,
    Kind,
    Owner,
    Carrier,
    /// Null when empty.
    OperState,
    Duplex,
    FriendlyName,
    /// [`Row::speed`].
    Speed,
    /// [`Traffic::speed`].
    StoredSpeed,
    Mtu,
    Rate(usize),
    /// Nothing tells it.
    Null,
    RowOptions,
}

/// How the dashboard shows a column.
#[derive(Clone, Copy)]
enum Look {
    Text {
        visible: bool,
        sticky: bool,
        unique: bool,
    },
    /// A number of the hidden kind of Linux, by which rows are filtered.
    Size(&'static str),
    /// A number that is shown.
    Number(&'static str),
    Bar {
        units: &'static str,
        visible: bool,
    },
    RowOptions,
}

#[derive(Clone, Copy)]
struct Column {
    key: &'static str,
    name: &'static str,
    cell: Cell,
    look: Look,
}

/// The answer of one system: C's columns, in C's order.
struct Layout {
    help: &'static str,
    access: Access,
    /// None: that of the host.
    update_every: Option<u32>,
    columns: &'static [Column],
    /// The charts over the rows, with their two columns.
    charts: &'static [(&'static str, [&'static str; 2])],
    /// The columns by which the chart `Traffic` is shown at first.
    default_charts: &'static [&'static str],
    group_by: &'static [&'static str],
    /// A row whose drops are not known has no severity; else it is `normal`.
    severity_needs_drops: bool,
}

const fn column(key: &'static str, name: &'static str, cell: Cell, look: Look) -> Column {
    Column {
        key,
        name,
        cell,
        look,
    }
}
const SHOWN: Look = Look::Text {
    visible: true,
    sticky: false,
    unique: true,
};
const HIDDEN: Look = Look::Text {
    visible: false,
    sticky: false,
    unique: true,
};
const FIRST: Look = Look::Text {
    visible: true,
    sticky: true,
    unique: true,
};
const fn bar(units: &'static str, visible: bool) -> Look {
    Look::Bar { units, visible }
}

/// The rates of a row.
const RATES: usize = 8;
/// Their maxima, and after them that of the speed.
const MAXIMA: usize = RATES + 1;

static UNIX: Layout = Layout {
    help: "Shows real-time network interface performance including traffic rates, packet counts, drops, and link status.",
    access: Access::ANY,
    update_every: None,
    columns: &[
        column("Interface", "Network Interface Name", Cell::Name, FIRST),
        column("Type", "Network Interface Type", Cell::Kind, SHOWN),
        column(
            "UsedBy",
            "Indicates whether the network interface is used by a cgroup or by the host system",
            Cell::Owner,
            SHOWN,
        ),
        column("PhState", "Current Physical State", Cell::Carrier, SHOWN),
        column(
            "OpState",
            "Current Operational State",
            Cell::OperState,
            HIDDEN,
        ),
        column("Duplex", "Current Duplex Mode", Cell::Duplex, HIDDEN),
        column(
            "Speed",
            "Current Link Speed",
            Cell::Speed,
            Look::Size("Mbit"),
        ),
        column(
            "MTU",
            "Maximum Transmission Unit",
            Cell::Mtu,
            Look::Size("Octets"),
        ),
        column("In", "Traffic Received", Cell::Rate(0), bar("Mbit", true)),
        column("Out", "Traffic Sent", Cell::Rate(1), bar("Mbit", true)),
        column(
            "Total",
            "Traffic Received and Sent",
            Cell::Rate(2),
            bar("Mbit", false),
        ),
        column(
            "PktsIn",
            "Received Packets",
            Cell::Rate(3),
            bar("Kpps", true),
        ),
        column("PktsOut", "Sent Packets", Cell::Rate(4), bar("Kpps", true)),
        column(
            "McastIn",
            "Multicast Received Packets",
            Cell::Rate(5),
            bar("Kpps", false),
        ),
        column(
            "DropsIn",
            "Dropped Inbound Packets",
            Cell::Rate(6),
            bar("Drops", true),
        ),
        column(
            "DropsOut",
            "Dropped Outbound Packets",
            Cell::Rate(7),
            bar("Drops", true),
        ),
        column(
            "rowOptions",
            "rowOptions",
            Cell::RowOptions,
            Look::RowOptions,
        ),
    ],
    charts: &[
        ("Traffic", ["In", "Out"]),
        ("Packets", ["PktsIn", "PktsOut"]),
    ],
    default_charts: &["Interface", "Type"],
    group_by: &["Type", "UsedBy"],
    severity_needs_drops: false,
};

static WINDOWS: Layout = Layout {
    help: "Shows current Windows network interface traffic, packets, drops, and operational state.",
    // `signed-in` and `same-space`: names of virtual interfaces are what an administrator typed
    access: Access(0x3),
    update_every: Some(1),
    columns: &[
        column("Interface", "Network Interface Name", Cell::Name, FIRST),
        column("Type", "Network Interface Type", Cell::Kind, SHOWN),
        column("UsedBy", "Interface owner", Cell::Owner, SHOWN),
        column(
            "PhState",
            "Physical carrier state, if available",
            Cell::Null,
            HIDDEN,
        ),
        column("OpState", "Operational state", Cell::OperState, SHOWN),
        column("Duplex", "Duplex mode, if available", Cell::Null, HIDDEN),
        column(
            "Speed",
            "Link speed",
            Cell::StoredSpeed,
            Look::Number("Mbit/s"),
        ),
        column(
            "MTU",
            "Maximum transmission unit",
            Cell::Mtu,
            Look::Number("Octets"),
        ),
        column("In", "Traffic received", Cell::Rate(0), bar("Mbit/s", true)),
        column("Out", "Traffic sent", Cell::Rate(1), bar("Mbit/s", true)),
        column(
            "Total",
            "Traffic received and sent",
            Cell::Rate(2),
            bar("Mbit/s", false),
        ),
        column(
            "PktsIn",
            "Received packets",
            Cell::Rate(3),
            bar("Kpps", true),
        ),
        column("PktsOut", "Sent packets", Cell::Rate(4), bar("Kpps", true)),
        column(
            "McastIn",
            "Multicast received packets, if available",
            Cell::Null,
            bar("Kpps", false),
        ),
        column(
            "DropsIn",
            "Dropped inbound packets",
            Cell::Rate(6),
            bar("Drops", true),
        ),
        column(
            "DropsOut",
            "Dropped outbound packets",
            Cell::Rate(7),
            bar("Drops", true),
        ),
        column(
            "FriendlyName",
            "Windows adapter friendly name",
            Cell::FriendlyName,
            Look::Text {
                visible: true,
                sticky: false,
                unique: false,
            },
        ),
        column(
            "rowOptions",
            "rowOptions",
            Cell::RowOptions,
            Look::RowOptions,
        ),
    ],
    charts: &[
        ("Traffic", ["In", "Out"]),
        ("Packets", ["PktsIn", "PktsOut"]),
        ("Drops", ["DropsIn", "DropsOut"]),
    ],
    default_charts: &["Interface"],
    group_by: &["Type"],
    severity_needs_drops: true,
};

fn field(column: &Column, maxima: &[f64; MAXIMA]) -> Field<'static> {
    let descending = FieldSort {
        descending: true,
        fixed: false,
    };
    let base = Field {
        key: column.key,
        name: column.name,
        summary: FieldSummary::Count,
        ..Field::default()
    };
    let max = match column.cell {
        Cell::Rate(rate) => maxima.get(rate).copied(),
        Cell::StoredSpeed => maxima.get(RATES).copied(),
        _ => None,
    };
    let number = |units| Field {
        kind: FieldType::BarWithInteger,
        visual: FieldVisual::Value,
        transform: FieldTransform::Number,
        units: Some(units),
        max,
        sort: descending,
        ..base
    };
    match column.look {
        Look::Text {
            visible,
            sticky,
            unique,
        } => Field {
            kind: FieldType::String,
            visual: FieldVisual::Value,
            filter: FieldFilter::Multiselect,
            options: FieldOptions {
                unique_key: unique,
                visible,
                sticky,
                ..FieldOptions::default()
            },
            ..base
        },
        Look::Size(units) => Field {
            filter: FieldFilter::Multiselect,
            options: FieldOptions {
                unique_key: true,
                visible: false,
                ..FieldOptions::default()
            },
            ..number(units)
        },
        Look::Number(units) => Field {
            options: FieldOptions {
                visible: true,
                ..FieldOptions::default()
            },
            ..number(units)
        },
        Look::Bar { units, visible } => Field {
            visual: FieldVisual::Bar,
            decimal_points: 2,
            summary: FieldSummary::Sum,
            options: FieldOptions {
                visible,
                ..FieldOptions::default()
            },
            ..number(units)
        },
        Look::RowOptions => Field {
            visual: FieldVisual::RowOptions,
            sort: FieldSort {
                descending: false,
                fixed: true,
            },
            options: FieldOptions {
                dummy: true,
                ..FieldOptions::default()
            },
            ..base
        },
    }
}

fn add_row(wb: &mut JsonWriter, layout: &Layout, row: &Row, maxima: &mut [f64; MAXIMA]) {
    let of = &row.traffic;
    // the columns show sizes, so the sign of the chart does not matter
    let get = |reading: &Reading, divisor: f64| (reading.get() / divisor).abs();
    let received = get(&of.received, 1000.0);
    let sent = get(&of.sent, 1000.0);
    let drops_in = get(&of.drops_inbound, 1.0);
    let drops_out = get(&of.drops_outbound, 1.0);
    let speed = get(&of.speed, 1000.0);
    let rates: [f64; RATES] = [
        received,
        sent,
        received + sent,
        get(&of.packets_received, 1000.0),
        get(&of.packets_sent, 1000.0),
        get(&of.multicast, 1000.0),
        drops_in,
        drops_out,
    ];
    for (max, value) in maxima.iter_mut().zip(rates.into_iter().chain([speed])) {
        // NaN is not larger than anything
        *max = max.max(value);
    }

    let positive = |value: Option<u64>| value.filter(|v| *v > 0).map_or(f64::NAN, |v| v as f64);
    wb.add_array_item_array();
    for column in layout.columns {
        match column.cell {
            Cell::Name => wb.add_array_item_string(&*row.name),
            Cell::Kind => wb.add_array_item_string(row.kind),
            Cell::Owner => {
                wb.add_array_item_string(if row.in_container { "cgroup" } else { "host" });
            }
            Cell::Carrier => wb.add_array_item_string(row.carrier),
            Cell::OperState if row.operstate.is_empty() => wb.add_array_item_double(f64::NAN),
            Cell::OperState => wb.add_array_item_string(row.operstate),
            Cell::Duplex => wb.add_array_item_string(row.duplex),
            Cell::FriendlyName => match &row.friendly_name {
                Some(name) => wb.add_array_item_string(&**name),
                None => wb.add_array_item_double(f64::NAN),
            },
            Cell::Speed => wb.add_array_item_double(positive(row.speed)),
            Cell::StoredSpeed => wb.add_array_item_double(speed),
            Cell::Mtu => wb.add_array_item_double(positive(row.mtu)),
            Cell::Rate(rate) => {
                wb.add_array_item_double(rates.get(rate).copied().unwrap_or(f64::NAN));
            }
            // a number that is not one is written as null
            Cell::Null => wb.add_array_item_double(f64::NAN),
            Cell::RowOptions => {
                wb.add_array_item_object();
                let unknown = drops_in.is_nan() || drops_out.is_nan();
                if !(unknown && layout.severity_needs_drops) {
                    let dropping = drops_in + drops_out > 0.0;
                    wb.member_add_string("severity", if dropping { "warning" } else { "normal" });
                }
                wb.object_close();
            }
        }
    }
    wb.array_close();
}

/// What the dashboard does with the columns at first.
fn presentation(wb: &mut JsonWriter, layout: &Layout) {
    let strings = |wb: &mut JsonWriter, items: &[&str]| {
        for item in items {
            wb.add_array_item_string(item);
        }
        wb.array_close();
    };
    wb.member_add_string("default_sort_column", "Total");

    wb.member_add_object("charts");
    for (id, columns) in layout.charts {
        wb.member_add_object(id);
        wb.member_add_string("name", id);
        wb.member_add_string("type", "stacked-bar");
        wb.member_add_array("columns");
        strings(wb, columns);
        wb.object_close();
    }
    wb.object_close();

    wb.member_add_array("default_charts");
    for column in layout.default_charts {
        wb.add_array_item_array();
        strings(wb, &["Traffic", column]);
    }
    wb.array_close();

    wb.member_add_object("group_by");
    for group in layout.group_by {
        wb.member_add_object(group);
        wb.member_add_string("name", group);
        wb.member_add_array("columns");
        strings(wb, &[group]);
        wb.object_close();
    }
    wb.object_close();
}

impl NetworkInterfaces {
    fn with(layout: &'static Layout) -> Self {
        Self {
            rows: Mutex::default(),
            layout,
        }
    }

    /// With the columns of Windows.
    pub fn of_windows() -> Self {
        Self::with(&WINDOWS)
    }

    /// Replaces the rows. The old ones come back in `rows`, for their memory.
    #[cfg_attr(
        target_os = "macos",
        allow(dead_code, reason = "macOS has no such Function")
    )]
    pub(crate) fn publish(&self, rows: &mut Vec<Row>) {
        let mut all = nd_base::lock(&self.rows);
        std::mem::swap(&mut *all, rows);
    }

    /// The response of the Function. `now` is the time in seconds since the epoch.
    pub fn table(&self, hostname: &str, update_every: u32, now: i64) -> Vec<u8> {
        let layout = self.layout;
        let mut wb = JsonWriter::new(JsonOptions::MINIFY);
        let update_every = layout.update_every.unwrap_or(update_every);
        table_begin(&mut wb, Some(hostname), update_every.into(), layout.help);
        let mut maxima = [0.0; MAXIMA];
        wb.member_add_array("data");
        for row in nd_base::lock(&self.rows).iter() {
            add_row(&mut wb, layout, row, &mut maxima);
        }
        wb.array_close();
        wb.member_add_object("columns");
        for (at, column) in layout.columns.iter().enumerate() {
            add_field(&mut wb, at, &field(column, &maxima));
        }
        wb.object_close();
        presentation(&mut wb, layout);
        finalize_with_expiry(wb, now + 1)
    }
}

/// Offers the Function on a host. The daemon calls it once, with the host of this machine.
pub fn register_network_interfaces(
    functions: &HostFunctions,
    setup: &Arc<Setup>,
    hostname: String,
) -> bool {
    let layout = setup.shared.network_interfaces.layout;
    let setup = setup.clone();
    let provider = local(move |_| {
        let now = nd_base::now_s();
        let interfaces = &setup.shared.network_interfaces;
        Reply::json(
            status::OK,
            interfaces.table(&hostname, setup.update_every, now),
        )
    });
    let definition = Definition {
        name: NAME.as_bytes(),
        help: layout.help.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        access: layout.access,
        ..Definition::default()
    };
    functions.register(Origin::Daemon, definition, provider)
}
