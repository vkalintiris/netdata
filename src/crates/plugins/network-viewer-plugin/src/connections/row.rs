// SPDX-License-Identifier: GPL-3.0-or-later
//! One row of the table, as the `columns` read it.

use std::sync::Arc;

use local_sockets::{AddressSpace, Protocol, Queues, Socket, State};
use user_names::Names;

use super::group::{Group, Measured, server};
use crate::{
    cgroup::Placement,
    ebpf::{Rates, SocketRates},
    functions::{Placements, ProcessKey},
    services::Services,
    words::{is_called, namespace_type, protocol_name},
};

/// What the rows need besides the sockets.
pub(super) struct Context<'a> {
    pub own_namespace: u64,
    pub users: &'a Names,
    pub services: &'a Services,
    pub placements: &'a Placements,
    pub rates: &'a SocketRates,
}

pub(super) struct Row<'a> {
    pub socket: &'a Socket,
    /// Zero when it is not known.
    pub pid: u32,
    pub namespace: &'static str,
    pub user: Option<Arc<str>>,
    pub placement: Option<&'a Placement>,
    pub server_port: u16,
    pub server_port_name: String,
    pub local_space: &'static str,
    pub remote_space: &'static str,
    pub measured: Measured,
    pub rates: Rates,
    pub count: u64,
    pub queues: ShownQueues,
}

/// The numbers of the queues, where they mean something.
#[derive(Clone, Copy, Default)]
pub(super) struct ShownQueues {
    pub accept: Option<u32>,
    pub backlog: Option<u32>,
    pub send: Option<u32>,
    pub receive: Option<u32>,
}

impl ShownQueues {
    fn of(socket: &Socket) -> Self {
        let entry = &socket.entry;
        match entry.queues {
            Queues::Listener { waiting, backlog } => Self {
                accept: Some(waiting),
                backlog,
                ..Self::default()
            },
            Queues::Data { receive, send }
                if entry.protocol == Protocol::Tcp && entry.state == State::Established =>
            {
                Self {
                    send: Some(send),
                    receive: Some(receive),
                    ..Self::default()
                }
            }
            Queues::Data { .. } | Queues::Unknown => Self::default(),
        }
    }
}

impl<'a> Context<'a> {
    pub fn row(&self, group: &Group<'a>) -> Row<'a> {
        let socket = group.first;
        let entry = &socket.entry;
        let pid = socket.process.as_ref().map_or(0, |process| process.pid);
        let server_port = server(socket).port();
        let protocol = protocol_name(entry.protocol);
        Row {
            socket,
            pid,
            namespace: namespace_type(entry.namespace, self.own_namespace),
            user: entry.uid.map(|uid| self.users.name(uid)),
            placement: self.placements.get(&ProcessKey::of(socket)),
            server_port,
            server_port_name: self.services.name(server_port, protocol),
            local_space: AddressSpace::of(entry.local.ip()).as_str(),
            remote_space: AddressSpace::of(entry.remote.ip()).as_str(),
            measured: group.measured,
            rates: self.rates.of(pid),
            count: group.count,
            queues: ShownQueues::of(socket),
        }
    }
}

impl Row<'_> {
    /// With the family: `tcp4`, or `udp46` for a socket of both.
    pub fn protocol(&self) -> String {
        let entry = &self.socket.entry;
        let family = match (self.socket.is_dual_stack(), entry.local.is_ipv4()) {
            (true, _) => "46",
            (false, true) => "4",
            (false, false) => "6",
        };
        format!("{}{family}", protocol_name(entry.protocol))
    }
    pub fn local_ip(&self) -> String {
        match self.socket.is_dual_stack() {
            true => "*".into(),
            false => self.socket.entry.local.ip().to_string(),
        }
    }
    /// Empty when there is none.
    pub fn remote_ip(&self) -> String {
        let ip = self.socket.entry.remote.ip();
        // not `::ffff:0.0.0.0` either
        match ip.to_canonical().is_unspecified() {
            true => String::new(),
            false => ip.to_string(),
        }
    }
    pub fn server_ip(&self) -> String {
        match is_called(self.socket.direction) {
            true => self.local_ip(),
            false => self.remote_ip(),
        }
    }
    pub fn client_and_server_space(&self) -> (&'static str, &'static str) {
        match is_called(self.socket.direction) {
            true => (self.remote_space, self.local_space),
            false => (self.local_space, self.remote_space),
        }
    }
}
