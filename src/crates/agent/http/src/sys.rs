//! The system calls that std does not offer, through safe crates.

use std::net::SocketAddr;
use std::os::fd::BorrowedFd;

use dns_lookup::{AddrInfoHints, getaddrinfo, getnameinfo};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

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
    nd_sys::open_files_limits().map_or(usize::MAX, |(soft, _)| {
        usize::try_from(soft).unwrap_or(usize::MAX)
    })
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
