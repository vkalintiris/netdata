// SPDX-License-Identifier: GPL-3.0-or-later

//! A byte stream to the server: a domain socket or TCP, plain or under TLS. Every read and write
//! of it stops at a deadline, so that no server can hold the plugin by answering slowly forever.

use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::http;
use crate::server::{Address, Encryption, Server};
use crate::tls;

pub trait Stream: Read + Write {
    /// From now on, reads and writes fail after this moment.
    fn set_deadline(&mut self, deadline: Instant);
}

/// What the sockets of the standard library have in common.
trait Socket: Read + Write {
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()>;
}

impl Socket for UnixStream {
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))?;
        self.set_write_timeout(Some(timeout))
    }
}

impl Socket for TcpStream {
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))?;
        self.set_write_timeout(Some(timeout))
    }
}

struct Timed<S> {
    socket: S,
    deadline: Instant,
}

/// The time left, or an error when there is none.
fn left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(left)
}

impl<S: Socket> Timed<S> {
    /// Gives the next call what is left of the deadline.
    fn limit(&self) -> io::Result<()> {
        match self.socket.set_timeouts(left(self.deadline)?) {
            // macOS refuses options on a socket that the peer has closed. Nothing can block on it
            // then, and what the server sent is still there to read.
            Err(e) if cfg!(target_os = "macos") && e.kind() == io::ErrorKind::InvalidInput => {
                Ok(())
            }
            done => done,
        }
    }
}

impl<S: Socket> Read for Timed<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.limit()?;
        self.socket.read(buf)
    }
}

impl<S: Socket> Write for Timed<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.limit()?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

impl<S: Socket> Stream for Timed<S> {
    fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = deadline;
    }
}

pub type Connection = BufReader<Box<dyn Stream>>;

/// The `Host` header. `cupsd` refuses local requests that name anything but a local name.
pub fn host_header(address: &Address) -> String {
    match address {
        Address::Socket(_) => "localhost".to_string(),
        Address::Host { name, port } if name.contains(':') => format!("[{name}]:{port}"),
        Address::Host { name, port } => format!("{name}:{port}"),
    }
}

/// The addresses of a name. The resolver of the system takes no time limit, so it runs on a
/// thread of its own, which is left behind when it takes too long.
fn resolve(name: &str, port: u16, limit: Duration) -> io::Result<Vec<SocketAddr>> {
    let (found, answer) = mpsc::channel();
    let name = name.to_string();
    std::thread::Builder::new()
        .name("resolve".into())
        .spawn(move || {
            let addresses = (name.as_str(), port).to_socket_addrs();
            // nobody listens any more after the limit
            let _ = found.send(addresses.map(Iterator::collect));
        })?;
    answer
        .recv_timeout(limit)
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

fn connect(address: &Address, deadline: Instant) -> io::Result<Box<dyn Stream>> {
    match address {
        Address::Socket(path) => {
            let socket = UnixStream::connect(path)?;
            Ok(Box::new(Timed { socket, deadline }))
        }
        Address::Host { name, port } => {
            let mut last = io::Error::from(io::ErrorKind::AddrNotAvailable);
            for resolved in resolve(name, *port, left(deadline)?)? {
                match TcpStream::connect_timeout(&resolved, left(deadline)?) {
                    Ok(socket) => return Ok(Box::new(Timed { socket, deadline })),
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
    }
}

/// Whether something accepts connections at the address.
pub fn reachable(address: &Address, deadline: Instant) -> bool {
    connect(address, deadline).is_ok()
}

/// Opens a connection, under TLS when the settings or `secure` (the server asked) say so.
pub fn open(server: &Server, secure: bool, deadline: Instant) -> io::Result<Connection> {
    let socket = connect(&server.address, deadline)?;
    let stream = match server.encryption {
        Encryption::Always => tls::wrap(server, socket)?,
        Encryption::Required => upgrade(server, socket)?,
        Encryption::IfRequested | Encryption::Never if secure => upgrade(server, socket)?,
        Encryption::IfRequested | Encryption::Never => socket,
    };
    Ok(BufReader::new(stream))
}

/// TLS by HTTP upgrade (RFC 2817), which `cupsd` offers on its plain port.
fn upgrade(server: &Server, socket: Box<dyn Stream>) -> io::Result<Box<dyn Stream>> {
    let host = host_header(&server.address);
    let mut plain = BufReader::new(socket);
    http::send(
        plain.get_mut(),
        "OPTIONS *",
        &[
            ("Host", &host),
            ("Connection", "upgrade"),
            ("Upgrade", "TLS/1.2,TLS/1.1,TLS/1.0"),
        ],
        &[],
    )?;
    if http::receive_switch(&mut plain)? != 101 {
        return Err(io::Error::other("the server does not offer encryption"));
    }
    // the answer to OPTIONS itself comes under TLS
    let mut secured = BufReader::new(tls::wrap(server, plain.into_inner())?);
    http::receive(&mut secured)?;
    Ok(secured.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_from_a_server_that_has_closed() {
        let (socket, mut server) = UnixStream::pair().expect("a pair of sockets");
        server.write_all(b"answer").expect("the answer is sent");
        drop(server);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = String::new();
        Timed { socket, deadline }
            .read_to_string(&mut got)
            .expect("the answer is read");
        assert_eq!(got, "answer");
    }
}
