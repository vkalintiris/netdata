// SPDX-License-Identifier: GPL-3.0-or-later
//! Which process of this host is on the other side of a connection within the host.
//!
//! Tried in this order, each first in the namespace of the caller and then in all others:
//!
//! 1. The socket with the same two addresses the other way round: this is the other end itself.
//! 2. A socket bound to exactly this address and port.
//! 3. When the other side is the server: a socket that serves this port on any address.
//!
//! Loopback addresses are different hosts in different namespaces, so nobody is looked for elsewhere.

use std::{collections::HashMap, net::SocketAddr};

use local_sockets::{Protocol, Socket};

use super::activity::canonical;
use crate::{
    functions::ProcessKey,
    words::{is_called, process_name},
};

/// The process that has a socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub process: ProcessKey,
    pub namespace: u64,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Connection { own: SocketAddr, peer: SocketAddr },
    Address(SocketAddr),
    Service(u16),
}

/// The first owner that is added for a place has it.
#[derive(Default)]
pub struct Owners {
    owners: Vec<Owner>,
    /// By namespace; None is any.
    places: HashMap<(Option<u64>, Protocol, Place), usize>,
}

impl Owners {
    pub fn add(&mut self, socket: &Socket) {
        let entry = &socket.entry;
        let (own, peer) = (canonical(entry.local), canonical(entry.remote));
        if own.port() == 0 {
            return;
        }
        let index = self.owners.len();
        self.owners.push(Owner {
            process: ProcessKey::of(socket),
            namespace: entry.namespace,
            name: process_name(socket).to_owned(),
        });
        let is_bound = !own.ip().is_unspecified();
        let places = [
            (!peer.ip().is_unspecified()).then_some(Place::Connection { own, peer }),
            is_bound.then_some(Place::Address(own)),
            is_called(socket.direction).then_some(Place::Service(own.port())),
        ];
        for place in places.into_iter().flatten() {
            for namespace in [Some(entry.namespace), None] {
                let key = (namespace, entry.protocol, place);
                self.places.entry(key).or_insert(index);
            }
        }
    }

    /// Who may have `peer`, the most likely first, for a socket `own` that is connected to it. `is_server` is whether
    /// `peer` is the one that was called.
    pub fn find(
        &self,
        namespace: u64,
        protocol: Protocol,
        own: SocketAddr,
        peer: SocketAddr,
        is_server: bool,
    ) -> impl Iterator<Item = &Owner> {
        let other_end = Place::Connection {
            own: peer,
            peer: own,
        };
        let places = [
            Some(other_end),
            Some(Place::Address(peer)),
            is_server.then_some(Place::Service(peer.port())),
        ];
        let namespaces = [
            Some(Some(namespace)),
            (!peer.ip().is_loopback()).then_some(None),
        ];
        // no socket was added for port 0
        let keys = places.into_iter().flatten().flat_map(move |place| {
            let namespaces = namespaces.into_iter().flatten();
            namespaces.map(move |namespace| (namespace, protocol, place))
        });
        keys.filter_map(|key| self.owners.get(*self.places.get(&key)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::Sample;

    fn owners(samples: Vec<Sample>) -> Owners {
        let mut owners = Owners::default();
        for sample in samples {
            owners.add(&sample.into_socket());
        }
        owners
    }

    fn find(
        owners: &Owners,
        namespace: u64,
        own: &str,
        peer: &str,
        is_server: bool,
    ) -> Option<u32> {
        let (own, peer) = (own.parse().unwrap(), peer.parse().unwrap());
        let mut found = owners.find(namespace, Protocol::Tcp, own, peer, is_server);
        found.next().map(|owner| owner.process.pid)
    }

    #[test]
    fn the_other_end_is_better_than_the_listener() {
        let (parent, worker) = (Sample::tcp("web", 10), Sample::tcp("web", 11));
        let owners = owners(vec![
            parent.listening("127.0.0.1:80"),
            worker.local_inbound("127.0.0.1:80", "127.0.0.1:5000"),
        ]);
        let of = |own| find(&owners, 1, own, "127.0.0.1:80", true);
        assert_eq!(of("127.0.0.1:5000"), Some(11));
        assert_eq!(of("127.0.0.1:5001"), Some(10));
    }

    #[test]
    fn only_a_server_is_found_by_its_port() {
        let owners = owners(vec![Sample::tcp("web", 10).listening("0.0.0.0:80")]);
        let of = |is_server| find(&owners, 1, "10.0.0.1:5000", "10.0.0.1:80", is_server);
        assert_eq!(of(true), Some(10));
        assert_eq!(of(false), None);
    }

    #[test]
    fn loopback_ends_at_the_namespace() {
        let web = Sample::tcp("web", 10).in_namespace(2);
        let owners = owners(vec![web.listening("0.0.0.0:80")]);
        let of = |peer| find(&owners, 1, "10.0.0.1:5000", peer, true);
        assert_eq!(of("10.0.0.2:80"), Some(10));
        assert_eq!(of("127.0.0.1:80"), None);
    }
}
