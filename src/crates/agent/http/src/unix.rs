// SPDX-License-Identifier: GPL-3.0-or-later
//! What the server asks of a Unix system.

use std::io;
use std::net::SocketAddr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use socket2::{Domain, Socket as NewSocket, Type};

use crate::conn::{Connection, Stream};
use crate::listen::RECEIVE_BUFFER;

pub(crate) use libc::{AF_INET, AI_PASSIVE, NI_NAMEREQD, SOCK_DGRAM, SOCK_STREAM};
pub(crate) use std::os::unix::net::UnixListener as StdUnixListener;
pub(crate) use tokio::net::{UnixListener, UnixStream};

/// How much of an answer the kernel is offered at once: it takes what its buffer has room for.
pub(crate) const MOST_PER_WRITE: usize = usize::MAX;

/// A socket of its own for who watches a connection.
pub(crate) type Socket = OwnedFd;

impl Stream {
    pub(crate) fn socket(&self) -> BorrowedFd<'_> {
        match self {
            Stream::Tcp(s) => s.as_fd(),
            Stream::Unix(s) => s.as_fd(),
            Stream::Tls(s) => s.get_ref().0.as_fd(),
        }
    }
}

/// For the options and addresses of the socket. Reading or writing it directly breaks TLS.
impl AsFd for Connection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.socket()
    }
}

/// What `poll` is asked for the end of what the other side sends. macOS tells it as `HUP`, and only who asks for that.
#[cfg(not(target_os = "macos"))]
const NO_MORE: PollFlags = PollFlags::RDHUP;
#[cfg(target_os = "macos")]
const NO_MORE: PollFlags = PollFlags::HUP;

/// Whether the other side has closed the connection, without consuming anything.
pub(crate) fn peer_closed(socket: &impl AsFd) -> bool {
    let mut fds = [PollFd::from_borrowed_fd(socket.as_fd(), NO_MORE)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut fds, Some(&now)).is_ok_and(|n| n > 0)
        && fds[0]
            .revents()
            .intersects(NO_MORE | PollFlags::HUP | PollFlags::ERR)
}

/// Whether [`peer_closed`] sees an end that waits behind bytes which nobody has read.
#[cfg(test)]
pub(crate) fn sees_past_unread(_: &impl AsFd) -> bool {
    true
}

/// Binds a socket that has [`nd_sys::reuse_closing_address`]. Here an address is never taken for a while after its
/// listener, so there is nothing to wait for.
pub fn bind_address(socket: &NewSocket, address: SocketAddr, _until: Instant) -> io::Result<()> {
    socket.bind(&address.into())
}

pub(crate) fn open_unix(
    path: &str,
    backlog: i32,
    user: Option<u32>,
) -> io::Result<StdUnixListener> {
    let socket = NewSocket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    let place = nd_files::make_place_for_socket(Path::new(path), user)?;
    // before the file is there: its path is not used again, which others may have replaced
    nd_sys::unix::allow_all_to_connect(&socket)?;
    place.bind(&socket)?;
    socket.listen(backlog)?;
    Ok(socket.into())
}

/// Whether a file of the dashboard may have this name. The general rules of [`crate::files`] are enough.
pub(crate) fn may_name(_name: &str) -> bool {
    true
}

/// Links in the web directory are followed wherever they lead, as in C.
pub(crate) fn stays_inside(_web_dir: &Path, _file: &str) -> bool {
    true
}

/// Whether a file cannot be read only for now.
pub(crate) fn is_busy(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ResourceBusy | io::ErrorKind::WouldBlock
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn a_unix_socket_has_its_mode_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        // what the umask leaves of all bits
        std::fs::write(dir.path().join("file"), "").unwrap();
        let mode = |name: &str| {
            let of = std::fs::symlink_metadata(dir.path().join(name)).unwrap();
            // systems differ about the right to execute a socket, which means nothing
            of.permissions().mode() & 0o666
        };
        // the second time there is an old socket
        for _ in 0..2 {
            open_unix(path.to_str().unwrap(), 5, None).unwrap();
            assert_eq!(mode("sock"), mode("file"));
        }
        // nothing but a socket is replaced
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(dir.path().join("file"), &path).unwrap();
        for name in ["sock", "file"] {
            let path = dir.path().join(name);
            assert!(open_unix(path.to_str().unwrap(), 5, None).is_err());
            assert!(path.metadata().unwrap().is_file());
        }
    }
}
