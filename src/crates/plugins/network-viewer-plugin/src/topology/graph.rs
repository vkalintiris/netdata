// SPDX-License-Identifier: GPL-3.0-or-later
//! The graph: actors, links between them, and the tables that belong to both.
//!
//! The rules:
//!
//! - **Actors.** Actor 0 is this host. Each instance belongs to one actor, by what the caller groups by: its name, its PID,
//!   or its container. Each address of another host is an actor.
//! - **Ownership links** go from this host to the actors of its processes.
//! - **Socket links** go from client to server. There is one for each pair of actors, protocol and state. Its type is
//!   `endpoint_socket` when one side is on another host, and `socket` when both are here.
//! - **The other side** of a connection within this host is found by [`super::owners`]. A connection whose other side has no
//!   actor is left out.
//! - **Correlation.** The Cloud joins the graphs of several hosts. Each address and port of a process here is a *claim*,
//!   and each one of another host is a *point*. Where a point meets the claim of another host, both are the same thing.
//!   A socket of IPv6 that talks IPv4 has two rows for each address, as `192.0.2.1` and as `::ffff:192.0.2.1`: hosts with
//!   other versions of Netdata know it only by the second one. Both rows are of the same actor, so that it does not matter
//!   whether one of them meets its like or both. Links and sockets are not counted for them.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
};

use indexmap::IndexMap;

use super::{
    activity::{Activity, Conversation, Instance},
    identity::Ids,
    labels::{Label, Labels},
    options::{Grouping, Mode, Options},
};
use crate::{
    cgroup::Placement,
    functions::{Cgroups, Placements},
    host::Host,
    limits::{Limits, Stop},
    words::protocol_name,
};

/// This host is the first actor.
const HOST: usize = 0;

pub struct Actor<'a> {
    pub id: String,
    /// One of the actor types of `types`.
    pub kind: &'static str,
    pub display_name: String,
    pub sockets: u64,
    /// None when it is on another host.
    pub host: Option<&'a Host>,
    pub what: What<'a>,
}

/// What an actor stands for, and so what can be said about it.
pub enum What<'a> {
    Host { addresses: u64 },
    Process(&'a Instance, &'a Placement),
    Name(&'a str),
    Group(&'a Placement),
    Endpoint(IpAddr),
}

/// Sums over sockets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub sockets: u64,
    pub retransmissions: u64,
    /// The largest, in microseconds.
    pub rtt: u32,
    pub receive_rtt: u32,
}

impl Totals {
    fn of(conversation: &Conversation) -> Self {
        Self {
            sockets: conversation.sockets,
            retransmissions: conversation.retransmissions,
            rtt: conversation.rtt,
            receive_rtt: conversation.receive_rtt,
        }
    }
    fn add(&mut self, other: Self) {
        self.sockets += other.sockets;
        self.retransmissions += other.retransmissions;
        self.rtt = self.rtt.max(other.rtt);
        self.receive_rtt = self.receive_rtt.max(other.receive_rtt);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkKind {
    Ownership,
    /// Both sides are on this host.
    Socket,
    /// One side is on another host.
    EndpointSocket,
}

/// What makes connections one link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LinkKey {
    pub client: usize,
    pub server: usize,
    pub kind: LinkKind,
    pub protocol: &'static str,
    pub state: &'static str,
}

pub struct Link {
    pub key: LinkKey,
    /// Conversations.
    pub evidence: u64,
    pub totals: Totals,
}

/// The connections between two actors, for the details of both.
pub struct Connections {
    pub client: usize,
    pub server: usize,
    pub protocol: &'static str,
    pub state: &'static str,
    /// The addresses of the first one.
    pub client_ip: IpAddr,
    pub server_ip: IpAddr,
    pub totals: Totals,
}

/// One conversation, as evidence of its link.
pub struct Evidence<'a> {
    pub link: usize,
    pub client: usize,
    pub server: usize,
    pub conversation: &'a Conversation,
    pub instance: &'a Instance,
    pub totals: Totals,
}

pub struct Port {
    pub actor: usize,
    pub protocol: &'static str,
    pub port: u16,
    pub sockets: u64,
}

pub struct ProcessRow<'a> {
    pub actor: usize,
    pub instance: &'a Instance,
}

pub struct CgroupRow<'a> {
    pub actor: usize,
    pub pid: u32,
    pub placement: &'a Placement,
}

/// A point or a claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Correlation {
    pub actor: usize,
    pub protocol: &'static str,
    pub address: SocketAddr,
}

/// Rows that are there once, in the order they came.
type Once<T> = indexmap::IndexSet<T>;

pub struct Graph<'a> {
    pub actors: Vec<Actor<'a>>,
    pub links: Vec<Link>,
    pub ports: Vec<Port>,
    pub processes: Vec<ProcessRow<'a>>,
    pub cgroups: Vec<CgroupRow<'a>>,
    pub labels: Vec<Label>,
    /// With [`Mode::Aggregated`] only.
    pub connections: Vec<Connections>,
    /// With [`Mode::Detailed`] only.
    pub evidence: Vec<Evidence<'a>>,
    pub points: Vec<Correlation>,
    pub claims: Vec<Correlation>,
    /// The keys of the labels of containers, by the type of the actors.
    pub label_keys: HashMap<&'static str, Vec<String>>,
}

/// What a graph is made of.
pub struct Input<'a> {
    pub activity: &'a Activity,
    /// Of each process in `activity`.
    pub placements: &'a Placements,
    pub cgroups: &'a Cgroups,
    pub host: &'a Host,
    pub options: &'a Options,
    pub limits: &'a Limits<'a>,
}

impl<'a> Graph<'a> {
    pub fn of(input: &Input<'a>) -> Result<Self, Stop> {
        let mut builder = Builder::new(input);
        builder.add_instances()?;
        builder.add_endpoints();
        builder.add_conversations()?;
        Ok(builder.finish())
    }
}

struct Builder<'i, 'a> {
    input: &'i Input<'a>,
    ids: Ids<'a>,
    by_id: HashMap<String, usize>,
    actors: Vec<Actor<'a>>,
    labels: Labels,
    /// The actor of each instance.
    of_instance: Vec<usize>,
    processes: Vec<ProcessRow<'a>>,
    cgroups: Vec<CgroupRow<'a>>,
    links: IndexMap<LinkKey, Link>,
    ports: IndexMap<(usize, &'static str, u16), u64>,
    connections: IndexMap<(usize, usize, &'static str, &'static str), Connections>,
    evidence: Vec<Evidence<'a>>,
    points: Once<Correlation>,
    claims: Once<Correlation>,
}

impl<'i, 'a> Builder<'i, 'a> {
    fn new(input: &'i Input<'a>) -> Self {
        let ids = Ids::new(input.host, input.options.grouping);
        let host = Actor {
            id: ids.host(),
            kind: "self",
            display_name: input.host.name.clone(),
            sockets: input.activity.sockets,
            host: Some(input.host),
            what: What::Host {
                addresses: input.activity.own_addresses.len() as u64,
            },
        };
        Self {
            input,
            ids,
            by_id: HashMap::from([(host.id.clone(), HOST)]),
            actors: vec![host],
            labels: Labels::default(),
            of_instance: Vec::new(),
            processes: Vec::new(),
            cgroups: Vec::new(),
            links: IndexMap::new(),
            ports: IndexMap::new(),
            connections: IndexMap::new(),
            evidence: Vec::new(),
            points: Once::new(),
            claims: Once::new(),
        }
    }

    fn add_instances(&mut self) -> Result<(), Stop> {
        let Input {
            activity,
            placements,
            cgroups,
            options,
            ..
        } = *self.input;
        let mut seen = HashSet::new();
        for (step, instance) in activity.instances.iter().enumerate() {
            self.input.limits.check_step(step)?;
            let pid = instance.process.pid;
            // there is one for each; without it the graph would lose the process
            let Some(placement) = placements.get(&instance.process) else {
                self.of_instance.push(HOST);
                continue;
            };
            let index = self.actor_of(instance, placement);
            self.of_instance.push(index);
            if let Some(actor) = self.actors.get_mut(index) {
                actor.sockets += instance.sockets;
            }
            if pid != 0 {
                // the same process may have sockets of several users
                if seen.insert((index, pid, instance.namespace)) {
                    self.processes.push(ProcessRow {
                        actor: index,
                        instance,
                    });
                }
                self.cgroups.push(CgroupRow {
                    actor: index,
                    pid,
                    placement,
                });
            }
            self.labels
                .add_instance(index, options.grouping, instance, placement);
            if let (Some(wanted), Some(cgroup)) = (&options.labels, cgroups.get(&pid)) {
                self.labels.add_cgroup(index, cgroup, wanted);
            }
            let link = LinkKey {
                client: HOST,
                server: index,
                kind: LinkKind::Ownership,
                protocol: "ownership",
                state: "active",
            };
            let totals = Totals {
                sockets: instance.sockets,
                ..Totals::default()
            };
            self.link(link, 0, totals);
        }
        // one process in several namespaces or with several users is in the same cgroup
        let mut seen = HashSet::new();
        self.cgroups.retain(|row| {
            let placement = row.placement;
            seen.insert((
                row.actor,
                row.pid,
                placement.cgroup_status,
                placement.cgroup_path.as_str(),
                placement.container_name.as_str(),
            ))
        });
        Ok(())
    }

    /// The actor of an instance, which is made for the first one.
    fn actor_of(&mut self, instance: &'a Instance, placement: &'a Placement) -> usize {
        let id = self.ids.process(
            instance.process,
            instance.namespace,
            &instance.name,
            &placement.container_name,
        );
        if let Some(index) = self.by_id.get(&id) {
            return *index;
        }
        let (kind, display_name, what) = match self.input.options.grouping {
            Grouping::Name => ("process", instance.name.clone(), What::Name(&instance.name)),
            Grouping::Pid => (
                "process",
                format!("{}[{}]", instance.name, instance.process.pid),
                What::Process(instance, placement),
            ),
            Grouping::Container => (
                placement.actor_type,
                placement.container_name.clone(),
                What::Group(placement),
            ),
        };
        self.add_actor(Actor {
            id,
            kind,
            display_name,
            sockets: 0,
            host: Some(self.input.host),
            what,
        })
    }

    fn add_actor(&mut self, actor: Actor<'a>) -> usize {
        let index = self.actors.len();
        self.by_id.insert(actor.id.clone(), index);
        self.actors.push(actor);
        index
    }

    fn add_endpoints(&mut self) {
        for (ip, sockets) in &self.input.activity.peers {
            self.add_actor(Actor {
                id: Ids::endpoint(*ip),
                kind: "endpoint",
                display_name: ip.to_string(),
                sockets: *sockets,
                host: None,
                what: What::Endpoint(*ip),
            });
        }
    }

    fn link(&mut self, key: LinkKey, evidence: u64, totals: Totals) -> usize {
        let slot = self.links.entry(key);
        let index = slot.index();
        let link = slot.or_insert_with(|| Link {
            key,
            evidence: 0,
            totals: Totals::default(),
        });
        link.evidence += evidence;
        link.totals.add(totals);
        index
    }

    fn add_conversations(&mut self) -> Result<(), Stop> {
        let activity = self.input.activity;
        for (step, conversation) in activity.conversations.iter().enumerate() {
            self.input.limits.check_step(step)?;
            let index = conversation.instance;
            let known = (
                activity.instances.get(index),
                self.of_instance.get(index).copied(),
            );
            if let (Some(instance), Some(own)) = known {
                self.add_conversation(conversation, instance, own);
            }
        }
        Ok(())
    }

    /// The actor on the other side. The process that has the other end is none when its sockets are not selected; then
    /// it is the one that listens there.
    fn peer_actor(
        &self,
        conversation: &Conversation,
        instance: &Instance,
        is_here: bool,
    ) -> Option<usize> {
        let peer = conversation.peer();
        if !is_here {
            return self.by_id.get(&Ids::endpoint(peer.ip())).copied();
        }
        let Input {
            activity,
            placements,
            ..
        } = *self.input;
        let mut owners = activity.owners.find(
            instance.namespace,
            conversation.protocol,
            conversation.own(),
            peer,
            conversation.is_client,
        );
        owners.find_map(|owner| {
            let container = placements
                .get(&owner.process)
                .map_or("", |placement| &placement.container_name);
            let id = self
                .ids
                .process(owner.process, owner.namespace, &owner.name, container);
            self.by_id.get(&id).copied()
        })
    }

    fn add_conversation(
        &mut self,
        conversation: &'a Conversation,
        instance: &'a Instance,
        own_actor: usize,
    ) {
        let (own, peer) = (conversation.own(), conversation.peer());
        let is_here = self.input.activity.is_own(peer.ip());
        let Some(peer_actor) = self.peer_actor(conversation, instance, is_here) else {
            return;
        };
        let protocol = protocol_name(conversation.protocol);
        let sockets = conversation.sockets;

        correlate(&mut self.claims, own_actor, conversation, own);
        self.count_port(own_actor, protocol, own.port(), sockets);
        if is_here {
            self.count_port(peer_actor, protocol, peer.port(), sockets);
        } else {
            correlate(&mut self.points, peer_actor, conversation, peer);
        }

        let (client, server) = match conversation.is_client {
            true => (own_actor, peer_actor),
            false => (peer_actor, own_actor),
        };
        let state = conversation.state;
        let key = LinkKey {
            client,
            server,
            kind: match is_here {
                true => LinkKind::Socket,
                false => LinkKind::EndpointSocket,
            },
            protocol,
            state,
        };
        let totals = Totals::of(conversation);
        let link = self.link(key, 1, totals);
        match self.input.options.mode {
            Mode::Detailed => self.evidence.push(Evidence {
                link,
                client,
                server,
                conversation,
                instance,
                totals,
            }),
            Mode::Aggregated => {
                let key = (client, server, protocol, state);
                let row = self.connections.entry(key).or_insert_with(|| Connections {
                    client,
                    server,
                    protocol,
                    state,
                    client_ip: conversation.client.ip(),
                    server_ip: conversation.server.ip(),
                    totals: Totals::default(),
                });
                row.totals.add(totals);
            }
        }
    }

    fn count_port(&mut self, actor: usize, protocol: &'static str, port: u16, sockets: u64) {
        if port != 0 {
            *self.ports.entry((actor, protocol, port)).or_default() += sockets;
        }
    }

    fn finish(mut self) -> Graph<'a> {
        for (index, actor) in self.actors.iter().enumerate() {
            self.labels.describe(index, actor);
        }
        let label_keys = self.labels.cgroup_keys(&self.actors);
        let label_keys = label_keys
            .into_iter()
            .map(|(kind, keys)| (kind, keys.into_iter().map(str::to_owned).collect()))
            .collect();
        let port = |((actor, protocol, port), sockets)| Port {
            actor,
            protocol,
            port,
            sockets,
        };
        Graph {
            label_keys,
            actors: self.actors,
            links: self.links.into_values().collect(),
            ports: self.ports.into_iter().map(port).collect(),
            processes: self.processes,
            cgroups: self.cgroups,
            labels: self.labels.into_rows(),
            connections: self.connections.into_values().collect(),
            evidence: self.evidence,
            points: self.points.into_iter().collect(),
            claims: self.claims.into_iter().collect(),
        }
    }
}

/// An address without a port, or a port without an address, matches nothing.
fn correlate(
    rows: &mut Once<Correlation>,
    actor: usize,
    conversation: &Conversation,
    address: SocketAddr,
) {
    if address.port() == 0 || address.ip().is_unspecified() {
        return;
    }
    let row = Correlation {
        actor,
        protocol: protocol_name(conversation.protocol),
        address,
    };
    rows.insert(row);
    if let (true, IpAddr::V4(ip)) = (conversation.is_mapped, address.ip()) {
        rows.insert(Correlation {
            address: SocketAddr::new(ip.to_ipv6_mapped().into(), address.port()),
            ..row
        });
    }
}

#[cfg(test)]
mod tests;
