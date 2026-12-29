// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `network-interfaces`: what the module of `/proc/net/dev` last saw, as a table.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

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
const HELP: &str = "Shows real-time network interface performance including traffic rates, packet counts, drops, and link status.";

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
}

pub(crate) struct Row {
    pub name: Arc<str>,
    pub is_virtual: bool,
    pub in_container: bool,
    pub carrier_up: bool,
    pub operstate: &'static str,
    pub duplex: &'static str,
    /// Megabits per second.
    pub speed: Option<u64>,
    pub mtu: Option<u64>,
    pub traffic: Arc<Traffic>,
}

/// The interfaces that the Function shows.
#[derive(Default)]
pub struct NetworkInterfaces(Mutex<Vec<Row>>);

#[derive(Clone, Copy)]
enum Column {
    /// Text; whether it is shown at first and whether its row is found by it.
    Text {
        visible: bool,
        sticky: bool,
    },
    Value(&'static str),
    Rate {
        units: &'static str,
        visible: bool,
        rate: usize,
    },
    RowOptions,
}

const fn rate(units: &'static str, visible: bool, rate: usize) -> Column {
    Column::Rate {
        units,
        visible,
        rate,
    }
}
const SHOWN: Column = Column::Text {
    visible: true,
    sticky: false,
};
const HIDDEN: Column = Column::Text {
    visible: false,
    sticky: false,
};

/// The rates of a row, in the order of their columns.
const RATES: usize = 8;

/// Keys, names and kinds, in the order of the values of a row.
const COLUMNS: [(&str, &str, Column); 17] = [
    (
        "Interface",
        "Network Interface Name",
        Column::Text {
            visible: true,
            sticky: true,
        },
    ),
    ("Type", "Network Interface Type", SHOWN),
    (
        "UsedBy",
        "Indicates whether the network interface is used by a cgroup or by the host system",
        SHOWN,
    ),
    ("PhState", "Current Physical State", SHOWN),
    ("OpState", "Current Operational State", HIDDEN),
    ("Duplex", "Current Duplex Mode", HIDDEN),
    ("Speed", "Current Link Speed", Column::Value("Mbit")),
    ("MTU", "Maximum Transmission Unit", Column::Value("Octets")),
    ("In", "Traffic Received", rate("Mbit", true, 0)),
    ("Out", "Traffic Sent", rate("Mbit", true, 1)),
    ("Total", "Traffic Received and Sent", rate("Mbit", false, 2)),
    ("PktsIn", "Received Packets", rate("Kpps", true, 3)),
    ("PktsOut", "Sent Packets", rate("Kpps", true, 4)),
    (
        "McastIn",
        "Multicast Received Packets",
        rate("Kpps", false, 5),
    ),
    ("DropsIn", "Dropped Inbound Packets", rate("Drops", true, 6)),
    (
        "DropsOut",
        "Dropped Outbound Packets",
        rate("Drops", true, 7),
    ),
    ("rowOptions", "rowOptions", Column::RowOptions),
];

fn field<'a>(key: &'a str, name: &'a str, column: Column, maxima: &[f64; RATES]) -> Field<'a> {
    let unique = |visible, sticky| FieldOptions {
        unique_key: true,
        visible,
        sticky,
        ..FieldOptions::default()
    };
    let descending = FieldSort {
        descending: true,
        fixed: false,
    };
    let base = Field {
        key,
        name,
        summary: FieldSummary::Count,
        ..Field::default()
    };
    match column {
        Column::Text { visible, sticky } => Field {
            kind: FieldType::String,
            visual: FieldVisual::Value,
            filter: FieldFilter::Multiselect,
            options: unique(visible, sticky),
            ..base
        },
        Column::Value(units) => Field {
            kind: FieldType::BarWithInteger,
            visual: FieldVisual::Value,
            transform: FieldTransform::Number,
            units: Some(units),
            sort: descending,
            filter: FieldFilter::Multiselect,
            options: unique(false, false),
            ..base
        },
        Column::Rate {
            units,
            visible,
            rate,
        } => Field {
            kind: FieldType::BarWithInteger,
            visual: FieldVisual::Bar,
            transform: FieldTransform::Number,
            decimal_points: 2,
            units: Some(units),
            max: maxima.get(rate).copied(),
            sort: descending,
            summary: FieldSummary::Sum,
            options: FieldOptions {
                visible,
                ..FieldOptions::default()
            },
            ..base
        },
        Column::RowOptions => Field {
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

fn add_row(wb: &mut JsonWriter, row: &Row, maxima: &mut [f64; RATES]) {
    let of = &row.traffic;
    // the columns show sizes, so the sign of the chart does not matter
    let get = |reading: &Reading, divisor: f64| (reading.get() / divisor).abs();
    let received = get(&of.received, 1000.0);
    let sent = get(&of.sent, 1000.0);
    let drops_in = get(&of.drops_inbound, 1.0);
    let drops_out = get(&of.drops_outbound, 1.0);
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
    for (max, value) in maxima.iter_mut().zip(rates) {
        // NaN is not larger than anything
        *max = max.max(value);
    }

    let positive = |value: Option<u64>| value.filter(|v| *v > 0).map_or(f64::NAN, |v| v as f64);
    wb.add_array_item_array();
    wb.add_array_item_string(&*row.name);
    wb.add_array_item_string(if row.is_virtual {
        "virtual"
    } else {
        "physical"
    });
    wb.add_array_item_string(if row.in_container { "cgroup" } else { "host" });
    wb.add_array_item_string(if row.carrier_up { "up" } else { "down" });
    wb.add_array_item_string(row.operstate);
    wb.add_array_item_string(row.duplex);
    wb.add_array_item_double(positive(row.speed));
    wb.add_array_item_double(positive(row.mtu));
    for value in rates {
        wb.add_array_item_double(value);
    }
    wb.add_array_item_object();
    let dropping = drops_in + drops_out > 0.0;
    wb.member_add_string("severity", if dropping { "warning" } else { "normal" });
    wb.object_close();
    wb.array_close();
}

/// What the dashboard does with the columns at first.
fn presentation(wb: &mut JsonWriter) {
    let strings = |wb: &mut JsonWriter, items: &[&str]| {
        for item in items {
            wb.add_array_item_string(item);
        }
        wb.array_close();
    };
    wb.member_add_string("default_sort_column", "Total");

    wb.member_add_object("charts");
    for (id, columns) in [
        ("Traffic", ["In", "Out"]),
        ("Packets", ["PktsIn", "PktsOut"]),
    ] {
        wb.member_add_object(id);
        wb.member_add_string("name", id);
        wb.member_add_string("type", "stacked-bar");
        wb.member_add_array("columns");
        strings(wb, &columns);
        wb.object_close();
    }
    wb.object_close();

    wb.member_add_array("default_charts");
    for column in ["Interface", "Type"] {
        wb.add_array_item_array();
        strings(wb, &["Traffic", column]);
    }
    wb.array_close();

    wb.member_add_object("group_by");
    for group in ["Type", "UsedBy"] {
        wb.member_add_object(group);
        wb.member_add_string("name", group);
        wb.member_add_array("columns");
        strings(wb, &[group]);
        wb.object_close();
    }
    wb.object_close();
}

impl NetworkInterfaces {
    /// Replaces the rows. The old ones come back in `rows`, for their memory.
    pub(crate) fn publish(&self, rows: &mut Vec<Row>) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::swap(&mut *all, rows);
    }

    /// The response of the Function. `now` is the time in seconds since the epoch.
    pub fn table(&self, hostname: &str, update_every: u32, now: i64) -> Vec<u8> {
        let mut wb = JsonWriter::new(JsonOptions::MINIFY);
        table_begin(&mut wb, Some(hostname), update_every.into(), HELP);
        let mut maxima = [0.0; RATES];
        wb.member_add_array("data");
        for row in self.0.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            add_row(&mut wb, row, &mut maxima);
        }
        wb.array_close();
        wb.member_add_object("columns");
        for (at, (key, name, column)) in COLUMNS.into_iter().enumerate() {
            add_field(&mut wb, at, &field(key, name, column, &maxima));
        }
        wb.object_close();
        presentation(&mut wb);
        finalize_with_expiry(wb, now + 1)
    }
}

/// Offers the Function on a host. The daemon calls it once, with the host of this machine.
pub fn register_network_interfaces(
    functions: &HostFunctions,
    setup: &Arc<Setup>,
    hostname: String,
) -> bool {
    let setup = setup.clone();
    let provider = local(move |_| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |since| since.as_secs().cast_signed());
        let interfaces = &setup.shared.network_interfaces;
        Reply::json(
            status::OK,
            interfaces.table(&hostname, setup.update_every, now),
        )
    });
    let definition = Definition {
        name: NAME.as_bytes(),
        help: HELP.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        access: Access::ANY,
        ..Definition::default()
    };
    functions.register(Origin::Daemon, definition, provider)
}
