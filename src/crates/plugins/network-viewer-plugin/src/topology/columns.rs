// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of all tables of the graph.

use local_sockets::AddressSpace;

use super::{
    activity::Instance,
    compact::{Column, Merge},
    graph::{
        Actor, CgroupRow, Connections, Correlation, Evidence, Link, LinkKind, Port, ProcessRow,
        Totals, What,
    },
    labels::Label,
};
use crate::{
    cell::Cell,
    cgroup::{FIELDS, Placement},
    host::Host,
    system,
    words::protocol_name,
};

/// The name of the only rule of correlation.
pub const RULE: &str = "socket_exact";

impl LinkKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Ownership => "ownership",
            Self::Socket => "socket",
            Self::EndpointSocket => "endpoint_socket",
        }
    }
}

/// A reference to an actor, by its place.
fn actor<R>(id: &'static str, get: fn(&R) -> Cell<'_>) -> Column<R> {
    Column::new(id, "actor_ref", "reference", get)
}

fn key<R>(id: &'static str, kind: &'static str, get: fn(&R) -> Cell<'_>) -> Column<R> {
    Column::new(id, kind, "group_key", get)
}

/// A column that tells more about a row, if it is known.
fn attribute<R>(id: &'static str, kind: &'static str, get: fn(&R) -> Cell<'_>) -> Column<R> {
    Column::new(id, kind, "attribute", get)
        .nullable()
        .merge(Merge::Set)
}

fn sum<R>(id: &'static str, get: fn(&R) -> Cell<'_>) -> Column<R> {
    Column::new(id, "uint", "metric", get).merge(Merge::Sum)
}

fn largest<R>(id: &'static str, get: fn(&R) -> Cell<'_>) -> Column<R> {
    Column::new(id, "float", "metric", get).merge(Merge::Max)
}

trait HasTotals {
    fn totals(&self) -> &Totals;
}
impl HasTotals for Link {
    fn totals(&self) -> &Totals {
        &self.totals
    }
}
impl HasTotals for Connections {
    fn totals(&self) -> &Totals {
        &self.totals
    }
}
impl HasTotals for Evidence<'_> {
    fn totals(&self) -> &Totals {
        &self.totals
    }
}

/// The numbers of connections. Dashboards know these names: the types of links and modals have them too. Where the
/// system measures nothing, there are no columns for it, which would show zeros.
fn totals<R: HasTotals>() -> Vec<Column<R>> {
    let mut columns = vec![sum("socket_count", |row: &R| {
        Cell::Number(row.totals().sockets)
    })];
    if system::TCP_MEASURED {
        columns.extend([
            sum("retransmissions", |row: &R| {
                Cell::Number(row.totals().retransmissions)
            }),
            largest("rtt_ms_max", |row: &R| Cell::microseconds(row.totals().rtt)),
            largest("recv_rtt_ms_max", |row: &R| {
                Cell::microseconds(row.totals().receive_rtt)
            }),
        ]);
    }
    columns
}

trait HasPlacement {
    fn placement(&self) -> Option<&Placement>;
}
impl HasPlacement for CgroupRow<'_> {
    fn placement(&self) -> Option<&Placement> {
        Some(self.placement)
    }
}
impl HasPlacement for Actor<'_> {
    fn placement(&self) -> Option<&Placement> {
        match &self.what {
            What::Process(instance, placement) if instance.process.pid != 0 => Some(placement),
            What::Group(placement) => Some(placement),
            _ => None,
        }
    }
}

/// About where the process of a row runs.
fn placed<R: HasPlacement>() -> impl Iterator<Item = Column<R>> {
    FIELDS
        .iter()
        .map(|field| Column::placed(field, R::placement))
}

/// A column that only an actor for one process has.
macro_rules! of_instance {
    ($id:literal, $kind:literal, $role:literal, $get:expr) => {
        Column::new($id, $kind, $role, |actor: &Actor<'a>| match &actor.what {
            What::Process(instance, _) => {
                let get: fn(&Instance) -> Cell<'_> = $get;
                get(instance)
            }
            _ => Cell::None,
        })
        .nullable()
    };
}

fn of_host<'r>(actor: &'r Actor<'_>, get: fn(&Host) -> &str) -> Cell<'r> {
    Cell::text(actor.host.map_or("", get))
}

pub fn actors<'a>() -> Vec<Column<Actor<'a>>> {
    use Merge::{Set, Sum};
    let mut columns = vec![
        Column::new("id", "string", "identity", |row: &Actor<'a>| {
            Cell::text(&row.id)
        }),
        key("type", "string", |row| Cell::text(row.kind)),
        key("layer", "string", |_| Cell::text("network")),
        Column::new("machine_guid", "string", "merge_identity", |row| {
            of_host(row, |host| &host.machine_guid)
        })
        .nullable()
        .merge(Set),
        Column::new("hostname", "string", "merge_identity", |row| {
            of_host(row, |host| &host.name)
        })
        .nullable()
        .merge(Set),
        key("process", "string", |row: &Actor<'a>| match &row.what {
            What::Process(instance, _) => Cell::text(&instance.name),
            What::Name(name) => Cell::text(*name),
            _ => Cell::None,
        })
        .nullable(),
        of_instance!("username", "string", "attribute", |it| Cell::text(
            &*it.user
        ))
        .merge(Set),
        of_instance!("cmdline", "string", "attribute", |it| Cell::text(
            &it.command_line
        ))
        .merge(Set),
        of_instance!("pid", "uint", "identity", |it| Cell::Number(
            it.process.pid.into()
        )),
        of_instance!("ppid", "uint", "attribute", |it| Cell::Number(
            it.parent.into()
        ))
        .merge(Set),
        of_instance!("uid", "uint", "attribute", user_id).merge(Set),
        of_instance!("net_ns_inode", "uint", "identity", |it| Cell::Number(
            it.namespace
        )),
        of_instance!("namespace_type", "string", "group_key", |it| Cell::text(
            it.namespace_type
        )),
        of_instance!("local_ip", "ip", "attribute", |it| Cell::text(
            it.local.text()
        ))
        .merge(Set),
        of_instance!("local_address_space", "string", "attribute", |it| {
            Cell::text(it.local.space())
        })
        .merge(Set),
        Column::new("ip", "ip", "identity", |row: &Actor<'a>| match &row.what {
            What::Endpoint(ip) => Cell::text(ip.to_string()),
            _ => Cell::None,
        })
        .nullable(),
        key("address_space", "string", |row: &Actor<'a>| {
            match &row.what {
                What::Endpoint(ip) => Cell::text(AddressSpace::of(*ip).as_str()),
                _ => Cell::None,
            }
        })
        .nullable(),
    ];
    // the name of its container makes an actor when they are grouped by it
    columns.extend(placed().map(|column| match column.id() {
        "container_name" => column.role("group_key"),
        _ => column,
    }));
    columns.extend([
        Column::new("display_name", "string", "attribute", |row: &Actor<'a>| {
            Cell::text(&row.display_name)
        })
        .nullable(),
        sum("socket_count", |row| Cell::Number(row.sockets)),
        Column::new(
            "local_ip_count",
            "uint",
            "metric",
            |row: &Actor<'a>| match &row.what {
                What::Host { addresses } => Cell::Number(*addresses),
                _ => Cell::None,
            },
        )
        .nullable()
        .merge(Sum),
    ]);
    columns
}

fn user_id(instance: &Instance) -> Cell<'_> {
    let uid = system::shown_uid(instance.process.uid);
    uid.map_or(Cell::None, |uid| Cell::Number(uid.into()))
}

pub fn links() -> Vec<Column<Link>> {
    let mut columns = vec![
        actor("src_actor", |row: &Link| Cell::index(row.key.client)),
        actor("dst_actor", |row| Cell::index(row.key.server)),
        key("type", "string", |row| Cell::text(row.key.kind.id())),
        key("protocol", "string", |row: &Link| {
            Cell::text(row.key.protocol)
        })
        .nullable(),
        key("state", "string", |row: &Link| Cell::text(row.key.state)).nullable(),
        sum("evidence_count", |row| Cell::Number(row.evidence)),
    ];
    columns.extend(totals());
    columns
}

pub fn connections() -> Vec<Column<Connections>> {
    let mut columns = vec![
        actor("src_actor", |row: &Connections| Cell::index(row.client)),
        actor("dst_actor", |row| Cell::index(row.server)),
        key("client_ip", "ip", |row| {
            Cell::text(row.client_ip.to_string())
        }),
        key("server_ip", "ip", |row| {
            Cell::text(row.server_ip.to_string())
        }),
        key("protocol", "string", |row| Cell::text(row.protocol)),
        key("state", "string", |row| Cell::text(row.state)),
    ];
    columns.extend(totals());
    columns
}

pub fn evidence<'a>() -> Vec<Column<Evidence<'a>>> {
    // what tells more about the socket is not merged: rows of evidence stay as they are
    fn more<R>(id: &'static str, kind: &'static str, get: fn(&R) -> Cell<'_>) -> Column<R> {
        Column::new(id, kind, "attribute", get).nullable()
    }
    let mut columns = vec![
        Column::new("link", "link_ref", "reference", |row: &Evidence<'a>| {
            Cell::index(row.link)
        }),
        actor("src_actor", |row| Cell::index(row.client)),
        actor("dst_actor", |row| Cell::index(row.server)),
        key("client_ip", "ip", |row| {
            Cell::text(row.conversation.client.ip().to_string())
        }),
        key("client_port", "uint", |row| {
            Cell::Number(row.conversation.client.port().into())
        }),
        key("server_ip", "ip", |row| {
            Cell::text(row.conversation.server.ip().to_string())
        }),
        key("server_port", "uint", |row| {
            Cell::Number(row.conversation.server.port().into())
        }),
        key("protocol", "string", |row| {
            Cell::text(protocol_name(row.conversation.protocol))
        }),
        key("protocol_family", "string", |row| {
            Cell::text(match row.conversation.own().is_ipv4() {
                true => "ipv4",
                false => "ipv6",
            })
        }),
        key("state", "string", |row| Cell::text(row.conversation.state)),
        key("namespace_type", "string", |row: &Evidence<'a>| {
            Cell::text(row.instance.namespace_type)
        })
        .nullable(),
        key("client_address_space", "string", |row: &Evidence<'a>| {
            Cell::text(AddressSpace::of(row.conversation.client.ip()).as_str())
        })
        .nullable(),
        key("server_address_space", "string", |row: &Evidence<'a>| {
            Cell::text(AddressSpace::of(row.conversation.server.ip()).as_str())
        })
        .nullable(),
        more("pid", "uint", |row| {
            Cell::Number(row.instance.process.pid.into())
        }),
        more("uid", "uint", |row| user_id(row.instance)),
        more("net_ns_inode", "uint", |row| {
            Cell::Number(row.instance.namespace)
        }),
        more("process", "string", |row| Cell::text(&row.instance.name)),
    ];
    columns.extend(totals());
    columns
}

pub fn ports() -> Vec<Column<Port>> {
    vec![
        actor("actor", |row: &Port| Cell::index(row.actor)),
        key("port", "uint", |row| Cell::Number(row.port.into())),
        key("protocol", "string", |row| Cell::text(row.protocol)),
        sum("socket_count", |row| Cell::Number(row.sockets)),
    ]
}

pub fn processes<'a>() -> Vec<Column<ProcessRow<'a>>> {
    vec![
        actor("actor", |row: &ProcessRow<'a>| Cell::index(row.actor)),
        Column::new("pid", "uint", "identity", |row| {
            Cell::Number(row.instance.process.pid.into())
        }),
        attribute("ppid", "uint", |row| {
            Cell::Number(row.instance.parent.into())
        }),
        attribute("uid", "uint", |row| user_id(row.instance)),
        Column::new(
            "net_ns_inode",
            "uint",
            "identity",
            |row: &ProcessRow<'a>| Cell::Number(row.instance.namespace),
        )
        .nullable(),
        attribute("process", "string", |row| Cell::text(&row.instance.name)),
        attribute("username", "string", |row| Cell::text(&*row.instance.user)),
        attribute("namespace_type", "string", |row| {
            Cell::text(row.instance.namespace_type)
        }),
        attribute("local_ip", "ip", |row| {
            Cell::text(row.instance.local.text())
        }),
        attribute("local_address_space", "string", |row| {
            Cell::text(row.instance.local.space())
        }),
        attribute("cmdline", "string", |row| {
            Cell::text(&row.instance.command_line)
        }),
    ]
}

pub fn cgroups<'a>() -> Vec<Column<CgroupRow<'a>>> {
    let mut columns = vec![
        actor("actor", |row: &CgroupRow<'a>| Cell::index(row.actor)),
        Column::new("pid", "uint", "identity", |row| {
            Cell::Number(row.pid.into())
        }),
    ];
    columns.extend(placed());
    columns
}

pub fn labels() -> Vec<Column<Label>> {
    fn text(id: &'static str, get: fn(&Label) -> Cell<'_>) -> Column<Label> {
        Column::new(id, "string", "attribute", get)
    }
    vec![
        actor("actor", |row: &Label| Cell::index(row.actor)),
        text("key", |row| Cell::text(&row.key)),
        text("value", |row| Cell::text(&row.value)),
        text("source", |row| Cell::text(row.source)).nullable(),
        text("kind", |row| Cell::text(row.kind.id())).nullable(),
        // the place among several values of one key, which no label here has
        Column::new("value_index", "uint", "attribute", |_: &Label| Cell::None).nullable(),
    ]
}

pub fn correlations() -> Vec<Column<Correlation>> {
    vec![
        actor("actor", |row: &Correlation| Cell::index(row.actor)),
        key("rule", "string", |_| Cell::text(RULE)),
        key("protocol", "string", |row| Cell::text(row.protocol)),
        key("address_space", "string", |row| {
            Cell::text(AddressSpace::of(row.address.ip()).as_str())
        }),
        key("ip", "ip", |row| Cell::text(row.address.ip().to_string())),
        key("port", "uint", |row| {
            Cell::Number(row.address.port().into())
        }),
    ]
}
