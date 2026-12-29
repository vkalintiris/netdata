// SPDX-License-Identifier: GPL-3.0-or-later
//! The network side: UDP datagrams, and TCP or unix streams of lines.

use std::{
    io,
    net::{SocketAddr, ToSocketAddrs},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use nd_base::Seconds;
use nd_http::{BindKind, Binding};
use parking_lot::Mutex;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    net::{TcpListener, UdpSocket, UnixListener},
    sync::Semaphore,
    task::JoinSet,
};

use crate::{aggregator::Statsd, options::Options};

/// The largest datagram, and the longest line of a stream.
const BUFFER: usize = 65535;
/// What `listen-sockets.c` asks of the kernel.
const RECEIVE_BUFFER: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerError;

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("STATSD: no statsd sockets to listen to")
    }
}

impl std::error::Error for ServerError {}

enum Listener {
    Udp(std::net::UdpSocket),
    Tcp(std::net::TcpListener),
    Unix(std::os::unix::net::UnixListener),
}

/// The open sockets of `bind to`.
pub struct Server {
    listeners: Vec<Listener>,
    idle: Option<Duration>,
    max_streams: usize,
}

fn open_inet(address: SocketAddr, udp: bool, backlog: i32) -> io::Result<Listener> {
    let (kind, protocol) = if udp {
        (Type::DGRAM, Protocol::UDP)
    } else {
        (Type::STREAM, Protocol::TCP)
    };
    let socket = Socket::new(Domain::for_address(address), kind, Some(protocol))?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    // the kernel caps it; a failure leaves the default
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.bind(&address.into())?;
    Ok(if udp {
        Listener::Udp(socket.into())
    } else {
        socket.listen(backlog)?;
        Listener::Tcp(socket.into())
    })
}

fn open_unix(path: &str, backlog: i32) -> io::Result<Listener> {
    use std::os::unix::fs::PermissionsExt;

    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    // a socket file left behind by a previous run
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::error!("STATSD: cannot remove '{path}': {e}");
    }
    socket.bind(&SockAddr::unix(path)?)?;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)) {
        tracing::error!("STATSD: cannot chmod '{path}': {e}");
    }
    socket.listen(backlog)?;
    Ok(Listener::Unix(socket.into()))
}

/// The port of `name` in the text of a services database: `name port/protocol [alias...] [# comment]`.
fn service_port(services: &str, name: &str, udp: bool) -> Option<u16> {
    let protocol = if udp { "udp" } else { "tcp" };
    services.lines().find_map(|line| {
        let mut words = line.split('#').next()?.split_ascii_whitespace();
        let official = words.next()?;
        let (port, of) = words.next()?.split_once('/')?;
        if of != protocol || !(official == name || words.any(|alias| alias == name)) {
            return None;
        }
        port.parse().ok()
    })
}

/// The addresses of an internet entry. `services` is the services database, read when the port is a name.
fn addresses(binding: &Binding, services: impl Fn() -> String) -> io::Result<Vec<SocketAddr>> {
    let udp = binding.kind == BindKind::Udp;
    let port = binding
        .port
        .parse()
        .ok()
        .or_else(|| service_port(&services(), &binding.port, udp))
        .ok_or_else(|| io::Error::other("unknown port or service"))?;
    let mut all: Vec<SocketAddr> = match &binding.host {
        None => vec![
            SocketAddr::from(([0u8; 4], port)),
            SocketAddr::from(([0u16; 8], port)),
        ],
        Some(host) => (host.as_str(), port).to_socket_addrs()?.collect(),
    };
    if let Some(interface) = &binding.interface {
        match nix::net::if_::if_nametoindex(interface.as_str()) {
            Ok(index) => {
                for address in &mut all {
                    if let SocketAddr::V6(v6) = address {
                        v6.set_scope_id(index);
                    }
                }
            }
            Err(e) => tracing::error!("STATSD: no network interface named '{interface}': {e}"),
        }
    }
    Ok(all)
}

impl Server {
    /// Opens every address of `bind to`. What fails is logged and skipped; it is an error when nothing opens.
    pub fn bind(options: &Options) -> Result<Self, ServerError> {
        let mut listeners = Vec::new();
        for binding in Binding::parse_list(&options.bind_to, options.default_port) {
            let backlog = options.listen_backlog;
            if binding.kind == BindKind::Unix {
                let path = binding.host.as_deref().unwrap_or_default();
                match open_unix(path, backlog) {
                    Ok(listener) => listeners.push(listener),
                    Err(e) => tracing::error!("STATSD: cannot listen on unix:{path}: {e}"),
                }
                continue;
            }
            let services = || std::fs::read_to_string("/etc/services").unwrap_or_default();
            let addresses = match addresses(&binding, services) {
                Ok(addresses) => addresses,
                Err(e) => {
                    tracing::error!(
                        "STATSD: cannot resolve {:?}:{}: {e}",
                        binding.host,
                        binding.port
                    );
                    continue;
                }
            };
            for address in addresses {
                match open_inet(address, binding.kind == BindKind::Udp, backlog) {
                    Ok(listener) => listeners.push(listener),
                    Err(e) => tracing::error!("STATSD: cannot listen on {address}: {e}"),
                }
            }
        }
        if listeners.is_empty() {
            return Err(ServerError);
        }
        Ok(Self {
            listeners,
            idle: (options.tcp_idle_timeout > 0)
                .then(|| Duration::from_secs(options.tcp_idle_timeout.into())),
            max_streams: options.max_tcp_sockets.min(Semaphore::MAX_PERMITS),
        })
    }

    /// The addresses of the internet sockets, and whether each is UDP.
    pub fn local_addresses(&self) -> Vec<(bool, SocketAddr)> {
        self.listeners
            .iter()
            .filter_map(|l| match l {
                Listener::Udp(s) => Some((true, s.local_addr().ok()?)),
                Listener::Tcp(s) => Some((false, s.local_addr().ok()?)),
                Listener::Unix(_) => None,
            })
            .collect()
    }

    /// Serves until the future is dropped, which closes the sockets and the connections.
    pub async fn run(self, statsd: Arc<Mutex<Statsd>>) -> io::Result<()> {
        let streams = Arc::new(Semaphore::new(self.max_streams));
        let mut tasks = JoinSet::new();
        for listener in self.listeners {
            let statsd = statsd.clone();
            let streams = streams.clone();
            let idle = self.idle;
            match listener {
                Listener::Udp(socket) => {
                    tasks.spawn(datagrams(UdpSocket::from_std(socket)?, statsd));
                }
                Listener::Tcp(socket) => {
                    let listener = TcpListener::from_std(socket)?;
                    tasks.spawn(async move {
                        let mut connections = JoinSet::new();
                        loop {
                            tokio::select! {
                                accepted = listener.accept() => match accepted {
                                    Ok((stream, _)) => {
                                        serve(&mut connections, stream, &statsd, &streams, idle);
                                    }
                                    Err(e) => accept_failed(e).await,
                                },
                                Some(_) = connections.join_next() => {}
                            }
                        }
                    });
                }
                Listener::Unix(socket) => {
                    let listener = UnixListener::from_std(socket)?;
                    tasks.spawn(async move {
                        let mut connections = JoinSet::new();
                        loop {
                            tokio::select! {
                                accepted = listener.accept() => match accepted {
                                    Ok((stream, _)) => {
                                        serve(&mut connections, stream, &statsd, &streams, idle);
                                    }
                                    Err(e) => accept_failed(e).await,
                                },
                                Some(_) = connections.join_next() => {}
                            }
                        }
                    });
                }
            }
        }
        while let Some(done) = tasks.join_next().await {
            done.map_err(io::Error::other)?;
        }
        Ok(())
    }
}

/// Out of file descriptors, most likely: wait for some to be released.
async fn accept_failed(e: io::Error) {
    tracing::error!("STATSD: accept() failed: {e}");
    tokio::time::sleep(Duration::from_millis(100)).await;
}

fn now() -> Seconds {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as Seconds)
}

async fn datagrams(socket: UdpSocket, statsd: Arc<Mutex<Statsd>>) {
    let mut buffer = vec![0; BUFFER];
    loop {
        match socket.recv(&mut buffer).await {
            Ok(length) => {
                let Some(datagram) = buffer.get(..length).filter(|d| !d.is_empty()) else {
                    continue;
                };
                let mut statsd = statsd.lock();
                statsd.network.udp_reads += 1;
                statsd.network.udp_packets += 1;
                statsd.network.udp_bytes += length as i64;
                statsd.process(datagram, now());
            }
            Err(e) => {
                statsd.lock().network.errors += 1;
                tracing::error!("STATSD: recv() on UDP socket failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn serve(
    connections: &mut JoinSet<()>,
    stream: impl AsyncRead + Unpin + Send + 'static,
    statsd: &Arc<Mutex<Statsd>>,
    streams: &Arc<Semaphore>,
    idle: Option<Duration>,
) {
    let Ok(permit) = streams.clone().try_acquire_owned() else {
        tracing::error!("STATSD: too many TCP clients, closing the new one");
        return;
    };
    let statsd = statsd.clone();
    connections.spawn(async move {
        lines(stream, &statsd, idle).await;
        drop(permit);
    });
}

/// Reads a stream until it ends, fails, stays silent too long, or sends a line that does not fit the buffer. What is
/// left without a newline is then taken as a line.
async fn lines(mut stream: impl AsyncRead + Unpin, statsd: &Mutex<Statsd>, idle: Option<Duration>) {
    {
        let mut statsd = statsd.lock();
        statsd.network.tcp_connects += 1;
        statsd.network.tcp_connected += 1;
    }
    let mut buffer = vec![0; BUFFER];
    let mut held = 0;
    while let Some(free) = buffer.get_mut(held..).filter(|f| !f.is_empty()) {
        let read = stream.read(free);
        let read = match idle {
            Some(limit) => match tokio::time::timeout(limit, read).await {
                Ok(read) => read,
                Err(_) => break,
            },
            None => read.await,
        };
        let length = match read {
            Ok(0) => break,
            Ok(length) => length,
            Err(e) => {
                statsd.lock().network.errors += 1;
                tracing::error!("STATSD: recv() on TCP socket failed: {e}");
                break;
            }
        };
        held += length;
        let data = buffer.get(..held).unwrap_or_default();
        let complete = data.iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
        {
            let mut statsd = statsd.lock();
            statsd.network.tcp_reads += 1;
            statsd.network.tcp_packets += 1;
            statsd.network.tcp_bytes += length as i64;
            statsd.process(data.get(..complete).unwrap_or_default(), now());
        }
        buffer.copy_within(complete..held, 0);
        held -= complete;
    }

    let mut statsd = statsd.lock();
    if held > 0 {
        statsd.network.errors += 1;
        tracing::debug!("STATSD: a client left an unterminated line");
        statsd.process(buffer.get(..held).unwrap_or_default(), now());
    }
    statsd.network.tcp_disconnects += 1;
    statsd.network.tcp_connected -= 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_names_as_ports() {
        let services = || "# comment\nstatsd 8125/udp metrics # both\nother 9/tcp\n".to_string();
        let ports = |entry| {
            let binding = Binding::parse(entry, 1);
            addresses(&binding, services)
                .map(|all| all.iter().map(SocketAddr::port).collect::<Vec<_>>())
                .ok()
        };
        assert_eq!(ports("udp:127.0.0.1:statsd"), Some(vec![8125]));
        assert_eq!(ports("udp:127.0.0.1:metrics"), Some(vec![8125]));
        assert_eq!(ports("tcp:127.0.0.1:other"), Some(vec![9]));
        assert_eq!(ports("tcp:127.0.0.1:statsd"), None);
        assert_eq!(ports("tcp:127.0.0.1:77"), Some(vec![77]));
    }
}
