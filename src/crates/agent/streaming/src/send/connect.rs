// SPDX-License-Identifier: GPL-3.0-or-later
//! A connection to a parent, over TCP or a local socket, with or without TLS.

use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use dns_lookup::{AddrInfoHints, SockType, getaddrinfo};
use rustls::pki_types::ServerName;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, UnixStream, lookup_host},
    sync::OnceCell,
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_rustls::TlsConnector;

use super::{
    address::{Address, Port, Target},
    tls::{self, Trust},
};

/// When an address does not answer for so long the next one is tried too, as in C.
const NEXT_ADDRESS_AFTER: Duration = Duration::from_millis(250);

pub(crate) trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

pub(crate) struct Connection {
    pub stream: Box<dyn Stream>,
    /// None for a local socket.
    pub ends: Option<Ends>,
    pub tls: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ends {
    pub local: SocketAddr,
    pub peer: SocketAddr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ConnectError {
    #[error("the destination has no host, or its port is not valid")]
    NoHost,
    #[error("the name of the host or of the port cannot be resolved")]
    Resolve,
    #[error("the connection was refused")]
    Refused,
    #[error("timeout")]
    Timeout,
    #[error("the certificate is not valid")]
    Certificate,
    #[error("the TLS handshake failed")]
    Tls,
    #[error("the connection failed")]
    Other,
}

pub(crate) struct Connector {
    trust: Trust,
    default_port: u16,
    config: OnceCell<Option<TlsConnector>>,
}

impl Connector {
    pub fn new(trust: Trust, default_port: u16) -> Self {
        Self {
            trust,
            default_port,
            config: OnceCell::new(),
        }
    }

    pub async fn connect(
        &self,
        address: &Address,
        limit: Duration,
    ) -> Result<Connection, ConnectError> {
        timeout(limit, self.connect_unlimited(address))
            .await
            .map_err(|_| ConnectError::Timeout)?
    }

    async fn connect_unlimited(&self, address: &Address) -> Result<Connection, ConnectError> {
        match address.target.as_ref().ok_or(ConnectError::NoHost)? {
            Target::Socket(path) => {
                let stream = UnixStream::connect(path)
                    .await
                    .map_err(|_| ConnectError::Refused)?;
                self.secure(address.tls, "localhost", stream, None).await
            }
            Target::Host {
                host,
                interface,
                port,
            } => {
                let port = match port {
                    None => self.default_port,
                    Some(Port::Number(port)) => *port,
                    Some(Port::Service(name)) => service_port(name.clone()).await?,
                };
                let addresses = resolve(host, interface.as_deref(), port).await?;
                let stream = first_to_answer(addresses).await?;
                // lines are sent in batches already
                let _ = stream.set_nodelay(true);
                let ends = match (stream.local_addr(), stream.peer_addr()) {
                    (Ok(local), Ok(peer)) => Some(Ends { local, peer }),
                    _ => return Err(ConnectError::Other),
                };
                self.secure(address.tls, host, stream, ends).await
            }
        }
    }

    async fn secure(
        &self,
        tls: bool,
        host: &str,
        stream: impl Stream + 'static,
        ends: Option<Ends>,
    ) -> Result<Connection, ConnectError> {
        if !tls {
            return Ok(Connection {
                stream: Box::new(stream),
                ends,
                tls,
            });
        }
        let config = self.config.get_or_init(|| async {
            let trust = self.trust.clone();
            let loaded = tokio::task::spawn_blocking(move || tls::load(&trust)).await;
            match loaded {
                Ok(Ok(config)) => Some(TlsConnector::from(config)),
                Ok(Err(error)) => {
                    tracing::error!("cannot set up TLS for streaming: {error}");
                    None
                }
                Err(_) => None,
            }
        });
        let connector = config.await.as_ref().ok_or(ConnectError::Tls)?;
        let name = ServerName::try_from(host.to_string()).map_err(|_| ConnectError::NoHost)?;
        let stream = connector.connect(name, stream).await.map_err(|error| {
            tracing::debug!("TLS with '{host}': {error}");
            if tls::is_certificate_error(&error) {
                ConnectError::Certificate
            } else {
                ConnectError::Tls
            }
        })?;
        Ok(Connection {
            stream: Box::new(stream),
            ends,
            tls,
        })
    }
}

/// The port of a service, from the database of the system.
async fn service_port(name: String) -> Result<u16, ConnectError> {
    let hints = AddrInfoHints {
        socktype: SockType::Stream.into(),
        ..AddrInfoHints::default()
    };
    // it reads files, or asks a server
    let found = tokio::task::spawn_blocking(move || {
        let mut entries = getaddrinfo(None, Some(&name), Some(hints)).ok()?;
        entries.find_map(Result::ok)
    });
    let found = found.await.ok().flatten();
    Ok(found.ok_or(ConnectError::Resolve)?.sockaddr.port())
}

async fn resolve(
    host: &str,
    interface: Option<&str>,
    port: u16,
) -> Result<Vec<SocketAddr>, ConnectError> {
    let found: Vec<_> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => lookup_host((host, port))
            .await
            .map_err(|_| ConnectError::Resolve)?
            .collect(),
    };
    let scope = interface.and_then(|name| {
        let index = nix::net::if_::if_nametoindex(name).ok();
        if index.is_none() {
            tracing::error!("there is no network interface '{name}': going on without it");
        }
        index
    });
    let mut found = alternate_families(found);
    if let Some(scope) = scope {
        for address in &mut found {
            if let SocketAddr::V6(v6) = address {
                v6.set_scope_id(scope);
            }
        }
    }
    if found.is_empty() {
        return Err(ConnectError::Resolve);
    }
    Ok(found)
}

/// Keeps the preferences of the resolver, but does not try all addresses of a family that may not work first.
fn alternate_families(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let prefers_v6 = addresses.first().is_some_and(SocketAddr::is_ipv6);
    let (mut preferred, mut others): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv6() == prefers_v6);
    let mut ordered = Vec::with_capacity(preferred.len() + others.len());
    let (mut preferred, mut others) = (preferred.drain(..), others.drain(..));
    loop {
        match (preferred.next(), others.next()) {
            (None, None) => return ordered,
            pair => ordered.extend([pair.0, pair.1].into_iter().flatten()),
        }
    }
}

/// Dropping the set aborts the attempts that are not needed any more.
async fn first_to_answer(addresses: Vec<SocketAddr>) -> Result<TcpStream, ConnectError> {
    let mut left = addresses.into_iter();
    let mut attempts: JoinSet<io::Result<TcpStream>> = JoinSet::new();
    let mut error = ConnectError::Refused;
    loop {
        let has_more = match left.next() {
            Some(address) => {
                attempts.spawn(TcpStream::connect(address));
                true
            }
            None => false,
        };
        loop {
            tokio::select! {
                done = attempts.join_next() => match done {
                    Some(Ok(Ok(stream))) => return Ok(stream),
                    Some(Ok(Err(failed))) => {
                        error = match failed.kind() {
                            io::ErrorKind::TimedOut => ConnectError::Timeout,
                            _ => ConnectError::Refused,
                        };
                        if has_more { break }
                    }
                    Some(Err(_)) => if has_more { break },
                    None => return Err(error),
                },
                () = sleep(NEXT_ADDRESS_AFTER), if has_more => break,
            }
        }
    }
}

/// The network interface with this address. It tells the parent which uplink of a machine with several is used.
pub(crate) fn interface_of(address: IpAddr) -> Option<String> {
    nix::ifaddrs::getifaddrs().ok()?.find_map(|entry| {
        let of = entry.address?;
        let ip = match (of.as_sockaddr_in(), of.as_sockaddr_in6()) {
            (Some(v4), _) => IpAddr::V4(v4.ip()),
            (_, Some(v6)) => IpAddr::V6(v6.ip()),
            _ => return None,
        };
        (ip == address.to_canonical()).then_some(entry.interface_name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_alternate() {
        let list = |texts: &[&str]| -> Vec<SocketAddr> {
            texts.iter().map(|text| text.parse().unwrap()).collect()
        };
        let given = list(&["[::1]:1", "[::2]:1", "[::3]:1", "1.1.1.1:1", "2.2.2.2:1"]);
        let expected = list(&["[::1]:1", "1.1.1.1:1", "[::2]:1", "2.2.2.2:1", "[::3]:1"]);
        assert_eq!(alternate_families(given), expected);
    }

    #[tokio::test]
    async fn a_service_that_nobody_knows() {
        let found = service_port("no such service".into()).await;
        assert_eq!(found, Err(ConnectError::Resolve));
    }

    #[test]
    fn loopback_has_an_interface() {
        assert!(interface_of("127.0.0.1".parse().unwrap()).is_some());
        assert_eq!(interface_of("192.0.2.77".parse().unwrap()), None);
    }
}
