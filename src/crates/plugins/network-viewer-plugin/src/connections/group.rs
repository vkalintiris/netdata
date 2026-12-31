// SPDX-License-Identifier: GPL-3.0-or-later
//! Sockets that are shown together.

use std::net::SocketAddr;

use indexmap::{IndexMap, map::Entry as Slot};
use local_sockets::{AddressSpace, Direction, Protocol, Socket, State};

use crate::{
    limits::{Limits, Stop},
    words::is_called,
};

pub(super) struct Group<'a> {
    /// Whose fields are shown. The others are the same in what the table shows of them.
    pub first: &'a Socket,
    pub count: u64,
    pub measured: Measured,
}

/// What the kernel measured on connections. None when it does not say it of one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Measured {
    /// The largest, in microseconds.
    pub rtt: Option<u32>,
    pub receive_rtt: Option<u32>,
    /// All of them.
    pub retransmissions: Option<u64>,
}

impl Measured {
    fn of(socket: &Socket) -> Self {
        let info = socket.entry.tcp_info.unwrap_or_default();
        Self {
            rtt: info.rtt_us,
            receive_rtt: info.receive_rtt_us,
            retransmissions: info.retransmissions.map(u64::from),
        }
    }
    fn add(&mut self, other: Self) {
        self.rtt = self.rtt.zip(other.rtt).map(|(a, b)| a.max(b));
        let receive = self.receive_rtt.zip(other.receive_rtt);
        self.receive_rtt = receive.map(|(a, b)| a.max(b));
        let retransmissions = self.retransmissions.zip(other.retransmissions);
        self.retransmissions = retransmissions.map(|(a, b)| a + b);
    }
}

impl<'a> Group<'a> {
    pub fn of(socket: &'a Socket) -> Self {
        Self {
            first: socket,
            count: 1,
            measured: Measured::of(socket),
        }
    }
}

/// What makes sockets the same: the ports and addresses of clients do not count, only where they are.
#[derive(PartialEq, Eq, Hash)]
struct Key {
    pid: Option<u32>,
    uid: Option<u32>,
    direction: Direction,
    state: State,
    namespace: u64,
    protocol: Protocol,
    server: SocketAddr,
    spaces: [AddressSpace; 2],
}

/// The side that was called.
pub(super) fn server(socket: &Socket) -> SocketAddr {
    match is_called(socket.direction) {
        true => socket.entry.local,
        false => socket.entry.remote,
    }
}

/// The groups, sorted by the names of their processes.
pub(super) fn aggregate<'a>(
    sockets: &'a [Socket],
    limits: &Limits<'_>,
) -> Result<Vec<Group<'a>>, Stop> {
    let mut groups: IndexMap<Key, Group> = IndexMap::new();
    for (step, socket) in sockets.iter().enumerate() {
        limits.check_step(step)?;
        let entry = &socket.entry;
        let key = Key {
            pid: socket.process.as_ref().map(|process| process.pid),
            uid: entry.uid,
            direction: socket.direction,
            state: entry.state,
            namespace: entry.namespace,
            protocol: entry.protocol,
            server: server(socket),
            spaces: [entry.local, entry.remote].map(|side| AddressSpace::of(side.ip())),
        };
        match groups.entry(key) {
            Slot::Vacant(slot) => {
                slot.insert(Group::of(socket));
            }
            Slot::Occupied(mut slot) => {
                let group = slot.get_mut();
                group.count += 1;
                group.measured.add(Measured::of(socket));
            }
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    groups.sort_by(|a, b| name(a.first).cmp(name(b.first)));
    Ok(groups)
}

fn name(socket: &Socket) -> &str {
    socket.identity().map_or("", |identity| &identity.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{Sample, sockets};

    #[test]
    fn clients_of_one_service_are_one_row() {
        let web = Sample::tcp("web", 7);
        let sockets = sockets(vec![
            Sample::tcp("ssh", 9).inbound("10.0.0.1:22", "10.0.0.8:4000"),
            web.inbound("10.0.0.1:443", "10.0.0.9:4000").measured(30, 1),
            web.inbound("10.0.0.1:443", "10.0.0.8:4001").measured(20, 5),
            web.inbound("10.0.0.1:443", "8.8.8.8:4002").measured(20, 5),
            web.inbound("10.0.0.1:80", "10.0.0.8:4001").measured(20, 5),
            web.inbound("10.0.0.1:80", "10.0.0.8:4002"),
        ]);
        let groups = aggregate(&sockets, &Limits::new(None)).unwrap();
        let seen: Vec<_> = groups
            .iter()
            .map(|g| (g.count, g.measured.rtt, g.measured.retransmissions))
            .collect();
        assert_eq!(
            seen,
            [
                (1, None, None),
                (2, Some(30), Some(6)),
                (1, Some(20), Some(5)),
                // nothing is said of one of them
                (2, None, None)
            ]
        );
    }
}
