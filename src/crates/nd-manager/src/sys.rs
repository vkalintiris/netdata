// SPDX-License-Identifier: GPL-3.0-or-later

//! The system calls std does not wrap.

use std::io::{self, IoSliceMut};
use std::mem::{size_of, size_of_val, zeroed};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixDatagram;
use std::ptr;

pub fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

pub fn retry<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            other => return other,
        }
    }
}

pub fn socketpair(kind: libc::c_int) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: fds is valid for two descriptors, which are owned by nobody else on success.
    unsafe {
        check(libc::socketpair(
            libc::AF_UNIX,
            kind | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        ))?;
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

/// Neither end blocks.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: as in socketpair().
    unsafe {
        check(libc::pipe2(
            fds.as_mut_ptr(),
            libc::O_CLOEXEC | libc::O_NONBLOCK,
        ))?;
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

pub struct Packet {
    pub len: usize,
    pub fds: Vec<OwnedFd>,
    pub truncated: bool,
}

/// SCM_MAX_FD, the most one packet can carry.
const MAX_PACKET_FDS: usize = 253;

/// An aligned control buffer that holds every descriptor a packet can carry. The kernel closes those that do not fit,
/// on the receiving thread, and a close can block for as long as the sender of a descriptor likes.
type Control = [u64; 2 + (MAX_PACKET_FDS * size_of::<RawFd>()).div_ceil(8)];

/// Receives one packet without blocking. Every descriptor the kernel installed is owned by the result, so a packet
/// that is refused cannot leak any.
pub fn recv_packet(socket: BorrowedFd, buf: &mut [u8]) -> io::Result<Packet> {
    let mut control: Control = [0; _];
    let mut iov = [IoSliceMut::new(buf)];
    // SAFETY: msghdr is plain data; every pointer in it outlives the call; the control buffer is aligned for cmsghdr.
    unsafe {
        let mut msg: libc::msghdr = zeroed();
        msg.msg_iov = iov.as_mut_ptr().cast();
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = size_of::<Control>() as _;
        let flags = libc::MSG_CMSG_CLOEXEC | libc::MSG_DONTWAIT;
        let len = retry(|| {
            let n = libc::recvmsg(socket.as_raw_fd(), &mut msg, flags);
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        })?;

        let mut fds = Vec::new();
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let bytes = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                for i in 0..bytes / size_of::<RawFd>() {
                    fds.push(OwnedFd::from_raw_fd(ptr::read_unaligned(data.add(i))));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
        let truncated = msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0;
        Ok(Packet {
            len,
            fds,
            truncated,
        })
    }
}

/// Sends one packet with descriptors. Used by callers written in Rust and by the tests.
pub fn send_packet(socket: BorrowedFd, data: &[u8], fds: &[BorrowedFd]) -> io::Result<()> {
    if fds.len() > MAX_PACKET_FDS {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut control: Control = [0; _];
    let bytes = size_of_val(fds) as u32;
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut _,
        iov_len: data.len(),
    };
    // SAFETY: as in recv_packet(); BorrowedFd has the layout of RawFd.
    unsafe {
        let mut msg: libc::msghdr = zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(bytes) as _;
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(bytes) as _;
        ptr::copy_nonoverlapping(
            fds.as_ptr().cast::<u8>(),
            libc::CMSG_DATA(cmsg),
            bytes as usize,
        );
        retry(
            || check(libc::sendmsg(socket.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) as libc::c_int),
        )?;
    }
    Ok(())
}

/// Sends on a socket another process may have set up, so it blocks and raises signals only as told here.
pub fn send_now(socket: BorrowedFd, data: &[u8]) -> io::Result<usize> {
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    // SAFETY: data is valid for the length given.
    let n = unsafe { libc::send(socket.as_raw_fd(), data.as_ptr().cast(), data.len(), flags) };
    usize::try_from(n).map_err(|_| io::Error::last_os_error())
}

/// Sends one datagram to a Unix socket named as in NOTIFY_SOCKET: a path, or `@` and an abstract name. Never blocks.
pub fn send_to(socket: &UnixDatagram, address: &[u8], data: &[u8]) -> io::Result<()> {
    // SAFETY: sockaddr_un is plain data, and the length given covers only what was copied into it.
    unsafe {
        let mut to: libc::sockaddr_un = zeroed();
        // The last byte stays zero, because a path must end with one.
        if address.len() >= to.sun_path.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        to.sun_family = libc::AF_UNIX as _;
        ptr::copy_nonoverlapping(
            address.as_ptr(),
            to.sun_path.as_mut_ptr().cast(),
            address.len(),
        );
        if to.sun_path[0] == b'@' as libc::c_char {
            to.sun_path[0] = 0;
        }
        let size = std::mem::offset_of!(libc::sockaddr_un, sun_path) + address.len();
        let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
        let sent = libc::sendto(
            socket.as_raw_fd(),
            data.as_ptr().cast(),
            data.len(),
            flags,
            (&raw const to).cast(),
            size as _,
        );
        check(sent as libc::c_int).map(|_| ())
    }
}

/// Whether this is a Unix stream socket. Never blocks, whatever the descriptor is.
pub fn is_unix_stream(fd: BorrowedFd) -> bool {
    let option = |name| {
        let mut value: libc::c_int = 0;
        let mut size = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: value and size are valid for writing, and size is that of value.
        let ret = unsafe {
            libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                name,
                (&raw mut value).cast(),
                &mut size,
            )
        };
        (ret == 0).then_some(value)
    };
    option(libc::SO_DOMAIN) == Some(libc::AF_UNIX)
        && option(libc::SO_TYPE) == Some(libc::SOCK_STREAM)
}

#[repr(C)]
pub struct CapHeader {
    pub version: u32,
    pub pid: libc::c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CapData {
    pub effective: u32,
    pub permitted: u32,
    pub inheritable: u32,
}

/// _LINUX_CAPABILITY_VERSION_3 of the calling thread.
pub const CAP_HEADER: CapHeader = CapHeader {
    version: 0x2008_0522,
    pid: 0,
};

pub fn permitted_set() -> io::Result<u64> {
    let mut header = CAP_HEADER;
    let mut data = [CapData::default(); 2];
    // SAFETY: both pointers are valid for writing, and version 3 fills two entries.
    if unsafe { libc::syscall(libc::SYS_capget, &mut header, data.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(data[0].permitted as u64 | (data[1].permitted as u64) << 32)
}

pub fn bounding_set() -> u64 {
    // It fails for capabilities the kernel does not know.
    (0..64)
        .filter(|cap| prctl(libc::PR_CAPBSET_READ, *cap, 0) == 1)
        .fold(0, |set, cap| set | 1 << cap)
}

/// For the options that take numbers. The C function is variadic and reads longs, which plain literals are not.
pub fn prctl(option: libc::c_int, arg2: libc::c_ulong, arg3: libc::c_ulong) -> libc::c_int {
    let none: libc::c_ulong = 0;
    // SAFETY: no pointers are passed.
    unsafe { libc::prctl(option, arg2, arg3, none, none) }
}

/// Keeps the descriptors this process was started with, other than stdio, from the programs it starts.
pub fn close_inherited_on_exec() {
    // SAFETY: this changes no descriptor's owner. The limit is only read.
    unsafe {
        // CLOSE_RANGE_CLOEXEC needs Linux 5.11.
        let flags = libc::CLOSE_RANGE_CLOEXEC as libc::c_uint;
        if libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, flags) != 0 {
            (3..descriptor_limit())
                .for_each(|fd| _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC));
        }
    }
}

/// Above every descriptor there can be, or high enough to try each number below it.
pub fn descriptor_limit() -> RawFd {
    // SAFETY: limit is valid for writing.
    let limit = unsafe {
        let mut limit: libc::rlimit = zeroed();
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
        limit.rlim_cur
    };
    limit.min(1 << 20) as RawFd
}
