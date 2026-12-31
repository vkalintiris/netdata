// SPDX-License-Identifier: GPL-3.0-or-later
//! The TCP and UDP sockets that processes have open (`struct kinfo_file`), and what TCP and UDP know of them in their
//! control blocks (`struct xtcpcb` and `xinpcb`).
//!
//! The records are long and little of them is needed, so this reads single fields. Their places are those of `offsetof()`
//! in the headers of 14.4, 14.5 and 15.2, which agree on them.

use std::ffi::{CStr, c_int};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use super::sysctl;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transport {
    Tcp,
    Udp,
}

/// A socket that a process has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenSocket {
    /// Where the kernel has its control block, which tells one socket from another.
    pub block: u64,
    pub transport: Transport,
    pub local: SocketAddr,
    /// `None` without another side.
    pub remote: Option<SocketAddr>,
    /// Bytes that wait. Of a listener they mean nothing.
    pub received: u32,
    pub to_send: u32,
}

/// What a control block says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlBlock {
    pub block: u64,
    pub ipv4: bool,
    pub ipv6: bool,
    /// Connections that wait for `accept()`, and how many may.
    pub waiting: u32,
    pub backlog: u32,
    /// Only of TCP.
    pub tcp: Option<Tcp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tcp {
    /// One of `TCPS_*` in `netinet/tcp_fsm.h`.
    pub state: u32,
    /// Segments sent again.
    pub retransmitted: u32,
}

fn field<const N: usize>(record: &[u8], at: usize) -> Option<[u8; N]> {
    record.get(at..)?.first_chunk().copied()
}
fn u32_at(record: &[u8], at: usize) -> Option<u32> {
    field(record, at).map(u32::from_ne_bytes)
}
fn u64_at(record: &[u8], at: usize) -> Option<u64> {
    field(record, at).map(u64::from_ne_bytes)
}

/// The sockets of a process. For one of another user it takes root.
pub fn of_process(pid: i32) -> io::Result<Vec<OpenSocket>> {
    let numbers = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_FILEDESC,
        pid,
    ];
    Ok(open_sockets(&sysctl::bytes_of(&numbers)?))
}

/// Each record begins with its size.
fn open_sockets(mut files: &[u8]) -> Vec<OpenSocket> {
    let mut sockets = Vec::new();
    while let Some(size) = u32_at(files, 0).filter(|size| *size > 0)
        && let Some((file, rest)) = files.split_at_checked(size as usize)
    {
        sockets.extend(open_socket(file));
        files = rest;
    }
    sockets
}

/// `None` when it is something else, or not on the network.
fn open_socket(file: &[u8]) -> Option<OpenSocket> {
    const KF_TYPE_SOCKET: u32 = 2;
    const SOCKADDR_STORAGE: usize = 128;
    if u32_at(file, 4)? != KF_TYPE_SOCKET {
        return None;
    }
    let transport = match c_int::try_from(u32_at(file, 44)?).ok()? {
        libc::IPPROTO_TCP => Transport::Tcp,
        libc::IPPROTO_UDP => Transport::Udp,
        _ => return None,
    };
    Some(OpenSocket {
        block: u64_at(file, 304).filter(|block| *block != 0)?,
        transport,
        local: address(file.get(48..)?)?,
        remote: address(file.get(48 + SOCKADDR_STORAGE..)?),
        received: u32_at(file, 332)?,
        to_send: u32_at(file, 32)?,
    })
}

/// A `sockaddr_in` or `sockaddr_in6`.
fn address(sockaddr: &[u8]) -> Option<SocketAddr> {
    let [family] = field(sockaddr, 1)?;
    let ip: IpAddr = match c_int::from(family) {
        libc::AF_INET => Ipv4Addr::from(field::<4>(sockaddr, 4)?).into(),
        libc::AF_INET6 => Ipv6Addr::from(field::<16>(sockaddr, 8)?).into(),
        _ => return None,
    };
    let port = field(sockaddr, 2).map(u16::from_be_bytes)?;
    Some(SocketAddr::new(ip, port))
}

/// The control blocks of the network that this process is in: jails with a network of their own have others.
pub fn control_blocks(transport: Transport) -> io::Result<Vec<ControlBlock>> {
    let name: &CStr = match transport {
        Transport::Tcp => c"net.inet.tcp.pcblist",
        Transport::Udp => c"net.inet.udp.pcblist",
    };
    Ok(blocks_in(&sysctl::bytes(name)?, transport))
}

/// Before and after the records there is a `struct xinpgen`, with its size at the same place but shorter than they are.
fn blocks_in(mut list: &[u8], transport: Transport) -> Vec<ControlBlock> {
    let mut blocks = Vec::new();
    while let Some(size) = u64_at(list, 0).filter(|size| *size > 0)
        && let Ok(size) = usize::try_from(size)
        && let Some((record, rest)) = list.split_at_checked(size)
    {
        blocks.extend(control_block(record, transport));
        list = rest;
    }
    blocks
}

fn control_block(record: &[u8], transport: Transport) -> Option<ControlBlock> {
    const INP_IPV4: u8 = 1;
    const INP_IPV6: u8 = 2;
    // the `xinpcb` in a `xtcpcb` comes after the size of the whole
    let (inpcb, tcp) = match transport {
        Transport::Udp => (record, None),
        Transport::Tcp => {
            let tcp = Tcp {
                state: u32_at(record, 568)?,
                retransmitted: u32_at(record, 580)?,
            };
            (record.get(8..)?, Some(tcp))
        }
    };
    let [versions] = field(inpcb, 392)?;
    Some(ControlBlock {
        // zero when no socket is left, as after the end of a connection
        block: u64_at(inpcb, 24).filter(|block| *block != 0)?,
        ipv4: versions & INP_IPV4 != 0,
        ipv6: versions & INP_IPV6 != 0,
        waiting: u32_at(inpcb, 112)?,
        backlog: u32_at(inpcb, 120)?,
        tcp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream, UdpSocket};

    fn own() -> Vec<OpenSocket> {
        of_process(nix::unistd::getpid().as_raw()).unwrap()
    }

    #[test]
    fn a_connection_has_two_sides_and_a_listener_one() {
        for ip in ["127.0.0.1", "::1"] {
            let listener = TcpListener::bind((ip, 0)).unwrap();
            let there = listener.local_addr().unwrap();
            let client = TcpStream::connect(there).unwrap();
            let here = client.local_addr().unwrap();

            let sockets = own();
            let find = |local| sockets.iter().find(|s| s.local == local).unwrap();
            let blocks = control_blocks(Transport::Tcp).unwrap();
            let block = |of: &OpenSocket| *blocks.iter().find(|b| b.block == of.block).unwrap();

            assert_eq!(find(here).transport, Transport::Tcp);
            assert_eq!(find(here).remote, Some(there));
            let connected = block(find(here));
            assert_eq!(connected.tcp.unwrap().state, 4);
            assert_eq!(
                (connected.ipv4, connected.ipv6),
                (here.is_ipv4(), here.is_ipv6())
            );

            assert!(find(there).remote.is_none_or(|remote| remote.port() == 0));
            let listening = block(find(there));
            assert_eq!(listening.tcp.unwrap().state, 1);
            // nobody accepted the client
            assert_eq!(listening.waiting, 1);
            assert_eq!(listening.backlog, 128);
        }
    }

    #[test]
    fn bytes_wait_in_a_socket_of_udp() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let place = receiver.local_addr().unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.send_to(b"12345", place).unwrap();
        // the kernel may deliver it later
        receiver.peek(&mut [0; 8]).unwrap();
        let found = own().into_iter().find(|s| s.local == place).unwrap();
        assert_eq!(found.transport, Transport::Udp);
        assert!(found.received >= 5);
        let blocks = control_blocks(Transport::Udp).unwrap();
        let block = blocks.iter().find(|b| b.block == found.block).unwrap();
        assert_eq!((block.ipv4, block.ipv6, block.tcp), (true, false, None));
    }

    #[test]
    fn a_list_that_is_cut_ends_there() {
        for size in [0, 3, 8, 400] {
            assert_eq!(open_sockets(&vec![1; size]), []);
            assert_eq!(blocks_in(&vec![1; size], Transport::Tcp), []);
        }
    }
}
