// SPDX-License-Identifier: GPL-3.0-or-later
//! Destinations, connections and the HTTP request around a batch.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket, lookup_host};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::config::{Connector, Instance, Transport};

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

/// One entry of a destination list: `[tcp:|udp:]host[:port]`, IPv6 addresses in brackets. A path is dropped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Destination {
    pub udp: bool,
    /// The entry without the protocol, for the `Host` header.
    pub address: String,
    pub host: String,
    pub port: u16,
}

pub(crate) fn destinations(list: &str) -> impl Iterator<Item = &str> {
    list.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|entry| !entry.is_empty())
}

impl Destination {
    pub(crate) fn parse(entry: &str, default_port: u16) -> Option<Self> {
        let entry = entry.split('/').next().unwrap_or_default();
        let (udp, address) = match entry.strip_prefix("udp:") {
            Some(rest) => (true, rest),
            None => (false, entry.strip_prefix("tcp:").unwrap_or(entry)),
        };
        let (host, port) = match address.strip_prefix('[') {
            Some(rest) => {
                let (host, rest) = rest.split_once(']').unwrap_or((rest, ""));
                (host, rest.rsplit_once(':').map(|(_, port)| port))
            }
            None => match address.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (address, None),
            },
        };
        let port = match port {
            Some(port) if !port.is_empty() => port.parse().ok()?,
            _ => default_port,
        };
        (!host.is_empty()).then(|| Self {
            udp,
            address: address.to_string(),
            host: host.to_string(),
            port,
        })
    }
}

enum Stream {
    Tcp(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
    Udp(UdpSocket),
}

pub(crate) struct Connection {
    stream: Stream,
    /// The entry of the destination list that answered.
    pub connected_to: String,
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
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for address in within(limit, lookup_host(address)).await? {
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
                let host = destination.host.split('%').next().unwrap_or_default();
                let name = ServerName::try_from(host.to_string()).map_err(io::Error::other)?;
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
            let Some(destination) = Destination::parse(entry, instance.connector.default_port())
            else {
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

    pub(crate) async fn send(
        &mut self,
        header: &[u8],
        body: &[u8],
        limit: Duration,
    ) -> io::Result<()> {
        within(limit, async {
            match &mut self.stream {
                Stream::Tcp(s) => {
                    s.write_all(header).await?;
                    s.write_all(body).await
                }
                Stream::Tls(s) => {
                    s.write_all(header).await?;
                    s.write_all(body).await?;
                    s.flush().await
                }
                Stream::Udp(s) => {
                    for datagram in [header, body].into_iter().flat_map(datagrams) {
                        s.send(datagram).await?;
                    }
                    Ok(())
                }
            }
        })
        .await
    }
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
    // the destination as configured, unless it is a list
    let mut entries = destinations(&instance.destination);
    let host = match (entries.next(), entries.next()) {
        (Some(only), None) => only,
        _ => connected_to,
    };
    format!(
        "POST /api/put HTTP/1.1\r\nHost: {host}\r\n{authorization}Content-Type: {content_type}\r\n\
         Content-Length: {length}\r\n\r\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_entries() {
        let parse =
            |entry| Destination::parse(entry, 2003).map(|d| (d.udp, d.host, d.port, d.address));
        let expected = |udp, host: &str, port, address: &str| {
            Some((udp, host.to_string(), port, address.to_string()))
        };
        assert_eq!(
            parse("localhost"),
            expected(false, "localhost", 2003, "localhost")
        );
        assert_eq!(parse("tcp:h:1/path"), expected(false, "h", 1, "h:1"));
        assert_eq!(
            parse("udp:10.0.0.1:2"),
            expected(true, "10.0.0.1", 2, "10.0.0.1:2")
        );
        assert_eq!(parse("[::1]:3"), expected(false, "::1", 3, "[::1]:3"));
        assert_eq!(
            parse("[fe80::1%eth0]"),
            expected(false, "fe80::1%eth0", 2003, "[fe80::1%eth0]")
        );
        assert_eq!(parse("h:port"), None);
        assert_eq!(parse("/run/x.sock"), None);
        let list: Vec<&str> = destinations(" a:1, b  c ").collect();
        assert_eq!(list, ["a:1", "b", "c"]);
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
