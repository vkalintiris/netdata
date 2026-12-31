// SPDX-License-Identifier: GPL-3.0-or-later
//! The kernel's tables of sockets over netlink, as `ss` reads them; see `man 7 sock_diag`.
//!
//! One request is sent, and the kernel answers with many records: a `struct inet_diag_msg` of 72 bytes, and attributes.
//! Numbers are in the byte order of the machine, except for ports and addresses.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use netlink::{
    Client, Error, Record, SockProtocol, attributes, bytes_at, retry_interrupted, u32_at,
};
use nix::sys::socket::AddressFamily;

use super::tables::{Request, Table};
use crate::{Entry, Protocol, Queues, State, TcpInfo};

const SOCK_DIAG_BY_FAMILY: u16 = 20;

const SOCKET_LEN: usize = 72;

const INET_DIAG_INFO: u16 = 2;
const INET_DIAG_SKV6ONLY: u16 = 11;

const AF_INET: u8 = AddressFamily::Inet as u8;
const AF_INET6: u8 = AddressFamily::Inet6 as u8;
const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;

/// The kernel answers at once. If it is silent for this long, no answer will come.
const PATIENCE: Duration = Duration::from_secs(5);
/// A dump during which the table changed is asked for again, this many times in all, if the kernel says so. Kernels up
/// to 6.18 never do for sockets: one that comes or goes during a dump can be missing until the next one.
const ATTEMPTS: usize = 3;

/// The sockets of a table, in the network namespace that the calling thread is in.
pub fn read(table: Table, request: &Request, namespace: u64) -> Result<Vec<Entry>, Error> {
    let mut client = Client::new(SockProtocol::NetlinkSockDiag, PATIENCE);
    let body = encode(table, request);
    collect(table.protocol, namespace, |record| {
        client.dump(SOCK_DIAG_BY_FAMILY, &body, record)
    })
}

/// The sockets of one whole dump.
fn collect(
    protocol: Protocol,
    namespace: u64,
    mut dump: impl FnMut(&mut Record) -> Result<(), Error>,
) -> Result<Vec<Entry>, Error> {
    let mut entries = Vec::new();
    retry_interrupted(ATTEMPTS, || {
        entries.clear();
        dump(&mut |kind, record| {
            if kind == SOCK_DIAG_BY_FAMILY {
                let entry = decode_socket(record, protocol, namespace).ok_or(Error::Malformed)?;
                if entry.inode != 0 {
                    entries.push(entry);
                }
            }
            Ok(())
        })
    })?;
    Ok(entries)
}

/// The states to ask for, a bit for each.
fn states(protocol: Protocol, only_listeners: bool) -> u32 {
    let wanted = |state: &State| match (only_listeners, protocol) {
        (true, Protocol::Tcp) => *state == State::Listen,
        (true, Protocol::Udp) => *state == State::Close,
        // no process holds these, and a busy server has a great many of them
        (false, _) => !matches!(state, State::TimeWait | State::SynReceived),
    };
    State::ALL
        .iter()
        .filter(|state| wanted(state))
        .fold(0, |bits, state| bits | 1 << *state as u8)
}

/// `struct inet_diag_req_v2`: 8 bytes, and the 48 of a socket to look for, which a dump leaves empty.
fn encode(table: Table, request: &Request) -> [u8; 56] {
    let extensions = if request.tcp_info && table.protocol == Protocol::Tcp {
        1 << (INET_DIAG_INFO - 1)
    } else {
        0
    };
    let family = if table.v6 { AF_INET6 } else { AF_INET };
    let protocol = match table.protocol {
        Protocol::Tcp => IPPROTO_TCP,
        Protocol::Udp => IPPROTO_UDP,
    };
    let fields = [family, protocol, extensions, 0]
        .into_iter()
        .chain(states(table.protocol, request.only_listeners).to_ne_bytes());
    let mut body = [0; 56];
    for (to, from) in body.iter_mut().zip(fields) {
        *to = from;
    }
    body
}

fn decode_socket(message: &[u8], protocol: Protocol, namespace: u64) -> Option<Entry> {
    let family = *message.first()?;
    let state = State::from_number(*message.get(1)?)?;
    let endpoint = |port: usize, address: usize| {
        let port = u16::from_be_bytes(bytes_at(message, port)?);
        let ip = match family {
            AF_INET => IpAddr::from(Ipv4Addr::from(bytes_at::<4>(message, address)?)),
            AF_INET6 => IpAddr::from(Ipv6Addr::from(bytes_at::<16>(message, address)?)),
            _ => return None,
        };
        Some(SocketAddr::new(ip, port))
    };
    let receive = u32_at(message, 56)?;
    let send = u32_at(message, 60)?;
    let mut entry = Entry {
        protocol,
        state,
        local: endpoint(4, 8)?,
        remote: endpoint(6, 24)?,
        inode: u32_at(message, 68)?.into(),
        namespace,
        uid: Some(u32_at(message, 64)?),
        v6_only: None,
        queues: if state == State::Listen {
            Queues::Listener {
                waiting: receive,
                backlog: Some(send),
            }
        } else {
            Queues::Data { receive, send }
        },
        tcp_info: None,
    };
    // a damaged attribute ends the list, the socket stays
    for attribute in attributes(message.get(SOCKET_LEN..)?).map_while(Result::ok) {
        let value = attribute.value;
        match attribute.kind {
            INET_DIAG_SKV6ONLY => entry.v6_only = value.first().map(|only| *only != 0),
            // that of a listener has nothing to say about time or loss
            INET_DIAG_INFO if protocol == Protocol::Tcp && state != State::Listen => {
                entry.tcp_info = Some(decode_tcp_info(value));
            }
            _ => {}
        }
    }
    Some(entry)
}

/// Offsets in `struct tcp_info`. Newer kernels only add fields to its end, older ones send less.
mod tcp_info_offset {
    pub const RTT: usize = 68;
    pub const RCV_RTT: usize = 92;
    pub const TOTAL_RETRANS: usize = 100;
}

fn decode_tcp_info(info: &[u8]) -> TcpInfo {
    TcpInfo {
        rtt_us: u32_at(info, tcp_info_offset::RTT),
        receive_rtt_us: u32_at(info, tcp_info_offset::RCV_RTT),
        retransmissions: u32_at(info, tcp_info_offset::TOTAL_RETRANS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netlink::testing::attribute;
    use std::mem::offset_of;

    fn socket_record(family: u8, state: State, inode: u32, attributes: &[u8]) -> Vec<u8> {
        let mut socket = vec![family, state as u8, 0, 0];
        socket.extend(80u16.to_be_bytes());
        socket.extend(5000u16.to_be_bytes());
        for last in [1, 2] {
            let mut address = [0; 16];
            address[..4].copy_from_slice(&[10, 0, 0, last]);
            socket.extend(address);
        }
        socket.extend([0; 12]); // interface and cookie
        for number in [0, 11, 22, 1000, inode] {
            socket.extend(u32::to_ne_bytes(number));
        }
        assert_eq!(socket.len(), SOCKET_LEN);
        socket.extend(attributes);
        socket
    }

    fn decode(record: &[u8]) -> Option<Entry> {
        decode_socket(record, Protocol::Tcp, 7)
    }

    #[test]
    fn decodes_a_connection() {
        let mut info = [0; 104];
        info[68..72].copy_from_slice(&1500u32.to_ne_bytes());
        info[100..104].copy_from_slice(&3u32.to_ne_bytes());
        // an attribute that we do not know comes first
        let attributes = [attribute(99, b"abc"), attribute(INET_DIAG_INFO, &info)].concat();
        let record = socket_record(AF_INET, State::Established, 42, &attributes);
        assert_eq!(
            decode(&record),
            Some(Entry {
                protocol: Protocol::Tcp,
                state: State::Established,
                local: "10.0.0.1:80".parse().unwrap(),
                remote: "10.0.0.2:5000".parse().unwrap(),
                inode: 42,
                namespace: 7,
                uid: Some(1000),
                v6_only: None,
                queues: Queues::Data {
                    receive: 11,
                    send: 22
                },
                tcp_info: Some(TcpInfo {
                    rtt_us: Some(1500),
                    receive_rtt_us: Some(0),
                    retransmissions: Some(3),
                }),
            })
        );
    }

    #[test]
    fn decodes_a_listener_of_ipv6() {
        let attributes = [
            attribute(INET_DIAG_SKV6ONLY, &[0]),
            attribute(INET_DIAG_INFO, &[0; 104]),
        ]
        .concat();
        let record = socket_record(AF_INET6, State::Listen, 42, &attributes);
        let entry = decode(&record).unwrap();
        assert_eq!(entry.v6_only, Some(false));
        assert_eq!(entry.tcp_info, None);
        assert_eq!(
            entry.queues,
            Queues::Listener {
                waiting: 11,
                backlog: Some(22)
            }
        );
        assert_eq!(entry.local, "[a00:1::]:80".parse().unwrap());
    }

    #[test]
    fn an_old_kernel_sends_a_shorter_tcp_info() {
        let info = decode_tcp_info(&[0; 96]);
        assert_eq!(info.rtt_us, Some(0));
        assert_eq!(info.receive_rtt_us, Some(0));
        assert_eq!(info.retransmissions, None);
    }

    #[test]
    fn a_cut_record_is_not_a_socket_and_not_a_crash() {
        let attributes = attribute(INET_DIAG_INFO, &[0; 104]);
        let whole = socket_record(AF_INET, State::Established, 42, &attributes);
        for len in 0..SOCKET_LEN {
            assert_eq!(decode(&whole[..len]), None, "{len}");
        }
        for len in SOCKET_LEN..whole.len() {
            assert_eq!(decode(&whole[..len]).unwrap().tcp_info, None, "{len}");
        }
        // an attribute of length zero must not make it go round for ever
        let record = socket_record(AF_INET, State::Established, 42, &[0; 8]);
        assert!(decode(&record).is_some());
    }

    #[test]
    fn an_interrupted_dump_is_asked_again() {
        let socket = socket_record(AF_INET, State::Established, 42, &[]);
        for interruptions in 0..=ATTEMPTS {
            let mut asked = 0;
            let entries = collect(Protocol::Tcp, 7, |record| {
                asked += 1;
                record(SOCK_DIAG_BY_FAMILY, &socket)?;
                if asked <= interruptions {
                    Err(Error::Interrupted)
                } else {
                    Ok(())
                }
            });
            if interruptions < ATTEMPTS {
                assert_eq!(entries.unwrap().len(), 1);
            } else {
                assert_eq!(entries, Err(Error::Interrupted));
            }
            assert_eq!(asked, (interruptions + 1).min(ATTEMPTS));
        }
    }

    #[test]
    fn asks_only_for_the_states_that_are_needed() {
        assert_eq!(states(Protocol::Tcp, true), 1 << 10);
        assert_eq!(states(Protocol::Udp, true), 1 << 7);
        assert_eq!(states(Protocol::Tcp, false), 0b1111_1011_0110);
    }

    #[test]
    fn the_offsets_are_those_of_the_kernel() {
        assert_eq!(tcp_info_offset::RTT, offset_of!(libc::tcp_info, tcpi_rtt));
        assert_eq!(
            tcp_info_offset::RCV_RTT,
            offset_of!(libc::tcp_info, tcpi_rcv_rtt)
        );
        assert_eq!(
            tcp_info_offset::TOTAL_RETRANS,
            offset_of!(libc::tcp_info, tcpi_total_retrans)
        );
    }
}
