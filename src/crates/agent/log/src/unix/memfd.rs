// SPDX-License-Identifier: GPL-3.0-or-later
//! The way of the journal for what does not fit in a datagram.

use std::io::{self, IoSlice};
use std::os::fd::{AsFd as _, AsRawFd as _, OwnedFd};
use std::os::unix::net::UnixDatagram;

use nix::fcntl::{FcntlArg, SealFlag, fcntl};
use nix::sys::memfd::{MFdFlags, memfd_create};
use nix::sys::socket::{ControlMessage, sendmsg};

use super::service::flags;

/// A memory file with `data`, that nothing can change any more and that children do not inherit.
fn sealed_memfd(data: &[u8]) -> io::Result<OwnedFd> {
    let flags = MFdFlags::MFD_ALLOW_SEALING | MFdFlags::MFD_CLOEXEC;
    let memfd = memfd_create(c"journald", flags)?;
    let mut rest = data;
    while !rest.is_empty() {
        let n = nix::unistd::write(memfd.as_fd(), rest)?;
        rest = rest.get(n..).unwrap_or_default();
    }
    // journald before version 255 takes no file that could still be sealed further
    let seals = SealFlag::F_SEAL_SEAL
        | SealFlag::F_SEAL_SHRINK
        | SealFlag::F_SEAL_GROW
        | SealFlag::F_SEAL_WRITE;
    fcntl(memfd.as_fd(), FcntlArg::F_ADD_SEALS(seals))?;
    Ok(memfd)
}

/// Passes `data` to the journal in a sealed memory file, for what does not fit in a datagram.
pub(super) fn send_memfd(socket: &UnixDatagram, data: &[u8], wait: bool) -> io::Result<()> {
    let memfd = sealed_memfd(data)?;

    let fds = [memfd.as_raw_fd()];
    let empty: [IoSlice<'_>; 0] = [];
    sendmsg::<()>(
        socket.as_raw_fd(),
        &empty,
        &[ControlMessage::ScmRights(&fds)],
        flags(wait),
        None,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_file_is_not_inherited() {
        let memfd = sealed_memfd(b"MESSAGE=x\n").unwrap();
        let flags = fcntl(memfd.as_fd(), FcntlArg::F_GETFD).unwrap();
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }
}
