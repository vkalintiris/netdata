// SPDX-License-Identifier: GPL-3.0-or-later
//! Local servers for the tests: TLS, a WebSocket MQTT broker and the two kinds of proxy.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use base64::Engine;
use nd_mqtt::tls;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

pub struct Identity {
    pub certificate: CertificateDer<'static>,
    key: Vec<u8>,
}

/// A certificate that signs itself. With `ca` it is also marked as a CA, like the ones
/// `openssl req -x509` makes.
pub fn self_signed(name: &str, ca: bool) -> Identity {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
    if ca {
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    }
    Identity {
        certificate: params.self_signed(&key).unwrap().der().clone(),
        key: key.serialize_der(),
    }
}

/// A certificate for `name` and the CA that signed it.
pub fn signed(name: &str) -> (Identity, CertificateDer<'static>) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(rcgen::DnType::CommonName, "test CA");
    let ca_certificate = ca.self_signed(&ca_key).unwrap().der().clone();
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![name.to_string()]).unwrap();
    let identity = Identity {
        certificate: leaf.signed_by(&key, &issuer).unwrap().der().clone(),
        key: key.serialize_der(),
    };
    (identity, ca_certificate)
}

pub fn trusting(certificate: &CertificateDer<'static>) -> tls::Config {
    tls::Config::new(
        tls::Verification::Full,
        tls::Roots::Custom(vec![certificate.clone()]),
    )
    .unwrap()
}

/// A TLS server on a loopback port and the client configuration that trusts it.
pub struct Server {
    pub listener: TcpListener,
    pub acceptor: TlsAcceptor,
    pub address: SocketAddr,
    pub tls: tls::Config,
}

impl Server {
    pub async fn new() -> Self {
        let (identity, ca) = signed("localhost");
        Self::with(identity, trusting(&ca)).await
    }

    pub async fn with(identity: Identity, client: tls::Config) -> Self {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![identity.certificate],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key)),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self {
            address: listener.local_addr().unwrap(),
            listener,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            tls: client,
        }
    }

    pub async fn accept(&self) -> std::io::Result<TlsStream<TcpStream>> {
        let (socket, _) = self.listener.accept().await?;
        self.acceptor.accept(socket).await
    }
}

/// Reads up to and including the empty line that ends an HTTP head.
pub async fn read_head<S: AsyncReadExt + Unpin>(stream: &mut S) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(head).unwrap()
}

/// The server end of one MQTT over WebSocket connection.
pub struct Broker {
    pub stream: TlsStream<TcpStream>,
    pub request: String,
    mqtt: Vec<u8>,
}

/// What the client sent, as a frame that is not binary, or the end of the stream.
#[derive(Debug, PartialEq)]
pub enum Other {
    Frame(u8, Vec<u8>),
    End,
}

impl Broker {
    /// Accepts the TLS connection and the WebSocket upgrade.
    pub async fn accept(server: &Server) -> Self {
        let mut stream = server.accept().await.unwrap();
        let request = read_head(&mut stream).await;
        let key = request
            .lines()
            .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
            .unwrap();
        let digest = Sha1::new()
            .chain_update(key)
            .chain_update("258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
            .finalize();
        let accept = base64::engine::general_purpose::STANDARD.encode(digest);
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        Self {
            stream,
            request,
            mqtt: Vec::new(),
        }
    }

    /// Accepts and answers the CONNECT, returning it.
    pub async fn session(server: &Server) -> (Self, Vec<u8>) {
        let mut broker = Self::accept(server).await;
        let connect = broker.packet().await;
        broker.send(&[0x20, 3, 0, 0, 0]).await;
        (broker, connect)
    }

    async fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        let first = self.stream.read_u8().await.ok()?;
        let second = self.stream.read_u8().await.ok()?;
        assert_eq!(second & 0x80, 0x80, "client frames are masked");
        let length = match second & 0x7f {
            126 => usize::from(self.stream.read_u16().await.ok()?),
            127 => usize::try_from(self.stream.read_u64().await.ok()?).unwrap(),
            n => usize::from(n),
        };
        let mut mask = [0; 4];
        self.stream.read_exact(&mut mask).await.ok()?;
        let mut payload = vec![0; length];
        self.stream.read_exact(&mut payload).await.ok()?;
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i % 4];
        }
        assert_eq!(first & 0xf0, 0x80);
        Some((first & 0x0f, payload))
    }

    fn buffered_packet(&mut self) -> Option<Vec<u8>> {
        let mut remaining = 0;
        for i in 1..5 {
            let byte = *self.mqtt.get(i)?;
            remaining |= usize::from(byte & 0x7f) << (7 * (i - 1));
            if byte & 0x80 == 0 {
                let total = i + 1 + remaining;
                return (self.mqtt.len() >= total).then(|| self.mqtt.drain(..total).collect());
            }
        }
        panic!("bad length");
    }

    /// The next whole MQTT packet.
    pub async fn packet(&mut self) -> Vec<u8> {
        loop {
            if let Some(packet) = self.buffered_packet() {
                return packet;
            }
            let (opcode, payload) = self.frame().await.expect("the client went away");
            assert_eq!(opcode, 2);
            self.mqtt.extend(payload);
        }
    }

    pub async fn other(&mut self) -> Other {
        match self.frame().await {
            Some((opcode, payload)) => Other::Frame(opcode, payload),
            None => Other::End,
        }
    }

    pub async fn frame_out(&mut self, opcode: u8, payload: &[u8]) {
        let mut frame = vec![0x80 | opcode];
        match payload.len() {
            n @ 0..=125 => frame.push(n as u8),
            n @ 126..=65535 => {
                frame.push(126);
                frame.extend((n as u16).to_be_bytes());
            }
            n => {
                frame.push(127);
                frame.extend((n as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(payload);
        self.stream.write_all(&frame).await.unwrap();
        self.stream.flush().await.unwrap();
    }

    pub async fn send(&mut self, mqtt: &[u8]) {
        self.frame_out(2, mqtt).await;
    }
}

/// A proxy that serves one connection to `target` and returns what the client asked it.
pub async fn http_proxy(
    target: SocketAddr,
    reply: &'static str,
) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let request = read_head(&mut client).await;
        client.write_all(reply.as_bytes()).await.unwrap();
        if reply.contains(" 200 ") {
            let mut server = TcpStream::connect(target).await.unwrap();
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
            });
        }
        request
    });
    (port, task)
}

/// A SOCKS5 proxy asking for a user name and password. Returns the bytes the client sent.
pub async fn socks5_proxy(target: SocketAddr) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut seen = vec![0; 4];
        client.read_exact(&mut seen).await.unwrap();
        client.write_all(&[5, 2]).await.unwrap();

        // version, user, password
        seen.push(client.read_u8().await.unwrap());
        for _ in 0..2 {
            let length = client.read_u8().await.unwrap();
            let mut field = vec![0; usize::from(length)];
            client.read_exact(&mut field).await.unwrap();
            seen.push(length);
            seen.extend(field);
        }
        client.write_all(&[1, 0]).await.unwrap();

        let mut head = [0; 4];
        client.read_exact(&mut head).await.unwrap();
        seen.extend(head);
        let rest = match head[3] {
            1 => 4 + 2,
            3 => {
                let length = client.read_u8().await.unwrap();
                seen.push(length);
                usize::from(length) + 2
            }
            _ => 16 + 2,
        };
        let mut address = vec![0; rest];
        client.read_exact(&mut address).await.unwrap();
        seen.extend(address);

        let mut server = TcpStream::connect(target).await.unwrap();
        client
            .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
        });
        seen
    });
    (port, task)
}
