// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of the table, in their order: each with its description and its value in a [`Row`].

use nd_text::fields::{Field, FieldFilter, FieldOptions, FieldSummary, FieldTransform, FieldType};

use super::{View, row::Row};
use crate::{
    cell::{Cell, Get},
    cgroup::{FIELDS, PlacementField},
    system,
    table::{Column, DESCENDING, HIDDEN, STICKY, TEXT, VISIBLE, WIDE},
    words::{UNKNOWN, direction_name, process_name, state_name},
};

const fn text(key: &'static str, name: &'static str, options: FieldOptions) -> Field<'static> {
    Field {
        key,
        name,
        options,
        ..TEXT
    }
}

/// An address, of which there are too many to filter by.
const fn address(key: &'static str, name: &'static str) -> Field<'static> {
    Field {
        filter: FieldFilter::None,
        ..text(key, name, WIDE)
    }
}

/// A number that is a name, as that of a port.
const fn id(key: &'static str, name: &'static str) -> Field<'static> {
    Field {
        kind: FieldType::Integer,
        filter: FieldFilter::None,
        ..text(key, name, VISIBLE)
    }
}

const fn number(key: &'static str, name: &'static str, units: &'static str) -> Field<'static> {
    Field {
        kind: FieldType::Integer,
        units: Some(units),
        sort: DESCENDING,
        summary: FieldSummary::Max,
        filter: FieldFilter::Range,
        ..text(key, name, system::MEASURED)
    }
}

const fn milliseconds(key: &'static str, name: &'static str) -> Field<'static> {
    Field {
        kind: FieldType::Duration,
        transform: FieldTransform::DurationSeconds,
        decimal_points: 2,
        ..number(key, name, "ms")
    }
}

const fn queue(key: &'static str, name: &'static str, units: &'static str) -> Field<'static> {
    Field {
        transform: FieldTransform::Number,
        options: system::QUEUED,
        ..number(key, name, units)
    }
}

fn placed<'a>(field: &'static PlacementField) -> Column<Row<'a>> {
    Column {
        field: text(field.column, field.name, field.options),
        get: Get::Placement(|row| row.placement, field),
        has_max: false,
    }
}

/// A rate of the whole process, not of the socket: the same in all rows of a process.
macro_rules! rate {
    ($key:literal, $name:literal, $units:literal, $place:literal) => {
        Column::new(
            Field {
                options: HIDDEN,
                ..number($key, $name, $units)
            },
            |row| Cell::Number(row.rates[$place]),
        )
    };
}

pub(super) fn of<'a>(view: View) -> Vec<Column<Row<'a>>> {
    let mut columns = vec![
        Column::new(
            text("Direction", "Socket Direction", STICKY),
            |row: &Row<'a>| Cell::text(direction_name(row.socket.direction)),
        ),
        Column::new(text("Protocol", "Socket Protocol", VISIBLE), |row| {
            Cell::text(row.protocol())
        }),
        Column::new(text("Namespace", "Namespace", VISIBLE), |row| {
            Cell::text(row.namespace)
        }),
        Column::new(text("State", "Socket State", VISIBLE), |row| {
            Cell::text(state_name(&row.socket.entry))
        }),
        Column::new(id("PID", "Process ID"), |row| Cell::Number(row.pid.into())),
        Column::new(text("Process", "Process Name", WIDE), |row| {
            Cell::text(process_name(row.socket))
        }),
        Column::new(text("User", "Username", VISIBLE), |row| {
            Cell::text(row.user.as_deref().unwrap_or(UNKNOWN))
        }),
    ];
    columns.extend(FIELDS.iter().map(placed));
    columns.push(Column::new(
        text("Portname", "Server Port Name", VISIBLE),
        |row| Cell::text(&*row.server_port_name),
    ));
    columns.extend(match view {
        View::Detailed => sides(),
        View::Aggregated => services(),
    });
    columns.extend(measured(view));
    columns.extend(rates());
    let count = Field {
        summary: FieldSummary::Sum,
        filter: FieldFilter::None,
        options: match view {
            View::Detailed => HIDDEN,
            View::Aggregated => STICKY,
        },
        ..number("Count", "Number of sockets like this", "sockets")
    };
    columns.push(Column::new(count, |row| Cell::Number(row.count)));
    if view == View::Detailed {
        columns.extend(queues());
    }
    columns
}

const LOCAL_SPACE: Field<'static> = text("LocalAddressSpace", "Local IP Address Space", HIDDEN);
const REMOTE_SPACE: Field<'static> = text("RemoteAddressSpace", "Remote IP Address Space", HIDDEN);
const SERVER_PORT: Field<'static> = Field {
    filter: FieldFilter::Multiselect,
    ..id("ServerPort", "Server Port")
};

/// Both sides of one socket.
fn sides<'a>() -> Vec<Column<Row<'a>>> {
    vec![
        Column::new(address("LocalIP", "Local IP Address"), |row| {
            Cell::Text(row.local_ip().into())
        }),
        Column::new(id("LocalPort", "Local Port"), |row| {
            Cell::Number(row.socket.entry.local.port().into())
        }),
        Column::new(LOCAL_SPACE, |row| Cell::text(row.local_space)),
        // empty, not null, when there is no other side
        Column::new(address("RemoteIP", "Remote IP Address"), |row| {
            Cell::Text(row.remote_ip().into())
        }),
        Column::new(id("RemotePort", "Remote Port"), |row| {
            Cell::Number(row.socket.entry.remote.port().into())
        }),
        Column::new(REMOTE_SPACE, |row| Cell::text(row.remote_space)),
        Column::new(
            Field {
                options: HIDDEN,
                ..SERVER_PORT
            },
            |row| Cell::Number(row.server_port.into()),
        ),
    ]
}

/// What sockets that are one row have in common.
fn services<'a>() -> Vec<Column<Row<'a>>> {
    vec![
        Column::new(LOCAL_SPACE, |row| Cell::text(row.local_space)),
        Column::new(REMOTE_SPACE, |row| Cell::text(row.remote_space)),
        Column::new(address("ServerIP", "Server IP Address"), |row| {
            Cell::Text(row.server_ip().into())
        }),
        Column::new(SERVER_PORT, |row| Cell::Number(row.server_port.into())),
        Column::new(
            text("ClientAddressSpace", "Client IP Address Space", VISIBLE),
            |row| Cell::text(row.client_and_server_space().0),
        ),
        Column::new(
            text("ServerAddressSpace", "Server IP Address Space", VISIBLE),
            |row| Cell::text(row.client_and_server_space().1),
        ),
    ]
}

/// What the kernel measured.
fn measured<'a>(view: View) -> [Column<Row<'a>>; 3] {
    let (rtt, receive_rtt) = match view {
        View::Detailed => ("Smoothed Round Trip Time", "Receiver ACKs RTT"),
        View::Aggregated => ("Max Smoothed Round Trip Time", "Max Receiver ACKs RTT"),
    };
    let retransmissions = Field {
        summary: FieldSummary::Sum,
        ..number("Retrans", "Total Retransmissions", "packets")
    };
    [
        Column::new(milliseconds("RTT", rtt), |row: &Row<'a>| {
            row.measured.rtt.map_or(Cell::None, Cell::microseconds)
        })
        .with_max(),
        Column::new(milliseconds("RecvRTT", receive_rtt), |row: &Row<'a>| {
            let rtt = row.measured.receive_rtt;
            rtt.map_or(Cell::None, Cell::microseconds)
        })
        .with_max(),
        Column::new(retransmissions, |row: &Row<'a>| {
            Cell::number(row.measured.retransmissions)
        })
        .with_max(),
    ]
}

fn rates<'a>() -> [Column<Row<'a>>; 10] {
    [
        rate!("eBPFBytesSent", "eBPF TCP Bytes Sent by PID", "bytes/s", 0),
        rate!(
            "eBPFBytesRecv",
            "eBPF TCP Bytes Received by PID",
            "bytes/s",
            1
        ),
        rate!("eBPFTCPSent", "eBPF TCP Send Calls by PID", "calls/s", 2),
        rate!("eBPFTCPRecv", "eBPF TCP Receive Calls by PID", "calls/s", 3),
        rate!(
            "eBPFRetransmit",
            "eBPF TCP Retransmissions by PID",
            "calls/s",
            4
        ),
        rate!("eBPFUDPSent", "eBPF UDP Send Calls by PID", "calls/s", 5),
        rate!("eBPFUDPRecv", "eBPF UDP Receive Calls by PID", "calls/s", 6),
        rate!("eBPFClose", "eBPF TCP Close Calls by PID", "calls/s", 7),
        rate!(
            "eBPFConnV4",
            "eBPF IPv4 TCP Connections by PID",
            "connections/s",
            8
        ),
        rate!(
            "eBPFConnV6",
            "eBPF IPv6 TCP Connections by PID",
            "connections/s",
            9
        ),
    ]
}

fn queues<'a>() -> [Column<Row<'a>>; 4] {
    [
        Column::new(
            queue("AcceptQueue", "Accept Queue", "connections"),
            |row: &Row<'a>| Cell::number(row.queues.accept),
        )
        .with_max(),
        Column::new(
            queue("ListenBacklog", "Listen Backlog", "connections"),
            |row: &Row<'a>| Cell::number(row.queues.backlog),
        )
        .with_max(),
        Column::new(
            queue("SendQueue", "Send Queue", "bytes"),
            |row: &Row<'a>| Cell::number(row.queues.send),
        )
        .with_max(),
        Column::new(
            queue("ReceiveQueue", "Receive Queue", "bytes"),
            |row: &Row<'a>| Cell::number(row.queues.receive),
        )
        .with_max(),
    ]
}
