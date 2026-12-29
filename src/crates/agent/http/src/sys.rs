//! The Linux calls that std does not offer, through safe crates.

use std::net::SocketAddr;
use std::os::fd::BorrowedFd;

use dns_lookup::{AddrInfoHints, getaddrinfo, getnameinfo};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Resource, getrlimit};
use socket2::{Domain, Socket, Type};

/// The name of an address, only when it has one.
pub(crate) fn reverse_lookup(addr: SocketAddr) -> Option<String> {
    getnameinfo(&addr, libc::NI_NAMEREQD)
        .ok()
        .map(|(host, _service)| host)
}

/// Whether the other side has closed the connection, without consuming anything.
pub(crate) fn peer_closed(fd: BorrowedFd<'_>) -> bool {
    let mut fds = [PollFd::from_borrowed_fd(fd, PollFlags::RDHUP)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut fds, Some(&now)).is_ok_and(|n| n > 0)
        && fds[0]
            .revents()
            .intersects(PollFlags::RDHUP | PollFlags::HUP | PollFlags::ERR)
}

/// The soft limit of open files.
pub(crate) fn open_files_limit() -> usize {
    getrlimit(Resource::Nofile)
        .current
        .map_or(usize::MAX, |limit| {
            usize::try_from(limit).unwrap_or(usize::MAX)
        })
}

/// Bytes of memory that the machine has.
pub(crate) fn total_memory() -> u64 {
    let info = rustix::system::sysinfo();
    (info.totalram as u64).saturating_mul(info.mem_unit.into())
}

/// The index of a network interface, 0 when there is none of that name.
pub(crate) fn interface_index(name: &str) -> u32 {
    // the question is asked through any socket
    Socket::new(Domain::IPV4, Type::DGRAM, None)
        .ok()
        .and_then(|socket| rustix::net::netdevice::name_to_index(&socket, name).ok())
        .unwrap_or(0)
}

/// The port of a service name from the services database.
pub(crate) fn service_port(name: &str, udp: bool) -> Option<u16> {
    let hints = AddrInfoHints {
        flags: libc::AI_PASSIVE,
        address: libc::AF_INET,
        socktype: if udp {
            libc::SOCK_DGRAM
        } else {
            libc::SOCK_STREAM
        },
        protocol: 0,
    };
    let mut entries = getaddrinfo(None, Some(name), Some(hints)).ok()?;
    entries.find_map(Result::ok).map(|e| e.sockaddr.port())
}
