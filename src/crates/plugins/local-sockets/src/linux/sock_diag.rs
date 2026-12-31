// SPDX-License-Identifier: GPL-3.0-or-later
//! The kernel's tables of sockets over netlink, as `ss` reads them; see `man 7 sock_diag`.
//!
//! One request is sent, and the kernel answers with many messages: a header of 16 bytes, a `struct inet_diag_msg` of 72,
//! and attributes. Numbers are in the byte order of the machine, except for ports and addresses.

use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, OwnedFd};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::socket::{
    AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, recvmsg, sendto,
    setsockopt, socket, sockopt,
};
use nix::sys::time::TimeVal;

use super::tables::{Request, Table};
use crate::{Entry, Protocol, Queues, State, TcpInfo};

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_DUMP: u16 = 0x300;

const HEADER_LEN: usize = 16;
const SOCKET_LEN: usize = 72;

const INET_DIAG_INFO: u16 = 2;
const INET_DIAG_SKV6ONLY: u16 = 11;

const AF_INET: u8 = AddressFamily::Inet as u8;
const AF_INET6: u8 = AddressFamily::Inet6 as u8;
const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;

/// The kernel never makes a larger message for a dump.
const RECEIVE_BUFFER: usize = 64 * 1024;
/// The kernel answers at once. If it is silent for so long, no answer will come.
const PATIENCE: Duration = Duration::from_secs(5);

pub fn read(table: Table, request: &Request, namespace: u64) -> io::Result<Vec<Entry>> {
    let netlink = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkSockDiag,
    )?;
    let patience = TimeVal::new(PATIENCE.as_secs() as _, 0);
    setsockopt(&netlink, sockopt::ReceiveTimeout, &patience)?;
    let kernel = NetlinkAddr::new(0, 0);
    let message = encode(table, request);
    sendto(netlink.as_raw_fd(), &message, &kernel, MsgFlags::empty())?;

    let mut entries = Vec::new();
    let mut buffer = vec![0; RECEIVE_BUFFER];
    loop {
        let received = receive(&netlink, &mut buffer)?;
        if decode(received, table.protocol, namespace, &mut entries)? == Answer::Complete {
            return Ok(entries);
        }
    }
}

/// The next message of the kernel. In the namespace of a container its administrator can send to our socket too, and must
/// neither make up sockets nor hold us up.
fn receive<'a>(netlink: &OwnedFd, buffer: &'a mut [u8]) -> io::Result<&'a [u8]> {
    let deadline = Instant::now() + PATIENCE;
    let len = loop {
        if Instant::now() > deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut slices = [IoSliceMut::new(buffer)];
        match recvmsg::<NetlinkAddr>(netlink.as_raw_fd(), &mut slices, None, MsgFlags::empty()) {
            Ok(message) if message.address.is_none_or(|sender| sender.pid() != 0) => {}
            Ok(message) if message.flags.contains(MsgFlags::MSG_TRUNC) => return Err(damaged()),
            Ok(message) if message.bytes == 0 => {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(message) => break message.bytes,
            Err(Errno::EINTR) => {}
            Err(error) => return Err(error.into()),
        }
    };
    buffer.get(..len).ok_or_else(damaged)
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

fn encode(table: Table, request: &Request) -> Vec<u8> {
    // `struct inet_diag_req_v2`: 8 bytes, and the 48 of a socket to look for, which a dump leaves empty
    const REQUEST_LEN: usize = 56;
    let mut message = Vec::with_capacity(HEADER_LEN + REQUEST_LEN);
    message.extend(((HEADER_LEN + REQUEST_LEN) as u32).to_ne_bytes());
    message.extend(SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    message.extend((NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    message.extend([0; 8]); // sequence and port: there is only one request on this socket

    let extensions = if request.tcp_info && table.protocol == Protocol::Tcp {
        1 << (INET_DIAG_INFO - 1)
    } else {
        0
    };
    message.push(if table.v6 { AF_INET6 } else { AF_INET });
    message.push(match table.protocol {
        Protocol::Tcp => IPPROTO_TCP,
        Protocol::Udp => IPPROTO_UDP,
    });
    message.push(extensions);
    message.push(0);
    message.extend(states(table.protocol, request.only_listeners).to_ne_bytes());
    message.resize(HEADER_LEN + REQUEST_LEN, 0);
    message
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Complete,
    ToBeContinued,
}

/// Takes the sockets from what one `recv` gave.
fn decode(
    mut data: &[u8],
    protocol: Protocol,
    namespace: u64,
    entries: &mut Vec<Entry>,
) -> io::Result<Answer> {
    while !data.is_empty() {
        let len = u32_at(data, 0).ok_or_else(damaged)? as usize;
        let kind = u16_at(data, 4).ok_or_else(damaged)?;
        let payload = data.get(HEADER_LEN..len).ok_or_else(damaged)?;
        match kind {
            // a dump may fail at its end, and says so here
            NLMSG_DONE => {
                return match i32_at(payload, 0) {
                    Some(error) if error < 0 => Err(io::Error::from_raw_os_error(-error)),
                    None if !payload.is_empty() => Err(damaged()),
                    _ => Ok(Answer::Complete),
                };
            }
            NLMSG_ERROR => {
                let error = i32_at(payload, 0).ok_or_else(damaged)?;
                return Err(io::Error::from_raw_os_error(error.saturating_neg()));
            }
            SOCK_DIAG_BY_FAMILY => {
                let entry = decode_socket(payload, protocol, namespace).ok_or_else(damaged)?;
                if entry.inode != 0 {
                    entries.push(entry);
                }
            }
            _ => {}
        }
        data = data.get(len.next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(Answer::ToBeContinued)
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
    let mut attributes = message.get(SOCKET_LEN..)?;
    while let Some((kind, value)) = next_attribute(&mut attributes) {
        match kind {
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

fn next_attribute<'a>(attributes: &mut &'a [u8]) -> Option<(u16, &'a [u8])> {
    let len = usize::from(u16_at(attributes, 0)?);
    let kind = u16_at(attributes, 2)?;
    let value = attributes.get(4..len)?;
    *attributes = attributes
        .get(len.next_multiple_of(4)..)
        .unwrap_or_default();
    Some((kind, value))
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

fn bytes_at<const N: usize>(data: &[u8], offset: usize) -> Option<[u8; N]> {
    data.get(offset..)?.first_chunk().copied()
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    bytes_at(data, offset).map(u16::from_ne_bytes)
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    bytes_at(data, offset).map(u32::from_ne_bytes)
}

fn i32_at(data: &[u8], offset: usize) -> Option<i32> {
    bytes_at(data, offset).map(i32::from_ne_bytes)
}

fn damaged() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the kernel's answer about sockets cannot be understood",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    fn message(kind: u16, payload: &[u8]) -> Vec<u8> {
        let mut message = Vec::new();
        message.extend(((HEADER_LEN + payload.len()) as u32).to_ne_bytes());
        message.extend(kind.to_ne_bytes());
        message.extend([0; 10]);
        message.extend(payload);
        message.resize(message.len().next_multiple_of(4), 0);
        message
    }

    fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
        let mut attribute = Vec::new();
        attribute.extend((4 + value.len() as u16).to_ne_bytes());
        attribute.extend(kind.to_ne_bytes());
        attribute.extend(value);
        attribute.resize(attribute.len().next_multiple_of(4), 0);
        attribute
    }

    fn socket_message(family: u8, state: State, inode: u32, attributes: &[u8]) -> Vec<u8> {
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
        message(SOCK_DIAG_BY_FAMILY, &socket)
    }

    fn decode_all(data: &[u8]) -> io::Result<(Answer, Vec<Entry>)> {
        let mut entries = Vec::new();
        let answer = decode(data, Protocol::Tcp, 7, &mut entries)?;
        Ok((answer, entries))
    }

    #[test]
    fn decodes_a_connection() {
        let mut info = [0; 104];
        info[68..72].copy_from_slice(&1500u32.to_ne_bytes());
        info[100..104].copy_from_slice(&3u32.to_ne_bytes());
        // an attribute that we do not know comes first
        let attributes = [attribute(99, b"abc"), attribute(INET_DIAG_INFO, &info)].concat();
        let data = [
            socket_message(AF_INET, State::Established, 42, &attributes),
            socket_message(AF_INET, State::FinWait2, 0, &[]),
            message(NLMSG_DONE, &0i32.to_ne_bytes()),
        ]
        .concat();
        let (answer, entries) = decode_all(&data).unwrap();
        assert_eq!(answer, Answer::Complete);
        assert_eq!(
            entries,
            [Entry {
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
            }]
        );
    }

    #[test]
    fn decodes_a_listener_of_ipv6() {
        let attributes = [
            attribute(INET_DIAG_SKV6ONLY, &[0]),
            attribute(INET_DIAG_INFO, &[0; 104]),
        ]
        .concat();
        let data = socket_message(AF_INET6, State::Listen, 42, &attributes);
        let (answer, entries) = decode_all(&data).unwrap();
        assert_eq!(answer, Answer::ToBeContinued);
        assert_eq!(entries[0].v6_only, Some(false));
        assert_eq!(entries[0].tcp_info, None);
        assert_eq!(
            entries[0].queues,
            Queues::Listener {
                waiting: 11,
                backlog: Some(22)
            }
        );
        assert_eq!(entries[0].local, "[a00:1::]:80".parse().unwrap());
    }

    #[test]
    fn an_old_kernel_sends_a_shorter_tcp_info() {
        let info = decode_tcp_info(&[0; 96]);
        assert_eq!(info.rtt_us, Some(0));
        assert_eq!(info.receive_rtt_us, Some(0));
        assert_eq!(info.retransmissions, None);
    }

    #[test]
    fn the_end_may_carry_an_error() {
        let decode = |kind, payload: &[u8]| decode_all(&message(kind, payload));
        assert_eq!(decode(NLMSG_DONE, &[]).unwrap().0, Answer::Complete);
        for kind in [NLMSG_DONE, NLMSG_ERROR] {
            let error = decode(kind, &(-libc::ENOENT).to_ne_bytes()).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
            let error = decode(kind, &[1, 2]).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn a_cut_message_is_an_error_and_not_a_crash() {
        let whole = socket_message(
            AF_INET,
            State::Established,
            42,
            &attribute(INET_DIAG_INFO, &[0; 104]),
        );
        for len in 1..whole.len() {
            assert!(decode_all(&whole[..len]).is_err(), "{len}");
        }
        // lengths of zero must not make it go round for ever
        assert!(decode_all(&[0; 64]).is_err());
        let data = socket_message(AF_INET, State::Established, 42, &[0; 8]);
        assert_eq!(decode_all(&data).unwrap().1.len(), 1);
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
