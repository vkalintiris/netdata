// SPDX-License-Identifier: GPL-3.0-or-later
//! Destinations, connections and the HTTP request around a batch.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket, lookup_host};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::config::{Connector, Instance, Transport};

mod reply;
mod services;

/// What a server answered to one request.
pub(crate) struct Reply {
    pub(crate) status: u16,
    /// Whether the connection can take another request.
    pub(crate) reusable: bool,
    /// The start of the body.
    pub(crate) excerpt: String,
}

/// What is kept of a reply; a longer one ends its connection.
const REPLY_MAX: usize = 65_536;

/// The largest payload of a UDP datagram over IPv4.
const DATAGRAM_MAX: usize = 65_507;

#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// TLS that encrypts and accepts any certificate, which is what the C daemon does when it exports.
pub fn tls_without_verification() -> Result<Arc<ClientConfig>, rustls::Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// One entry of a destination list: `[tcp:|udp:]host[%interface][:port]`, IPv6 addresses in brackets. A path is
/// dropped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    pub(crate) udp: bool,
    /// Host and port without protocol and interface, for the `Host` header.
    pub(crate) address: String,
    pub(crate) host: String,
    /// Of an IPv6 address that does not name its own.
    pub(crate) interface: Option<String>,
    pub(crate) port: u16,
}

pub(crate) fn destinations(list: &str) -> impl Iterator<Item = &str> {
    list.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|entry| !entry.is_empty())
}

impl Destination {
    /// `service` gives the port of a service name, for TCP or for UDP.
    pub(crate) fn parse(
        entry: &str,
        default_port: u16,
        service: impl Fn(&str, bool) -> Option<u16>,
    ) -> Option<Self> {
        let entry = entry.split('/').next().unwrap_or_default();
        let (udp, address) = match entry.strip_prefix("udp:") {
            Some(rest) => (true, rest),
            None => (false, entry.strip_prefix("tcp:").unwrap_or(entry)),
        };
        let (host, interface, port, bracketed) = match address.strip_prefix('[') {
            Some(rest) => {
                let (inside, after) = rest.split_once(']').unwrap_or((rest, ""));
                let (after, port) = match after.split_once(':') {
                    Some((after, port)) => (after, Some(port)),
                    None => (after, None),
                };
                let (host, zone) = match inside.split_once('%') {
                    Some((host, zone)) => (host, Some(zone)),
                    None => (inside, after.strip_prefix('%')),
                };
                (host, zone, port, true)
            }
            None => {
                let (host, port) = match address.split_once(':') {
                    Some((host, port)) => (host, Some(port)),
                    None => (address, None),
                };
                let (host, zone) = match host.split_once('%') {
                    Some((host, zone)) => (host, Some(zone)),
                    None => (host, None),
                };
                (host, zone, port, false)
            }
        };
        let port = match port {
            Some(port) if !port.is_empty() => {
                Some(port.parse().ok().or_else(|| service(port, udp))?)
            }
            _ => None,
        };
        let mut shown = if bracketed {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        if let Some(port) = port {
            shown = format!("{shown}:{port}");
        }
        (!host.is_empty()).then(|| Self {
            udp,
            address: shown,
            host: host.to_string(),
            interface: interface.filter(|i| !i.is_empty()).map(String::from),
            port: port.unwrap_or(default_port),
        })
    }
}

/// The index of a network interface, given by name or number.
fn interface_index(interface: &str) -> Option<u32> {
    let named = || nd_sys::interface_index(interface);
    interface.parse().ok().or_else(named)
}

/// Limits an IPv6 address to the interface. IPv4 addresses take none.
fn scoped(mut address: SocketAddr, index: u32) -> SocketAddr {
    if let SocketAddr::V6(v6) = &mut address
        && v6.scope_id() == 0
    {
        v6.set_scope_id(index);
    }
    address
}

enum Stream {
    Tcp(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
    Udp(UdpSocket),
}

pub(crate) struct Connection {
    stream: Stream,
    /// The entry of the destination list that answered.
    pub(crate) connected_to: String,
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "timed out")
}

async fn within<T>(limit: Duration, work: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(limit, work).await.map_err(|_| timed_out())?
}

async fn open(
    destination: &Destination,
    tls: Option<&Arc<ClientConfig>>,
    limit: Duration,
) -> io::Result<Stream> {
    let address = (destination.host.as_str(), destination.port);
    let index = destination.interface.as_deref().map_or(0, |name| {
        interface_index(name).unwrap_or_else(|| {
            tracing::error!("EXPORTING: no network interface '{name}', connecting over any");
            0
        })
    });
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for address in within(limit, lookup_host(address)).await? {
        let address = scoped(address, index);
        if destination.udp {
            let local = if address.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            };
            let socket = UdpSocket::bind(local).await?;
            socket.connect(address).await?;
            return Ok(Stream::Udp(socket));
        }
        match within(limit, TcpStream::connect(address)).await {
            Ok(stream) => {
                let Some(tls) = tls else {
                    return Ok(Stream::Tcp(stream));
                };
                let host = destination.host.clone();
                let name = ServerName::try_from(host).map_err(io::Error::other)?;
                let connect = TlsConnector::from(tls.clone()).connect(name, stream);
                return Ok(Stream::Tls(Box::new(within(limit, connect).await?)));
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

impl Connection {
    /// Tries the destinations of the instance in order. `attempts` counts them.
    pub(crate) async fn connect(
        instance: &Instance,
        tls: &Arc<ClientConfig>,
        attempts: &mut u64,
    ) -> io::Result<Self> {
        let tls = instance.connector.tls().then_some(tls);
        let mut last = io::Error::new(io::ErrorKind::InvalidInput, "no destination");
        for entry in destinations(&instance.destination) {
            *attempts += 1;
            let port = instance.connector.default_port();
            let Some(destination) = Destination::parse(entry, port, services::port) else {
                tracing::error!("EXPORTING: cannot use the destination '{entry}'");
                continue;
            };
            match open(&destination, tls, instance.timeout).await {
                Ok(stream) => {
                    return Ok(Self {
                        stream,
                        connected_to: destination.address,
                    });
                }
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    /// What the server says. Zero bytes mean that it closed the connection.
    pub(crate) async fn receive(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match &mut self.stream {
            Stream::Tcp(s) => s.read(buffer).await,
            Stream::Tls(s) => s.read(buffer).await,
            Stream::Udp(s) => s.recv(buffer).await,
        }
    }

    /// Whether an HTTP server answers what is sent here.
    pub(crate) fn replies(&self) -> bool {
        !matches!(self.stream, Stream::Udp(_))
    }

    /// An error comes with how much of the body was taken before it.
    pub(crate) async fn send(
        &mut self,
        header: &[u8],
        body: &[u8],
        limit: Duration,
    ) -> Result<(), (usize, io::Error)> {
        let mut sent = 0;
        let written = within(limit, async {
            match &mut self.stream {
                Stream::Tcp(s) => {
                    s.write_all(header).await?;
                    write_counted(s, body, &mut sent).await
                }
                Stream::Tls(s) => {
                    s.write_all(header).await?;
                    write_counted(s, body, &mut sent).await?;
                    s.flush().await
                }
                Stream::Udp(s) => {
                    for datagram in datagrams(header) {
                        s.send(datagram).await?;
                    }
                    for datagram in datagrams(body) {
                        s.send(datagram).await?;
                        sent += datagram.len();
                    }
                    Ok(())
                }
            }
        })
        .await;
        written.map_err(|error| (sent, error))
    }

    /// Reads the reply to one request within `limit`. `received` is told the size of each read. An error of kind
    /// `ConnectionAborted` means that the connection ended without a byte of a reply.
    pub(crate) async fn reply(
        &mut self,
        limit: Duration,
        mut received: impl FnMut(usize),
    ) -> io::Result<Reply> {
        let mut data = Vec::new();
        let mut buffer = [0u8; 4096];
        let read = within(limit, async {
            loop {
                let length = self.receive(&mut buffer).await?;
                if length == 0 {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                }
                received(length);
                data.extend_from_slice(buffer.get(..length).unwrap_or_default());
                if let Some((head, ..)) = reply::parse(&data)
                    && head.complete
                {
                    return Ok(());
                }
                if data.len() > REPLY_MAX {
                    return Err(io::Error::other("the reply is too long"));
                }
            }
        })
        .await;
        // a status that arrived counts, whatever became of the rest
        match (reply::parse(&data), read) {
            (Some((head, body, is_chunked)), read) => Ok(Reply {
                status: head.status,
                reusable: read.is_ok() && head.reusable,
                excerpt: reply::excerpt(body, is_chunked),
            }),
            (None, Err(error)) if data.is_empty() && error.kind() != io::ErrorKind::TimedOut => {
                Err(io::Error::new(io::ErrorKind::ConnectionAborted, error))
            }
            (None, Err(error)) => Err(error),
            (None, Ok(())) => Err(io::Error::other("no reply")),
        }
    }
}

async fn write_counted(
    stream: &mut (impl AsyncWrite + Unpin),
    mut data: &[u8],
    written: &mut usize,
) -> io::Result<()> {
    while !data.is_empty() {
        let length = stream.write(data).await?;
        if length == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        *written += length;
        data = data.get(length..).unwrap_or_default();
    }
    Ok(())
}

/// Cuts a text at line ends, so that each piece fits in a datagram.
fn datagrams(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if data.is_empty() {
            return None;
        }
        let mut end = data.len().min(DATAGRAM_MAX);
        if end < data.len()
            && let Some(newline) = data.iter().take(end).rposition(|&c| c == b'\n')
        {
            end = newline + 1;
        }
        let (piece, rest) = data.split_at_checked(end)?;
        data = rest;
        Some(piece)
    })
}

/// The HTTP request headers of a batch of `length` bytes; empty for the plaintext protocols.
pub(crate) fn request_header(instance: &Instance, connected_to: &str, length: usize) -> String {
    let authorization = instance
        .auth
        .as_ref()
        .map_or_else(String::new, |(user, password)| {
            let credentials =
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
            format!("Authorization: Basic {credentials}\r\n")
        });
    let content_type = match &instance.connector {
        Connector::RemoteWrite { path, .. } => {
            return format!(
                "POST {path} HTTP/1.1\r\nHost: {connected_to}\r\nAccept: */*\r\n{authorization}\
                 Content-Encoding: snappy\r\nContent-Type: application/x-protobuf\r\n\
                 X-Prometheus-Remote-Write-Version: 0.1.0\r\nContent-Length: {length}\r\n\r\n"
            );
        }
        Connector::Graphite(Transport::Plain)
        | Connector::Json(Transport::Plain)
        | Connector::OpenTsdb(Transport::Plain)
        | Connector::MongoDb { .. } => return String::new(),
        Connector::Graphite(_) => "application/graphite",
        Connector::Json(_) | Connector::OpenTsdb(_) => "application/json",
    };
    // the configured destination can be a list, or hold a protocol or a path, which no server accepts here
    format!(
        "POST /api/put HTTP/1.1\r\nHost: {connected_to}\r\n{authorization}Content-Type: {content_type}\r\n\
         Content-Length: {length}\r\n\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_entries() {
        let services =
            |name: &str, udp| services::port_in("carbon 2004/tcp\ncarbon 2005/udp", name, udp);
        let parse = |entry| {
            Destination::parse(entry, 2003, services)
                .map(|d| (d.udp, d.host, d.interface, d.port, d.address))
        };
        let expected = |udp, host: &str, interface: Option<&str>, port, address: &str| {
            let interface = interface.map(String::from);
            Some((udp, host.to_string(), interface, port, address.to_string()))
        };
        for (entry, host, interface, port, address) in [
            ("localhost", "localhost", None, 2003, "localhost"),
            ("tcp:h:1/path", "h", None, 1, "h:1"),
            ("[::1]:3", "::1", None, 3, "[::1]:3"),
            ("h:carbon", "h", None, 2004, "h:2004"),
            ("h%eth0:1", "h", Some("eth0"), 1, "h:1"),
            ("10.0.0.1%eth0", "10.0.0.1", Some("eth0"), 2003, "10.0.0.1"),
            ("[fe80::1%eth0]", "fe80::1", Some("eth0"), 2003, "[fe80::1]"),
            (
                "[fe80::1]%eth0:4",
                "fe80::1",
                Some("eth0"),
                4,
                "[fe80::1]:4",
            ),
        ] {
            let parsed = expected(false, host, interface, port, address);
            assert_eq!(parse(entry), parsed, "{entry}");
        }
        assert_eq!(
            parse("udp:10.0.0.1:2"),
            expected(true, "10.0.0.1", None, 2, "10.0.0.1:2")
        );
        assert_eq!(
            parse("udp:[::1]:carbon"),
            expected(true, "::1", None, 2005, "[::1]:2005")
        );
        assert_eq!(parse("h:port"), None);
        assert_eq!(parse("/run/x.sock"), None);
        let list: Vec<&str> = destinations(" a:1, b  c ").collect();
        assert_eq!(list, ["a:1", "b", "c"]);
    }

    /// The C daemon looks for the interface only after it has cut it from the host.
    #[tokio::test]
    async fn a_name_with_an_interface_is_reached() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        for entry in [
            format!("localhost%lo:{port}"),
            format!("127.0.0.1%none:{port}"),
        ] {
            let destination = Destination::parse(&entry, 1, |_, _| None).expect("destination");
            let opened = open(&destination, None, Duration::from_secs(5)).await;
            assert!(opened.is_ok(), "{entry}");
        }
    }

    #[test]
    fn an_interface_limits_ipv6_only() {
        let v6: SocketAddr = "[fe80::1]:1".parse().expect("address");
        let v4: SocketAddr = "10.0.0.1:1".parse().expect("address");
        assert!(matches!(scoped(v6, 7), SocketAddr::V6(a) if a.scope_id() == 7));
        assert_eq!(scoped(v4, 7), v4);
        assert_eq!(interface_index("3"), Some(3));
        #[cfg(target_os = "linux")]
        let loopback = "lo";
        #[cfg(target_os = "freebsd")]
        let loopback = "lo0";
        assert!(interface_index(loopback).is_some());
    }

    #[test]
    fn datagrams_break_at_lines() {
        let line = [b"x".repeat(40_000), b"\n".to_vec()].concat();
        let data = line.repeat(3);
        let sizes: Vec<usize> = datagrams(&data).map(<[u8]>::len).collect();
        assert_eq!(sizes, [40_001; 3]);
        assert_eq!(datagrams(b"").count(), 0);
    }
}
