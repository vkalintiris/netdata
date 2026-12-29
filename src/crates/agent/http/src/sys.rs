//! The few Linux calls that neither std nor socket2 offer.

use std::net::SocketAddr;
use std::os::fd::{AsRawFd, RawFd};

use socket2::{SockAddr, Socket};

/// The name of an address, only when it has one.
pub(crate) fn reverse_lookup(addr: SocketAddr) -> Option<String> {
    let addr = SockAddr::from(addr);
    let mut host = [0u8; libc::NI_MAXHOST as usize];
    // SAFETY: the address pointer and length come from a valid SockAddr, and the host buffer is
    // passed with its own length. No service buffer is requested.
    let rc = unsafe {
        libc::getnameinfo(
            addr.as_ptr().cast(),
            addr.len(),
            host.as_mut_ptr().cast(),
            host.len() as libc::socklen_t,
            std::ptr::null_mut(),
            0,
            libc::NI_NAMEREQD,
        )
    };
    if rc != 0 {
        return None;
    }
    let name = std::ffi::CStr::from_bytes_until_nul(&host).ok()?;
    name.to_str().ok().map(str::to_owned)
}

/// Do not wake the accept loop until the client has sent something.
pub(crate) fn defer_accept(socket: &Socket, seconds: i32) {
    // SAFETY: the fd is open for the lifetime of `socket`, and the option value is a c_int passed
    // with its size.
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_DEFER_ACCEPT,
            std::ptr::from_ref(&seconds).cast(),
            size_of::<i32>() as libc::socklen_t,
        );
    }
}

/// Whether the other side has closed the connection, without consuming anything.
pub(crate) fn peer_closed(fd: RawFd) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: one valid pollfd, and a zero timeout so the call cannot block.
    let n = unsafe { libc::poll(&mut poll, 1, 0) };
    n > 0 && poll.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0
}

/// The soft limit of open files.
pub(crate) fn open_files_limit() -> usize {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a valid pointer to an rlimit.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    if rc == 0 {
        usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX)
    } else {
        1024
    }
}

/// The index of a network interface, 0 when there is none of that name.
pub(crate) fn interface_index(name: &str) -> u32 {
    let Ok(name) = std::ffi::CString::new(name) else {
        return 0;
    };
    // SAFETY: a NUL terminated string that outlives the call.
    unsafe { libc::if_nametoindex(name.as_ptr()) }
}

/// The port of a service name from the services database.
pub(crate) fn service_port(name: &str, udp: bool) -> Option<u16> {
    let service = std::ffi::CString::new(name).ok()?;
    // SAFETY: an all zero addrinfo is a valid set of hints.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_INET;
    hints.ai_socktype = if udp {
        libc::SOCK_DGRAM
    } else {
        libc::SOCK_STREAM
    };
    hints.ai_flags = libc::AI_PASSIVE;
    let mut result: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: the service and hints are valid, and `result` receives a list that is freed below.
    let rc = unsafe { libc::getaddrinfo(std::ptr::null(), service.as_ptr(), &hints, &mut result) };
    if rc != 0 || result.is_null() {
        return None;
    }
    // SAFETY: a successful call returns at least one entry, and an AF_INET entry holds a
    // sockaddr_in. The list is not used after it is freed.
    unsafe {
        let port = u16::from_be((*(*result).ai_addr.cast::<libc::sockaddr_in>()).sin_port);
        libc::freeaddrinfo(result);
        Some(port)
    }
}
