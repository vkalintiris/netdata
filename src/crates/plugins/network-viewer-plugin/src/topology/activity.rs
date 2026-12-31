// SPDX-License-Identifier: GPL-3.0-or-later
//! What the sockets say, before anything is grouped: who runs, and who talks to whom.
//!
//! - An [`Instance`] is a process with its user in a network namespace.
//! - A [`Conversation`] is a socket of an instance with another side: a client and a server, one of which is the instance.
//!   When a process calls itself both ends are one conversation with two sockets, so that it is shown once. It claims only
//!   the address of the end that is read first; no other host can have the other one as a point of this connection.
//! - A peer is the other side when its address is not one of this host.
//!
//! IPv4 addresses inside of IPv6, as servers for both see their clients, are written as IPv4: the other host knows this
//! connection as IPv4, and the two must match. That they were inside of IPv6 is kept, in [`Conversation::is_mapped`].

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use indexmap::IndexMap;
use local_sockets::{AddressSpace, Direction, Protocol, Socket, State};
use user_names::Names;

use super::{options::Directions, owners::Owners};
use crate::{
    functions::ProcessKey,
    limits::{Limits, Stop},
    words::{UNKNOWN, is_called, namespace_type, process_name, state_name},
};

/// The most bytes of a command line and of a label that are shown.
const TEXT_MAX: usize = 511;

pub struct Instance {
    pub process: ProcessKey,
    /// The inode of the network namespace.
    pub namespace: u64,
    pub namespace_type: &'static str,
    pub name: String,
    pub user: Arc<str>,
    pub parent: u32,
    pub command_line: String,
    /// One of its addresses, if possible one that says something.
    pub local: Local,
    pub sockets: u64,
}

/// An address that a socket is bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    pub ip: IpAddr,
    /// All addresses of both IPv4 and IPv6.
    pub is_dual: bool,
}

impl Local {
    pub fn text(&self) -> String {
        match self.is_dual {
            true => "*".into(),
            false => self.ip.to_string(),
        }
    }
    pub fn space(&self) -> &'static str {
        AddressSpace::of(self.ip).as_str()
    }
}

pub struct Conversation {
    /// Its place in [`Activity::instances`].
    pub instance: usize,
    pub client: SocketAddr,
    pub server: SocketAddr,
    /// Whether the instance is the client.
    pub is_client: bool,
    /// Whether the socket is one of IPv6, though both addresses are IPv4.
    pub is_mapped: bool,
    pub protocol: Protocol,
    pub state: &'static str,
    pub sockets: u64,
    pub retransmissions: u64,
    /// The largest, in microseconds.
    pub rtt: u32,
    pub receive_rtt: u32,
}

impl Conversation {
    /// The side of the instance.
    pub fn own(&self) -> SocketAddr {
        match self.is_client {
            true => self.client,
            false => self.server,
        }
    }
    /// The other side.
    pub fn peer(&self) -> SocketAddr {
        match self.is_client {
            true => self.server,
            false => self.client,
        }
    }
}

type InstanceKey = (ProcessKey, u64);
type ConversationKey = (usize, SocketAddr, SocketAddr, Protocol, State);

pub struct Activity {
    pub instances: Vec<Instance>,
    pub conversations: Vec<Conversation>,
    /// Addresses of other hosts, with the number of sockets that talk to them.
    pub peers: IndexMap<IpAddr, u64>,
    pub owners: Owners,
    /// The addresses of this host that sockets are bound to.
    pub own_addresses: HashSet<IpAddr>,
    pub sockets: u64,
    /// Sockets without another side, or not selected.
    pub skipped: u64,
}

impl Activity {
    pub fn of(
        sockets: &[Socket],
        own_namespace: u64,
        selected: Directions,
        users: &Names,
        limits: &Limits<'_>,
    ) -> Result<Self, Stop> {
        let mut sockets: Vec<&Socket> = sockets.iter().collect();
        // The first owner of an address counts, and rows are in the order they come. So the known processes come first, and
        // everything is in the same order each time.
        sockets.sort_by_cached_key(|socket| {
            let key = ProcessKey::of(socket);
            let entry = &socket.entry;
            (
                key.pid == 0,
                key.pid,
                entry.local,
                entry.remote,
                entry.inode,
            )
        });

        let mut own_addresses = HashSet::new();
        let mut owners = Owners::default();
        for socket in &sockets {
            let ip = socket.entry.local.ip().to_canonical();
            if !ip.is_unspecified() {
                own_addresses.insert(ip);
            }
            owners.add(socket);
        }

        let mut instances: IndexMap<InstanceKey, Instance> = IndexMap::new();
        let mut conversations: HashMap<ConversationKey, usize> = HashMap::new();
        let mut found = Self {
            instances: Vec::new(),
            conversations: Vec::new(),
            peers: IndexMap::new(),
            owners,
            own_addresses,
            sockets: sockets.len() as u64,
            skipped: 0,
        };
        for (step, socket) in sockets.into_iter().enumerate() {
            limits.check_step(step)?;
            let is_selected = match socket.direction {
                Direction::Listen => selected.listening,
                Direction::Inbound | Direction::LocalInbound => selected.inbound,
                Direction::Outbound | Direction::LocalOutbound => selected.outbound,
            };
            if !is_selected {
                found.skipped += 1;
                continue;
            }
            let key = (ProcessKey::of(socket), socket.entry.namespace);
            let slot = instances.entry(key);
            let index = slot.index();
            let instance = slot.or_insert_with(|| Instance::new(socket, own_namespace, users));
            instance.sockets += 1;
            let local = local(socket);
            if instance.local.ip.is_unspecified() && !local.ip.is_unspecified() {
                instance.local = local;
            }
            if !found.converse(&mut conversations, index, socket) {
                found.skipped += 1;
            }
        }
        found.instances = instances.into_values().collect();
        Ok(found)
    }

    /// False when the socket has no other side.
    fn converse(
        &mut self,
        known: &mut HashMap<ConversationKey, usize>,
        instance: usize,
        socket: &Socket,
    ) -> bool {
        let entry = &socket.entry;
        let (own, peer) = (canonical(entry.local), canonical(entry.remote));
        if socket.direction == Direction::Listen || peer.ip().is_unspecified() {
            return false;
        }
        if !self.is_own(peer.ip()) {
            *self.peers.entry(peer.ip()).or_default() += 1;
        }
        let is_client = !is_called(socket.direction);
        let (client, server) = match is_client {
            true => (own, peer),
            false => (peer, own),
        };
        let key = (instance, client, server, entry.protocol, entry.state);
        let place = *known.entry(key).or_insert(self.conversations.len());
        if place == self.conversations.len() {
            self.conversations.push(Conversation {
                instance,
                client,
                server,
                is_client,
                is_mapped: false,
                protocol: entry.protocol,
                state: state_name(entry),
                sockets: 0,
                retransmissions: 0,
                rtt: 0,
                receive_rtt: 0,
            });
        }
        if let Some(conversation) = self.conversations.get_mut(place) {
            let info = entry.tcp_info.unwrap_or_default();
            conversation.sockets += 1;
            conversation.is_mapped |= peer != entry.remote;
            conversation.retransmissions += u64::from(info.retransmissions.unwrap_or(0));
            conversation.rtt = conversation.rtt.max(info.rtt_us.unwrap_or(0));
            conversation.receive_rtt = conversation
                .receive_rtt
                .max(info.receive_rtt_us.unwrap_or(0));
        }
        true
    }

    /// Whether an address is one of this host.
    pub fn is_own(&self, ip: IpAddr) -> bool {
        ip.is_unspecified() || ip.is_loopback() || self.own_addresses.contains(&ip)
    }
}

impl Instance {
    fn new(socket: &Socket, own_namespace: u64, users: &Names) -> Self {
        let process = ProcessKey::of(socket);
        let namespace = socket.entry.namespace;
        Self {
            process,
            namespace,
            namespace_type: namespace_type(namespace, own_namespace),
            name: process_name(socket).to_owned(),
            user: match process.uid {
                Some(uid) => users.name(uid),
                None => UNKNOWN.into(),
            },
            parent: socket.identity().map_or(0, |identity| identity.parent),
            command_line: cut(socket.command_line()).to_owned(),
            local: local(socket),
            sockets: 0,
        }
    }
}

/// As much of a text as is shown.
pub fn cut(text: &str) -> &str {
    text.split_at(text.floor_char_boundary(TEXT_MAX)).0
}

pub fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

fn local(socket: &Socket) -> Local {
    Local {
        ip: socket.entry.local.ip().to_canonical(),
        is_dual: socket.is_dual_stack(),
    }
}
