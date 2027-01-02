// SPDX-License-Identifier: GPL-3.0-or-later

use std::io;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;

use crate::http::{header, read_head};
use crate::tls::TlsServer;

const BINARY: u8 = 2;

/// The server end of one MQTT connection over WebSocket. Only what goes wrong on purpose goes wrong here: it panics when the
/// client does not keep to the protocol.
pub struct Broker {
    /// The head of the request for the WebSocket.
    pub request: String,
    pub(crate) stream: TlsStream<TcpStream>,
    /// Read, and not yet a whole frame.
    frames: Vec<u8>,
    /// Of whole frames, and not yet a whole packet.
    mqtt: Vec<u8>,
}

/// What a client sent.
#[derive(Debug, PartialEq)]
pub enum Received {
    /// A whole MQTT packet.
    Packet(Vec<u8>),
    /// The opcode and the payload of a WebSocket frame that is not for MQTT.
    Frame(u8, Vec<u8>),
}

impl Broker {
    /// The next connection to the server, after the upgrade to WebSocket.
    pub async fn accept(server: &TlsServer) -> Self {
        let mut stream = server.accept().await.unwrap();
        let request = read_head(&mut stream).await.unwrap();
        Self::upgrade(stream, request).await.unwrap()
    }

    /// The next connection to the server, after its CONNECT was accepted. Returns that packet too.
    pub async fn session(server: &TlsServer) -> (Self, Vec<u8>) {
        let mut broker = Self::accept(server).await;
        let connect = broker.packet().await;
        broker.send(&[0x20, 3, 0, 0, 0]).await;
        (broker, connect)
    }

    pub(crate) async fn upgrade(
        mut stream: TlsStream<TcpStream>,
        request: String,
    ) -> io::Result<Self> {
        let key = header(&request, "Sec-WebSocket-Key").expect("a key");
        let digest = Sha1::new()
            .chain_update(key)
            .chain_update("258EAFA5-E914-47DA-95CA-C5AB0DC85B11")
            .finalize();
        let reply = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {}\r\nSec-WebSocket-Protocol: mqtt\r\n\r\n",
            STANDARD.encode(digest)
        );
        stream.write_all(reply.as_bytes()).await?;
        Ok(Self {
            request,
            stream,
            frames: Vec::new(),
            mqtt: Vec::new(),
        })
    }

    /// What comes next, or nothing at the end of the connection. Nothing is lost when this is dropped before it is done.
    pub async fn next(&mut self) -> Option<Received> {
        loop {
            if let Some(packet) = take_packet(&mut self.mqtt) {
                return Some(Received::Packet(packet));
            }
            match take_frame(&mut self.frames) {
                Some((BINARY, payload)) => self.mqtt.extend(payload),
                Some((opcode, payload)) => return Some(Received::Frame(opcode, payload)),
                None => match self.stream.read_buf(&mut self.frames).await {
                    Ok(0) | Err(_) => return None,
                    Ok(_) => {}
                },
            }
        }
    }

    /// The next packet, which comes before anything else.
    pub async fn packet(&mut self) -> Vec<u8> {
        match self.next().await {
            Some(Received::Packet(packet)) => packet,
            other => panic!("{other:?} instead of a packet"),
        }
    }

    /// Sends bytes of MQTT in one frame.
    pub async fn send(&mut self, mqtt: &[u8]) {
        self.send_frame(BINARY, mqtt).await;
    }

    pub async fn send_frame(&mut self, opcode: u8, payload: &[u8]) {
        self.try_send_frame(opcode, payload).await.unwrap();
    }

    pub(crate) async fn try_send(&mut self, mqtt: &[u8]) -> io::Result<()> {
        self.try_send_frame(BINARY, mqtt).await
    }

    async fn try_send_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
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
        frame.extend(payload);
        self.stream.write_all(&frame).await?;
        self.stream.flush().await
    }
}

/// The opcode and the payload of the first frame, when all of it is there.
fn take_frame(data: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    let (first, second) = (*data.first()?, *data.get(1)?);
    assert_eq!(first & 0xf0, 0x80, "a frame is whole");
    assert_eq!(second & 0x80, 0x80, "the frames of a client are masked");
    let (length, at) = match second & 0x7f {
        126 => {
            let length = data.get(2..4)?.try_into().unwrap();
            (usize::from(u16::from_be_bytes(length)), 4)
        }
        127 => {
            let length = data.get(2..10)?.try_into().unwrap();
            (u64::from_be_bytes(length) as usize, 10)
        }
        length => (usize::from(length), 2),
    };
    let start = at + 4;
    if data.len() < start + length {
        return None;
    }
    let mut frame: Vec<_> = data.drain(..start + length).collect();
    let mut payload = frame.split_off(start);
    for (byte, mask) in payload.iter_mut().zip(frame[at..].iter().cycle()) {
        *byte ^= mask;
    }
    Some((first & 0x0f, payload))
}

/// The first packet, when all of it is there.
fn take_packet(data: &mut Vec<u8>) -> Option<Vec<u8>> {
    let mut length = 0;
    for at in 1..=4 {
        let byte = *data.get(at)?;
        length |= usize::from(byte & 0x7f) << (7 * (at - 1));
        if byte & 0x80 == 0 {
            let end = at + 1 + length;
            return (data.len() >= end).then(|| data.drain(..end).collect());
        }
    }
    panic!("the length of a packet has at most four bytes");
}
