// SPDX-License-Identifier: GPL-3.0-or-later
//! Who called whom. The kernel does not keep it, so it is concluded from all sockets together.

use std::collections::HashSet;
use std::net::IpAddr;

use crate::{Entry, Protocol};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Waits for others to call: TCP in state `LISTEN`, and UDP without another side.
    Listen,
    /// Another host called: the local port is one that this host listens on.
    Inbound,
    /// This host called.
    Outbound,
    /// Both sides are on this host, and this is the called one.
    LocalInbound,
    /// Both sides are on this host, and this is the calling one.
    LocalOutbound,
}

/// The entries with their directions.
///
/// It needs all sockets, not only the wanted ones. It can be wrong, for example when a service has stopped listening while
/// its connections live on.
pub fn classify(entries: Vec<Entry>) -> impl Iterator<Item = (Entry, Direction)> {
    let mut listening = HashSet::new();
    let mut local_addresses = HashSet::new();
    for entry in &entries {
        if entry.is_listener() {
            listening.insert(Port::of(entry));
        }
        let address = entry.local.ip().to_canonical();
        if !address.is_unspecified() {
            local_addresses.insert(address);
        }
    }
    entries.into_iter().map(move |entry| {
        let direction = if entry.is_listener() {
            Direction::Listen
        } else {
            let called = listening.contains(&Port::of(&entry));
            match (called, stays_on_host(&entry, &local_addresses)) {
                (true, false) => Direction::Inbound,
                (false, false) => Direction::Outbound,
                (true, true) => Direction::LocalInbound,
                (false, true) => Direction::LocalOutbound,
            }
        };
        (entry, direction)
    })
}

/// Addresses of all namespaces count: from one container to another is on this host.
fn stays_on_host(entry: &Entry, local_addresses: &HashSet<IpAddr>) -> bool {
    let local = entry.local.ip().to_canonical();
    let remote = entry.remote.ip().to_canonical();
    local_addresses.contains(&remote) || local.is_loopback() || remote.is_loopback()
}

/// Two namespaces may use the same port for different things, and so may IPv4 and IPv6.
#[derive(PartialEq, Eq, Hash)]
struct Port {
    namespace: u64,
    protocol: Protocol,
    v6: bool,
    number: u16,
}

impl Port {
    fn of(entry: &Entry) -> Self {
        Self {
            namespace: entry.namespace,
            protocol: entry.protocol,
            v6: entry.local.is_ipv6(),
            number: entry.local.port(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Queues, State};

    const HOST: u64 = 1;
    const CONTAINER: u64 = 2;

    fn entry(namespace: u64, protocol: Protocol, local: &str, remote: &str) -> Entry {
        let remote: std::net::SocketAddr = remote.parse().unwrap();
        let state = match (protocol, remote.port()) {
            (Protocol::Tcp, 0) => State::Listen,
            (Protocol::Udp, 0) => State::Close,
            _ => State::Established,
        };
        Entry {
            protocol,
            state,
            local: local.parse().unwrap(),
            remote,
            inode: 1,
            namespace,
            uid: None,
            v6_only: None,
            queues: Queues::Data {
                receive: 0,
                send: 0,
            },
            tcp_info: None,
        }
    }

    /// The directions of TCP sockets.
    fn directions(sockets: &[(u64, &str, &str)]) -> Vec<Direction> {
        let entries = sockets
            .iter()
            .map(|(namespace, local, remote)| entry(*namespace, Protocol::Tcp, local, remote))
            .collect();
        classify(entries).map(|(_, direction)| direction).collect()
    }

    #[test]
    fn a_connection_to_a_listening_port_comes_in() {
        let found = directions(&[
            (HOST, "0.0.0.0:80", "0.0.0.0:0"),
            (HOST, "10.0.0.1:80", "8.8.8.8:5000"),
            (HOST, "10.0.0.1:5000", "8.8.8.8:80"),
        ]);
        assert_eq!(
            found,
            [Direction::Listen, Direction::Inbound, Direction::Outbound]
        );
    }

    #[test]
    fn both_sides_on_this_host_are_local() {
        let found = directions(&[
            (HOST, "0.0.0.0:80", "0.0.0.0:0"),
            (HOST, "127.0.0.1:80", "127.0.0.1:5000"),
            (HOST, "127.0.0.1:5000", "127.0.0.1:80"),
            (HOST, "10.0.0.1:80", "10.0.0.1:6000"),
            (HOST, "10.0.0.1:6000", "10.0.0.1:80"),
        ]);
        assert_eq!(
            found[1..],
            [
                Direction::LocalInbound,
                Direction::LocalOutbound,
                Direction::LocalInbound,
                Direction::LocalOutbound
            ]
        );
    }

    #[test]
    fn a_listener_of_both_families_and_its_caller_of_ipv4_find_each_other() {
        let found = directions(&[
            (HOST, "[::]:80", "[::]:0"),
            (HOST, "[::ffff:10.0.0.1]:80", "[::ffff:10.0.0.1]:5000"),
            (HOST, "10.0.0.1:5000", "10.0.0.1:80"),
            (HOST, "[::ffff:10.0.0.1]:80", "[::ffff:8.8.8.8]:5000"),
        ]);
        assert_eq!(
            found[1..],
            [
                Direction::LocalInbound,
                Direction::LocalOutbound,
                Direction::Inbound
            ]
        );
    }

    #[test]
    fn containers_have_ports_of_their_own_but_are_on_this_host() {
        let found = directions(&[
            (CONTAINER, "0.0.0.0:40000", "0.0.0.0:0"),
            (CONTAINER, "172.17.0.2:40000", "8.8.8.8:443"),
            (HOST, "10.0.0.1:40000", "8.8.8.8:443"),
            (HOST, "172.17.0.1:5000", "172.17.0.2:40000"),
        ]);
        assert_eq!(
            found[1..],
            [
                Direction::Inbound,
                Direction::Outbound,
                Direction::LocalOutbound
            ]
        );
    }

    #[test]
    fn udp_listens_when_it_has_no_other_side() {
        let entries = vec![
            entry(HOST, Protocol::Udp, "10.0.0.1:53", "0.0.0.0:0"),
            entry(HOST, Protocol::Udp, "10.0.0.1:53", "10.9.9.9:1234"),
            entry(HOST, Protocol::Tcp, "10.0.0.1:53", "10.9.9.9:1234"),
        ];
        let found: Vec<_> = classify(entries).map(|(_, direction)| direction).collect();
        assert_eq!(
            found,
            [Direction::Listen, Direction::Inbound, Direction::Outbound]
        );
    }
}
