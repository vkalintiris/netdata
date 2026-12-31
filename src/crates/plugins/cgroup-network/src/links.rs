// SPDX-License-Identifier: GPL-3.0-or-later
//! The interfaces of the network namespace this process is in, asked from the kernel.

use std::{io, time::Duration};

use netlink::{Client, Error, SockProtocol, attributes, retry_interrupted, u32_at};

#[derive(Debug)]
pub struct Interface {
    pub name: Vec<u8>,
    pub index: u32,
    /// The index of the interface at the other end; its own index when there is none.
    pub peer: u32,
    /// The other end is in another network namespace.
    pub peer_elsewhere: bool,
}

impl Interface {
    /// Each namespace numbers its own interfaces, so the two ends of a pair can have the same number.
    pub fn is_paired(&self) -> bool {
        self.peer != self.index || self.peer_elsewhere
    }
}

/// `struct ifinfomsg`.
const LINK_HEADER: usize = 16;
const NETNSID: u16 = 37;
/// The kernel answers at once; a dump that it leaves silent for this long is given up.
const PATIENCE: Duration = Duration::from_secs(10);
/// A dump during which interfaces changed is asked for again, this many times in all.
const ATTEMPTS: usize = 5;

/// The interfaces of the namespace that this process is in now.
pub fn interfaces() -> io::Result<Vec<Interface>> {
    // a new socket each time, since it stays in the namespace where it was opened
    let mut client = Client::new(SockProtocol::NetlinkRoute, PATIENCE);
    let mut interfaces = Vec::new();
    let result = retry_interrupted(ATTEMPTS, || {
        interfaces.clear();
        client.dump(
            libc::RTM_GETLINK,
            &[0; LINK_HEADER],
            &mut |kind, payload| {
                if kind == libc::RTM_NEWLINK {
                    interfaces.extend(interface(payload));
                }
                Ok(())
            },
        )
    });
    match result {
        // if it changes every time, what was seen last is the best there is
        Ok(()) | Err(Error::Interrupted) => Ok(interfaces),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn interface(payload: &[u8]) -> Option<Interface> {
    let index = u32_at(payload, 4)?;
    // the kernel leaves the peer out when it has the number of the interface itself
    let mut interface = Interface {
        name: Vec::new(),
        index,
        peer: index,
        peer_elsewhere: false,
    };
    for attribute in attributes(payload.get(LINK_HEADER..)?).map_while(Result::ok) {
        match attribute.kind {
            libc::IFLA_IFNAME => interface.name = attribute.string().ok()?.to_vec(),
            libc::IFLA_LINK => interface.peer = u32_at(attribute.value, 0)?,
            NETNSID => interface.peer_elsewhere = true,
            _ => {}
        }
    }
    (!interface.name.is_empty()).then_some(interface)
}

#[cfg(test)]
mod tests {
    use super::*;
    use netlink::testing::attribute;

    fn new_link(index: u32, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut payload = vec![0; LINK_HEADER];
        payload[4..8].copy_from_slice(&index.to_ne_bytes());
        payload.extend(attributes.concat());
        payload
    }

    #[test]
    fn the_links_of_a_dump() {
        let name = |name: &[u8]| attribute(libc::IFLA_IFNAME, name);
        let peer = attribute(libc::IFLA_LINK, &9u32.to_ne_bytes());
        let elsewhere = attribute(NETNSID, &0u32.to_ne_bytes());
        let links = [
            new_link(1, &[name(b"lo\0")]),
            new_link(2, &[name(b"eth0\0"), peer, elsewhere.clone()]),
            new_link(3, &[elsewhere, name(b"eth1\0")]),
        ];
        let seen: Vec<_> = links
            .iter()
            .map(|link| {
                let link = interface(link).unwrap();
                let paired = link.is_paired();
                (link.name, link.index, link.peer, paired)
            })
            .collect();
        let expected = [
            (b"lo".to_vec(), 1, 1, false),
            (b"eth0".to_vec(), 2, 9, true),
            (b"eth1".to_vec(), 3, 3, true),
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn the_kernel_has_a_loopback_interface() {
        let links = interfaces().unwrap();
        assert!(
            links
                .iter()
                .any(|link| link.name == b"lo" && !link.is_paired())
        );
    }

    #[test]
    fn a_cut_link_is_not_a_crash() {
        let whole = new_link(1, &[attribute(libc::IFLA_IFNAME, b"lo\0")]);
        for cut in 0..whole.len() {
            let _ = interface(&whole[..cut]);
        }
    }
}
