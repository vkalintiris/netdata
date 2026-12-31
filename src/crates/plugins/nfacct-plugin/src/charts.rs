// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts.
//!
//! The counters of connections and expectations have fixed dimensions. The accounting objects are
//! the dimensions of two charts, and come and go with the objects.

use nd_plugin::{ChartDef, dim};

use crate::conntrack::{Connection, Expectation, Sums};

const CONNECTION: ChartDef<Sums> = ChartDef {
    type_id: "netfilter",
    family: "netlink",
    ..ChartDef::LINE
};

pub static CONNECTIONS: [ChartDef<Sums>; 4] = [
    ChartDef {
        id: "netlink_new",
        title: "Connection Tracker New Connections",
        units: "connections/s",
        priority: 8701,
        dims: &[
            dim("new").incremental(|s: &Sums| s.connection(Connection::New).into()),
            dim("ignore")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::Ignore).into()),
            dim("invalid")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::Invalid).into()),
        ],
        ..CONNECTION
    },
    ChartDef {
        id: "netlink_changes",
        title: "Connection Tracker Changes",
        units: "changes/s",
        priority: 8702,
        dims: &[
            dim("insert").incremental(|s: &Sums| s.connection(Connection::Insert).into()),
            dim("delete")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::Delete).into()),
            dim("delete_list")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::DeleteList).into()),
        ],
        ..CONNECTION
    },
    ChartDef {
        id: "netlink_search",
        title: "Connection Tracker Searches",
        units: "searches/s",
        priority: 8710,
        dims: &[
            dim("searched").incremental(|s: &Sums| s.connection(Connection::Searched).into()),
            dim("search_restart")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::SearchRestart).into()),
            dim("found").incremental(|s: &Sums| s.connection(Connection::Found).into()),
        ],
        ..CONNECTION
    },
    ChartDef {
        id: "netlink_errors",
        title: "Connection Tracker Errors",
        units: "events/s",
        priority: 8705,
        dims: &[
            dim("icmp_error").incremental(|s: &Sums| s.connection(Connection::IcmpError).into()),
            dim("insert_failed")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::InsertFailed).into()),
            dim("drop")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::Drop).into()),
            dim("early_drop")
                .scale(-1, 1)
                .incremental(|s: &Sums| s.connection(Connection::EarlyDrop).into()),
        ],
        ..CONNECTION
    },
];

pub static EXPECTATIONS: [ChartDef<Sums>; 1] = [ChartDef {
    id: "netlink_expect",
    title: "Connection Tracker Expectations",
    units: "expectations/s",
    priority: 8703,
    dims: &[
        dim("created").incremental(|s: &Sums| s.expectation(Expectation::Create).into()),
        dim("deleted")
            .scale(-1, 1)
            .incremental(|s: &Sums| s.expectation(Expectation::Delete).into()),
        dim("new").incremental(|s: &Sums| s.expectation(Expectation::New).into()),
    ],
    ..CONNECTION
}];

const OBJECTS: ChartDef<()> = ChartDef {
    type_id: "netfilter",
    family: "nfacct",
    ..ChartDef::STACKED
};

pub static PACKETS: ChartDef<()> = ChartDef {
    id: "nfacct_packets",
    title: "Netfilter Accounting Packets",
    units: "packets/s",
    priority: 8906,
    ..OBJECTS
};

pub static BYTES: ChartDef<()> = ChartDef {
    id: "nfacct_bytes",
    title: "Netfilter Accounting Bandwidth",
    units: "kilobytes/s",
    priority: 8907,
    ..OBJECTS
};
