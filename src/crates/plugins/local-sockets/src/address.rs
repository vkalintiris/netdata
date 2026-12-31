// SPDX-License-Identifier: GPL-3.0-or-later
//! What an address says about where its host is.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Where an address belongs. IPv4 addresses inside of IPv6 count as the IPv4 address that they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressSpace {
    /// No address: `0.0.0.0` or `::`.
    Zero,
    Loopback,
    Multicast,
    /// Not routed in the internet: private, link-local and reserved ranges.
    Private,
    Public,
}

impl AddressSpace {
    pub fn of(address: IpAddr) -> Self {
        let address = address.to_canonical();
        if address.is_unspecified() {
            Self::Zero
        } else if address.is_loopback() {
            Self::Loopback
        } else if address.is_multicast() {
            Self::Multicast
        } else if match address {
            IpAddr::V4(v4) => is_private_v4(v4),
            IpAddr::V6(v6) => is_private_v6(v6),
        } {
            Self::Private
        } else {
            Self::Public
        }
    }

    /// The name that the Functions of Netdata show.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::Loopback => "loopback",
            Self::Multicast => "multicast",
            Self::Private => "private",
            Self::Public => "public",
        }
    }
}

fn is_private_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    address.is_private()
        || address.is_link_local()
        || a == 0
        // for protocols (192.0.0.0/24) and for documentation (192.0.2.0/24)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
}

fn is_private_v6(address: Ipv6Addr) -> bool {
    address.is_unicast_link_local() || address.is_unique_local()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_belong_to_a_space() {
        for (address, space) in [
            ("0.0.0.0", "zero"),
            ("::", "zero"),
            ("127.3.2.1", "loopback"),
            ("::1", "loopback"),
            ("::ffff:127.0.0.1", "loopback"),
            ("224.0.0.251", "multicast"),
            ("ff02::fb", "multicast"),
            ("10.1.2.3", "private"),
            ("172.16.0.1", "private"),
            ("172.31.255.255", "private"),
            ("172.32.0.1", "public"),
            ("192.168.1.1", "private"),
            ("::ffff:192.168.1.1", "private"),
            ("169.254.169.254", "private"),
            ("192.0.2.1", "private"),
            ("192.0.32.1", "public"),
            ("fe80::1", "private"),
            ("fd00::1", "private"),
            ("8.8.8.8", "public"),
            ("2001:4860:4860::8888", "public"),
        ] {
            let parsed = address.parse().unwrap();
            assert_eq!(AddressSpace::of(parsed).as_str(), space, "{address}");
        }
    }
}
