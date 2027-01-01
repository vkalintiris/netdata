// SPDX-License-Identifier: GPL-3.0-or-later
//! Two answers of the kernel of macOS about a process, read from their bytes: a socket (`struct socket_fdinfo` of
//! `sys/proc_info.h`) and the arguments (`KERN_PROCARGS2`). It needs no system, so its tests run everywhere.
//!
//! The kernel may give less than asked for, and the bytes of the arguments are whatever the process has in its memory:
//! no length is trusted.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The size of `struct socket_fdinfo`. Another one means that the kernel has another structure.
pub const SOCKET_SIZE: usize = 792;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transport {
    Tcp,
    Udp,
}

/// A socket of the network that a process has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenSocket {
    /// A number of the kernel that tells one socket from another, whoever holds it. Never zero.
    pub id: u64,
    pub transport: Transport,
    /// A socket of IPv6 has an address of IPv6, also when it talks IPv4: `::ffff:a.b.c.d`.
    pub local: SocketAddr,
    /// `None` without another side.
    pub remote: Option<SocketAddr>,
    /// Whether a socket of IPv6 without another side refuses IPv4; `None` for all others.
    pub v6_only: Option<bool>,
    /// One of `TCPS_*` in `netinet/tcp_fsm.h`; zero for UDP.
    pub state: u32,
    /// Bytes that wait. Of a listener they mean nothing.
    pub received: u32,
    pub to_send: u32,
    /// Connections that wait for `accept()`, and how many may. Only of a listener.
    pub waiting: u32,
    pub backlog: u32,
}

// the values of macOS, which are not those of the system that the tests may run on
const AF_INET: i32 = 2;
const AF_INET6: i32 = 30;
const SOCK_DGRAM: i32 = 2;
const IPPROTO_UDP: i32 = 17;
const SOCKINFO_IN: i32 = 1;
const SOCKINFO_TCP: i32 = 2;
const INI_IPV4: u8 = 1;

fn field<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

/// `None` when it is not a socket of TCP or UDP, or the bytes are not a whole answer.
///
/// The places are those of `offsetof()` in the header of the SDK of macOS 27.
pub fn socket(bytes: &[u8]) -> Option<OpenSocket> {
    if bytes.len() != SOCKET_SIZE {
        return None;
    }
    let int = |at| field(bytes, at).map(i32::from_ne_bytes);
    let number = |at| field(bytes, at).map(u32::from_ne_bytes);
    // `short`, which is never below zero in a queue
    let short = |at| {
        let value = field(bytes, at).map(i16::from_ne_bytes)?;
        Some(u32::try_from(value).unwrap_or(0))
    };

    let transport = match int(256)? {
        SOCKINFO_TCP => Transport::Tcp,
        SOCKINFO_IN if int(176)? == SOCK_DGRAM && matches!(int(180)?, 0 | IPPROTO_UDP) => {
            Transport::Udp
        }
        _ => return None,
    };
    let family = int(184)?;
    let [versions] = field(bytes, 288)?;
    let address = |at: usize| -> Option<IpAddr> {
        // an address of IPv4 is in the last four of the sixteen bytes
        let v4 = Ipv4Addr::from(field::<4>(bytes, at + 12)?);
        match family {
            AF_INET => Some(v4.into()),
            AF_INET6 if versions == INI_IPV4 => Some(v4.to_ipv6_mapped().into()),
            AF_INET6 => Some(without_scope(field(bytes, at)?).into()),
            _ => None,
        }
    };
    // the ports are `int`s that begin with the two bytes as they go over the wire
    let port = |at| field(bytes, at).map(u16::from_be_bytes);

    let local = SocketAddr::new(address(312)?, port(268)?);
    let remote = SocketAddr::new(address(296)?, port(264)?);
    let remote = (remote.port() != 0).then_some(remote);
    let v6_only = (family == AF_INET6 && remote.is_none()).then_some(versions & INI_IPV4 == 0);
    Some(OpenSocket {
        id: field(bytes, 160)
            .map(u64::from_ne_bytes)
            .filter(|id| *id != 0)?,
        transport,
        local,
        remote,
        v6_only,
        state: match transport {
            Transport::Tcp => number(344)?,
            Transport::Udp => 0,
        },
        received: number(208)?,
        to_send: number(232)?,
        waiting: short(194)?,
        backlog: short(198)?,
    })
}

/// The kernel keeps the number of the interface in the third and fourth byte of an address that is only good on one link:
/// it is no part of the address.
fn without_scope(mut address: [u8; 16]) -> Ipv6Addr {
    let [first, second, ..] = address;
    let is_of_a_link = (first == 0xfe && second & 0xc0 == 0x80)
        || (first == 0xff && matches!(second & 0x0f, 1 | 2));
    if is_of_a_link {
        address[2..4].fill(0);
    }
    address.into()
}

/// The arguments from the value of `KERN_PROCARGS2`, each with a zero at its end, and no more than `limit` bytes.
///
/// The value is the number of arguments, the path of the program, zeros up to a multiple of eight, the arguments, and
/// then the environment with no mark in between. So exactly as many strings are taken as there are arguments, empty ones
/// too. `None` when the value does not look like that: then nothing of it is shown.
///
/// A process that writes over its own arguments changes where they end; `ps` has no other way either.
pub fn arguments(value: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (count, rest) = value.split_first_chunk()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let path = rest.iter().position(|byte| *byte == 0)?;
    // without a path this is the end of a value that did not fit
    if count == 0 || path == 0 {
        return None;
    }
    // the first argument may be empty, so the zeros before it cannot just be skipped
    let first = (path + 1).next_multiple_of(8);
    if rest.get(path..first)?.iter().any(|byte| *byte != 0) {
        return None;
    }
    let mut strings = rest.get(first..)?.split_inclusive(|byte| *byte == 0);
    let mut arguments = Vec::new();
    for _ in 0..count {
        // a string without its zero is not whole
        let Some(string) = strings.next().filter(|string| string.ends_with(&[0])) else {
            break;
        };
        arguments.extend_from_slice(string);
        if arguments.len() >= limit {
            arguments.truncate(limit);
            break;
        }
    }
    Some(arguments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bytes: &mut [u8], at: usize, value: &[u8]) {
        bytes[at..at + value.len()].copy_from_slice(value);
    }

    /// An answer for a socket; addresses are the sixteen bytes of the kernel.
    fn answer(kind: i32, family: i32, versions: u8, local: &str, remote: &str) -> Vec<u8> {
        let mut bytes = vec![0; SOCKET_SIZE];
        put(&mut bytes, 160, &7u64.to_ne_bytes());
        put(
            &mut bytes,
            176,
            &if kind == 1 { 2i32 } else { 1 }.to_ne_bytes(),
        );
        put(&mut bytes, 184, &family.to_ne_bytes());
        put(&mut bytes, 194, &1i16.to_ne_bytes());
        put(&mut bytes, 198, &128i16.to_ne_bytes());
        put(&mut bytes, 208, &3u32.to_ne_bytes());
        put(&mut bytes, 232, &4u32.to_ne_bytes());
        put(&mut bytes, 256, &kind.to_ne_bytes());
        put(&mut bytes, 288, &[versions]);
        put(&mut bytes, 344, &1u32.to_ne_bytes());
        for (address, port_at, at) in [(local, 268, 312), (remote, 264, 296)] {
            let address: SocketAddr = address.parse().unwrap();
            put(&mut bytes, port_at, &address.port().to_be_bytes());
            match address.ip() {
                IpAddr::V4(v4) => put(&mut bytes, at + 12, &v4.octets()),
                IpAddr::V6(v6) => put(&mut bytes, at, &v6.octets()),
            }
        }
        bytes
    }

    fn at(address: &str) -> SocketAddr {
        address.parse().unwrap()
    }

    #[test]
    fn a_listener_of_both_families() {
        let found = socket(&answer(2, 30, 3, "[::]:80", "[::]:0")).unwrap();
        assert_eq!((found.id, found.transport), (7, Transport::Tcp));
        assert_eq!((found.local, found.remote), (at("[::]:80"), None));
        assert_eq!(found.v6_only, Some(false));
        assert_eq!((found.state, found.waiting, found.backlog), (1, 1, 128));
        let only = socket(&answer(2, 30, 2, "[::]:80", "[::]:0")).unwrap();
        assert_eq!(only.v6_only, Some(true));
    }

    #[test]
    fn a_caller_of_ipv4_of_a_socket_of_ipv6_is_mapped() {
        let bytes = answer(2, 30, 1, "192.0.2.1:80", "198.51.100.2:5000");
        let found = socket(&bytes).unwrap();
        assert_eq!(found.local, at("[::ffff:192.0.2.1]:80"));
        assert_eq!(found.remote, Some(at("[::ffff:198.51.100.2]:5000")));
        assert_eq!(found.v6_only, None);
        assert_eq!((found.received, found.to_send), (3, 4));
    }

    #[test]
    fn an_address_of_a_link_has_no_number_of_its_interface() {
        for (kept, shown) in [
            ("fe80:c::1", "fe80::1"),
            ("ff02:4::fb", "ff02::fb"),
            ("ff01:4::1", "ff01::1"),
            ("fd00:4::1", "fd00:4::1"),
            ("ff05:4::1", "ff05:4::1"),
        ] {
            let bytes = answer(2, 30, 2, &format!("[{kept}]:80"), &format!("[{kept}]:90"));
            let found = socket(&bytes).unwrap();
            assert_eq!(found.local, at(&format!("[{shown}]:80")), "{kept}");
            assert_eq!(found.remote, Some(at(&format!("[{shown}]:90"))), "{kept}");
        }
    }

    #[test]
    fn udp_and_ipv4() {
        let found = socket(&answer(1, 2, 1, "127.0.0.1:53", "0.0.0.0:0")).unwrap();
        assert_eq!((found.transport, found.state), (Transport::Udp, 0));
        assert_eq!((found.local, found.remote), (at("127.0.0.1:53"), None));
        assert_eq!(found.v6_only, None);
    }

    #[test]
    fn what_is_not_a_whole_socket_of_tcp_or_udp_is_left_out() {
        let good = answer(1, 2, 1, "127.0.0.1:53", "0.0.0.0:0");
        for size in [0, 100, SOCKET_SIZE - 1] {
            assert_eq!(socket(&good[..size]), None);
        }
        assert_eq!(socket(&[good.clone(), vec![0]].concat()), None);
        let changed = |at: usize, value: i32| {
            let mut bytes = good.clone();
            put(&mut bytes, at, &value.to_ne_bytes());
            socket(&bytes)
        };
        // another kind, a raw socket, ICMP, a socket of Unix
        for (at, value) in [(256, 3), (176, 3), (180, 1), (184, 1)] {
            assert_eq!(changed(at, value), None, "{at}");
        }
        let mut anonymous = good.clone();
        put(&mut anonymous, 160, &0u64.to_ne_bytes());
        assert_eq!(socket(&anonymous), None);
    }

    /// A value of `KERN_PROCARGS2`: the path, its padding, and the strings.
    fn value(count: i32, path: &str, strings: &[&str]) -> Vec<u8> {
        let mut value = count.to_ne_bytes().to_vec();
        value.extend(path.bytes());
        value.resize(4 + (path.len() + 1).next_multiple_of(8), 0);
        for string in strings {
            value.extend(string.bytes());
            value.push(0);
        }
        value
    }

    #[test]
    fn arguments_end_at_their_number() {
        let of = |count, path, strings: &[&str]| arguments(&value(count, path, strings), 100);
        let environment = "SECRET=1";
        for (count, strings, expected) in [
            (2, &["sleep", "5", environment][..], &b"sleep\x005\0"[..]),
            (2, &["", "5", environment], b"\x005\0"),
            (4, &["", "", "a", "", environment], b"\0\0a\0\0"),
            (1, &["", environment], b"\0"),
        ] {
            for path in ["/bin/x", "/bin/seven!", "/bin/eight!!"] {
                assert_eq!(of(count, path, strings).as_deref(), Some(expected));
            }
        }
        // fewer strings than it says
        assert_eq!(of(9, "/bin/x", &["a"]).as_deref(), Some(&b"a\0"[..]));
    }

    #[test]
    fn a_value_that_looks_otherwise_gives_nothing() {
        let good = value(1, "/bin/x", &["x", "SECRET=1"]);
        assert_eq!(arguments(&good, 100).as_deref(), Some(&b"x\0"[..]));
        // cut anywhere: never more than the arguments
        for size in 0..good.len() {
            let cut = arguments(&good[..size], 100);
            assert!(cut.is_none_or(|found| found.is_empty() || found == b"x\0"));
        }
        // the end of a value that did not fit has no path
        assert_eq!(arguments(&[1, 0, 0, 0, 0, 0, 0, 0, b'S', 0], 100), None);
        // no zeros up to the multiple of eight
        assert_eq!(arguments(b"\x01\0\0\0/x\0SECRET=1\0", 100), None);
        for count in [0, -1] {
            assert_eq!(arguments(&value(count, "/bin/x", &["x"]), 100), None);
        }
        let long = value(2, "/bin/x", &["aaaa", "bbbb"]);
        assert_eq!(arguments(&long, 3).as_deref(), Some(&b"aaa"[..]));
    }
}
