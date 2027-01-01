// SPDX-License-Identifier: GPL-3.0-or-later
//! What the server asks of Windows. There are no unix sockets: std and tokio offer none.

use std::io;
use std::mem::MaybeUninit;
use std::net::SocketAddr;
use std::os::windows::io::{AsRawSocket, AsSocket, BorrowedSocket, OwnedSocket};
use std::path::Path;
use std::pin::Pin;
use std::ptr::null_mut;
use std::task::{Context, Poll};
use std::thread::sleep;
use std::time::Instant;

use socket2::{SockRef, Socket as NewSocket};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Networking::WinSock::{
    self, SIO_TCP_INFO, SOCKET, TCP_INFO_v0, TCPSTATE, TCPSTATE_CLOSE_WAIT, TCPSTATE_CLOSED,
    TCPSTATE_CLOSING, TCPSTATE_LAST_ACK, TCPSTATE_TIME_WAIT, WSAIoctl,
};

use crate::conn::{Connection, Stream};
use crate::win_rules;

pub(crate) use windows_sys::Win32::Networking::WinSock::{SOCK_DGRAM, SOCK_STREAM};

pub(crate) const AF_INET: i32 = WinSock::AF_INET as i32;
pub(crate) const AI_PASSIVE: i32 = WinSock::AI_PASSIVE as i32;
pub(crate) const NI_NAMEREQD: i32 = WinSock::NI_NAMEREQD as i32;

/// How much of an answer the kernel is offered at once. It takes all of a write while its buffer is not full, however
/// large: a client that never reads would have its whole answer in the kernel, and none of it would be counted. With
/// 64 KiB a large answer takes three times as long over loopback, with this no longer than in one write.
pub(crate) const MOST_PER_WRITE: usize = 256 * 1024;

/// A socket of its own for who watches a connection.
pub(crate) type Socket = OwnedSocket;

/// There is none.
pub(crate) enum StdUnixListener {}
/// There is none.
pub(crate) enum UnixListener {}
/// There is none.
pub(crate) enum UnixStream {}

impl UnixListener {
    pub(crate) fn from_std(socket: StdUnixListener) -> io::Result<Self> {
        match socket {}
    }

    pub(crate) async fn accept(&self) -> io::Result<(UnixStream, ())> {
        match *self {}
    }
}

impl AsyncRead for UnixStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match *self {}
    }
}

impl AsyncWrite for UnixStream {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        match *self {}
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
}

impl Stream {
    pub(crate) fn socket(&self) -> BorrowedSocket<'_> {
        match self {
            Stream::Tcp(s) => s.as_socket(),
            Stream::Unix(s) => match *s {},
            Stream::Tls(s) => s.get_ref().0.as_socket(),
        }
    }
}

/// For the options and addresses of the socket. Reading or writing it directly breaks TLS.
impl AsSocket for Connection {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        self.stream.socket()
    }
}

/// The state of a TCP connection. Windows 10 1703 and newer tell it.
fn tcp_state(socket: &impl AsSocket) -> Option<TCPSTATE> {
    let version: u32 = 0;
    let mut info = TCP_INFO_v0::default();
    let mut returned = 0;
    // SAFETY: the socket is open while it is borrowed, both buffers are ours and of the sizes given, and without an
    // OVERLAPPED the call ends before it returns
    let result = unsafe {
        WSAIoctl(
            socket.as_socket().as_raw_socket() as SOCKET,
            SIO_TCP_INFO,
            (&raw const version).cast(),
            size_of_val(&version) as u32,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            &raw mut returned,
            null_mut(),
            None,
        )
    };
    (result == 0).then_some(info.State)
}

/// Whether the other side has closed the connection, without consuming anything.
pub(crate) fn peer_closed(socket: &impl AsSocket) -> bool {
    // the state also shows an end that waits behind bytes which nobody has read
    if let Some(state) = tcp_state(socket) {
        return [
            TCPSTATE_CLOSE_WAIT,
            TCPSTATE_CLOSED,
            TCPSTATE_CLOSING,
            TCPSTATE_LAST_ACK,
            TCPSTATE_TIME_WAIT,
        ]
        .contains(&state);
    }
    // an older system: the end is seen once nothing waits before it. The sockets of tokio do not block
    match SockRef::from(socket).peek(&mut [MaybeUninit::uninit()]) {
        Ok(read) => read == 0,
        Err(error) => error.kind() != io::ErrorKind::WouldBlock,
    }
}

/// Binds a socket that has [`nd_sys::reuse_closing_address`]. The address of a listener that just ended can be refused
/// while its connections are open, so it is tried again until `until`.
pub fn bind_address(socket: &NewSocket, address: SocketAddr, until: Instant) -> io::Result<()> {
    win_rules::retry_while_taken(until, sleep, || socket.bind(&address.into()))
}

pub(crate) fn open_unix(_: &str, _: i32, _: Option<u32>) -> io::Result<StdUnixListener> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "unix sockets are not supported on Windows, use an address and a port",
    ))
}

/// Whether a file of the dashboard may have this name.
pub(crate) fn may_name(name: &str) -> bool {
    win_rules::names_a_file(name)
}

/// Whether the file is below the web directory after all links and junctions on the way to it.
pub(crate) fn stays_inside(web_dir: &Path, file: &str) -> bool {
    let real = |path| std::fs::canonicalize(path);
    let inside = real(Path::new(file)).and_then(|file| Ok(file.starts_with(real(web_dir)?)));
    match inside {
        Ok(true) => return true,
        Ok(false) => tracing::warn!("not serving '{file}': it is outside of the web directory"),
        Err(e) => tracing::warn!("not serving '{file}': cannot tell where it is: {e}"),
    }
    false
}

/// Whether a file cannot be read only for now: another program has it open and shares it with nobody.
pub(crate) fn is_busy(error: &io::Error) -> bool {
    [ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION]
        .iter()
        .any(|code| error.raw_os_error() == Some(code.cast_signed()))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn a_junction_does_not_lead_out_of_the_web_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (web, outside) = (dir.path().join("web"), dir.path().join("outside"));
        std::fs::create_dir_all(web.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(web.join("sub").join("a"), "").unwrap();
        std::fs::write(outside.join("secret"), "").unwrap();
        // a junction needs no right, unlike a symbolic link
        for (link, target) in [("out", &outside), ("in", &web.join("sub"))] {
            let made = Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(web.join(link))
                .arg(target)
                .output()
                .unwrap();
            assert!(made.status.success());
        }
        let at = |name: &str| format!("{}/{name}", web.display());
        assert!(stays_inside(&web, &at("sub/a")));
        assert!(stays_inside(&web, &at("in/a")));
        assert!(!stays_inside(&web, &at("out/secret")));
    }
}
