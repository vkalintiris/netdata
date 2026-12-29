// SPDX-License-Identifier: GPL-3.0-or-later
//! The WebSocket client side of `ws_client.c`: the upgrade to `/mqtt`, masked outgoing frames and
//! the decoding of the server's frames. No extensions, no fragmentation.

use base64::Engine;
use bytes::{Buf, BytesMut};
use sha1::{Digest, Sha1};

/// Size of the read and write buffers.
pub(crate) const BUFFER: usize = 128 * 1024;
const MAX_HTTP_LINE: usize = 4096;
pub(crate) const MAX_HTTP_REQUEST: usize = 4096;
const MAX_HEADER_NAME: usize = 256;
const MAX_HEADERS: usize = 129;
const MAX_CONTROL_PAYLOAD: u8 = 125;
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub(crate) const BINARY: u8 = 0x2;
pub(crate) const CLOSE: u8 = 0x8;
const PING: u8 = 0x9;
const TEXT: u8 = 0x1;
const PONG: u8 = 0xa;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WsError {
    #[error("{0}")]
    Protocol(String),
    #[error("closed by remote end{}", .code.map(|c| format!(" with code {c}")).unwrap_or_default())]
    Closed { code: Option<u16>, reason: String },
    #[error("inbound buffer is full")]
    TooBig,
}

fn protocol(text: &str) -> WsError {
    WsError::Protocol(text.to_string())
}

/// Random bytes for the handshake key and the masks. Neither protects a secret here: TLS is below.
fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0x5a; N];
    let _ = getrandom::fill(&mut bytes);
    bytes
}

fn accept_value(key: &str) -> String {
    let digest = Sha1::new().chain_update(key).chain_update(GUID).finalize();
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// The upgrade request and the check of its reply.
#[derive(Debug)]
pub(crate) struct Handshake {
    accept: String,
    status: Option<(bool, u16, String)>,
    headers: Vec<(String, String)>,
}

/// Printable ASCII of a peer's string, for errors and logs.
fn log_safe(text: &str) -> String {
    text.chars()
        .take(127)
        .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
        .collect()
}

impl Handshake {
    /// Returns the request to send along with the state.
    pub fn new(host: &str) -> (Self, String) {
        let key = base64::engine::general_purpose::STANDARD.encode(random::<16>());
        let request = format!(
            "GET /mqtt HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\nOrigin: \r\nSec-WebSocket-Protocol: mqtt\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        let handshake = Self {
            accept: accept_value(&key),
            status: None,
            headers: Vec::new(),
        };
        (handshake, request)
    }

    /// Consumes the reply as it arrives. `true` when the upgrade is accepted; what follows it
    /// stays in `input`.
    pub fn parse(&mut self, input: &mut BytesMut) -> Result<bool, WsError> {
        loop {
            if self.status.is_none() && input.len() >= 9 {
                if !input.starts_with(b"HTTP/1.1 ") && !input.starts_with(b"HTTP/1.0 ") {
                    return Err(protocol(
                        "Expected \"HTTP/1.1\" or \"HTTP/1.0\" status line",
                    ));
                }
                if input.len() >= 13 && input[12] != b' ' {
                    return Err(protocol("HTTP status code is not terminated by space"));
                }
            }
            let Some(end) = input.windows(2).position(|w| w == b"\r\n") else {
                if input.len() >= MAX_HTTP_LINE {
                    return Err(protocol("HTTP line received is too long"));
                }
                return Ok(false);
            };
            if end >= MAX_HTTP_LINE {
                return Err(protocol("HTTP line received is too long"));
            }
            let line = input.split_to(end);
            input.advance(2);
            if self.status.is_none() {
                self.status = Some(status_line(&line)?);
            } else if line.is_empty() {
                self.check()?;
                return Ok(true);
            } else {
                self.header(&line)?;
            }
        }
    }

    fn header(&mut self, line: &[u8]) -> Result<(), WsError> {
        let colon = line
            .iter()
            .position(|b| *b == b':')
            .ok_or_else(|| protocol("Expected \":\" in an HTTP header line"))?;
        if colon > MAX_HEADER_NAME {
            return Err(protocol("HTTP header too long"));
        }
        if self.headers.len() >= MAX_HEADERS {
            return Err(protocol("Too many HTTP response header fields"));
        }
        let name = String::from_utf8_lossy(&line[..colon]).to_ascii_lowercase();
        let value = String::from_utf8_lossy(&line[colon + 1..]);
        let value = value.trim_matches([' ', '\t']).to_string();
        self.headers.push((name, value));
        Ok(())
    }

    /// The status first: a proxy that does not upgrade answers with its own status and usually no
    /// accept header.
    fn check(&self) -> Result<(), WsError> {
        let Some((http_11, code, message)) = &self.status else {
            return Err(protocol("no status line"));
        };
        if *code != 101 {
            let server = self
                .headers
                .iter()
                .find(|(name, _)| name == "server")
                .map(|(_, value)| format!(" (server: \"{}\")", log_safe(value)))
                .unwrap_or_default();
            return Err(WsError::Protocol(format!(
                "HTTP return code not 101. Received {code} with msg \"{}\"{server}.",
                log_safe(message)
            )));
        }
        if !http_11 {
            return Err(protocol(
                "Received HTTP/1.0 101 reply; a WebSocket upgrade requires HTTP/1.1",
            ));
        }
        let mut accepted = false;
        for (_, value) in self
            .headers
            .iter()
            .filter(|(name, _)| name == "sec-websocket-accept")
        {
            if *value != self.accept {
                return Err(WsError::Protocol(format!(
                    "Received NONCE \"{}\" does not match expected nonce",
                    log_safe(value)
                )));
            }
            accepted = true;
        }
        if !accepted {
            return Err(protocol("Missing sec-websocket-accept header"));
        }
        Ok(())
    }
}

fn status_line(line: &[u8]) -> Result<(bool, u16, String), WsError> {
    let http_11 = line.starts_with(b"HTTP/1.1 ");
    let [a, b, c, b' ', ref message @ ..] = *line.get(9..).unwrap_or_default() else {
        return Err(protocol("HTTP status code is not terminated by space"));
    };
    let code = crate::url::atoi(&String::from_utf8_lossy(&[a, b, c]));
    let code = u16::try_from(code)
        .ok()
        .filter(|c| (100..600).contains(c))
        .ok_or_else(|| protocol("HTTP status code received not in valid range 100-600"))?;
    Ok((http_11, code, String::from_utf8_lossy(message).into_owned()))
}

/// Appends a frame holding as much of `data` as keeps `out` within the write buffer, and returns
/// how much that is.
pub(crate) fn encode_frame(out: &mut BytesMut, opcode: u8, data: &[u8]) -> usize {
    let header_len = |size: usize| match size {
        0..=125 => 6,
        126..=65535 => 8,
        _ => 14,
    };
    let free = BUFFER.saturating_sub(out.len());
    let mut size = data.len();
    let mut header = header_len(size);
    if free < header * 2 {
        return 0;
    }
    if free < header + size {
        size = free - header;
        header = header_len(size);
    }

    out.reserve(header + size);
    out.extend_from_slice(&[0x80 | opcode]);
    match size {
        0..=125 => out.extend_from_slice(&[0x80 | size as u8]),
        126..=65535 => {
            out.extend_from_slice(&[0x80 | 126]);
            out.extend_from_slice(&(size as u16).to_be_bytes());
        }
        _ => {
            out.extend_from_slice(&[0x80 | 127]);
            out.extend_from_slice(&(size as u64).to_be_bytes());
        }
    }
    let mask = random::<4>();
    out.extend_from_slice(&mask);
    let start = out.len();
    out.extend_from_slice(&data[..size]);
    apply_mask(&mut out[start..], mask);
    size
}

fn apply_mask(data: &mut [u8], mask: [u8; 4]) {
    let word = u64::from_ne_bytes([
        mask[0], mask[1], mask[2], mask[3], mask[0], mask[1], mask[2], mask[3],
    ]);
    let (words, rest) = data.as_chunks_mut::<8>();
    for chunk in words {
        *chunk = (u64::from_ne_bytes(*chunk) ^ word).to_ne_bytes();
    }
    for (byte, mask) in rest.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
}

/// What remains of the frame being received.
#[derive(Debug, Default, Clone, Copy)]
enum Rx {
    #[default]
    Header,
    Binary(u64),
    Skip(u64),
}

#[derive(Debug, Default)]
pub(crate) struct Decoder {
    rx: Rx,
}

impl Decoder {
    /// Consumes `input`: binary payloads are appended to `mqtt`, at most `limit` bytes of them in
    /// all, and a PING is answered into `out`. An incomplete frame header or control frame stays
    /// in `input`.
    pub fn decode(
        &mut self,
        input: &mut BytesMut,
        mqtt: &mut BytesMut,
        limit: usize,
        out: &mut BytesMut,
    ) -> Result<(), WsError> {
        loop {
            match self.rx {
                Rx::Header => {
                    if !self.header(input, out)? {
                        return Ok(());
                    }
                }
                Rx::Binary(left) | Rx::Skip(left) => {
                    let n = usize::try_from(left).map_or(input.len(), |l| l.min(input.len()));
                    if matches!(self.rx, Rx::Binary(_)) {
                        if mqtt.len() + n > limit {
                            return Err(WsError::TooBig);
                        }
                        mqtt.extend_from_slice(&input[..n]);
                    }
                    input.advance(n);
                    let left = left - n as u64;
                    if left > 0 {
                        self.rx = match self.rx {
                            Rx::Binary(_) => Rx::Binary(left),
                            _ => Rx::Skip(left),
                        };
                        return Ok(());
                    }
                    self.rx = Rx::Header;
                }
            }
        }
    }

    /// Reads one header, and the whole frame if it is a control frame.
    fn header(&mut self, input: &mut BytesMut, out: &mut BytesMut) -> Result<bool, WsError> {
        let Some(&[first, second]) = input.first_chunk::<2>() else {
            return Ok(false);
        };
        if first & 0x70 != 0 {
            return Err(protocol("frame with reserved bits set"));
        }
        if first & 0x80 == 0 {
            return Err(protocol("fragmented messages are not supported"));
        }
        let opcode = first & 0x0f;
        // TEXT and PONG are skipped, like C does
        if !matches!(opcode, BINARY | CLOSE | PING | TEXT | PONG) {
            return Err(protocol("unsupported opcode"));
        }
        if second & 0x80 != 0 {
            return Err(protocol("masked frame from the server"));
        }
        if opcode & 0x8 != 0 && second > MAX_CONTROL_PAYLOAD {
            return Err(protocol("control frame payload too big"));
        }

        let (header, length) = match second {
            126 => match input.first_chunk::<4>() {
                Some(b) => (4, u64::from(u16::from_be_bytes([b[2], b[3]]))),
                None => return Ok(false),
            },
            127 => match input.first_chunk::<10>() {
                Some(b) => {
                    let mut length = [0; 8];
                    length.copy_from_slice(&b[2..]);
                    (10, u64::from_be_bytes(length))
                }
                None => return Ok(false),
            },
            n => (2, u64::from(n)),
        };

        match opcode {
            BINARY => {
                input.advance(header);
                self.rx = Rx::Binary(length);
            }
            CLOSE if length == 1 => {
                return Err(protocol("CONNECTION_CLOSE can't have payload of size 1"));
            }
            CLOSE | PING => {
                let total = header + length as usize;
                if input.len() < total {
                    return Ok(false);
                }
                let frame = input.split_to(total);
                let payload = &frame[header..];
                if opcode == CLOSE {
                    let code = payload.first_chunk::<2>().map(|c| u16::from_be_bytes(*c));
                    let reason = payload.get(2..).unwrap_or_default();
                    let reason = log_safe(&String::from_utf8_lossy(reason));
                    tracing::info!(
                        "ACLK: WebSocket server closed the connection (code {code:?}, \"{reason}\")"
                    );
                    return Err(WsError::Closed { code, reason });
                }
                if encode_frame(out, PONG, payload) != payload.len() {
                    return Err(protocol("Unable to send the PONG as one packet back"));
                }
            }
            _ => {
                tracing::warn!("ACLK: skipping WebSocket frame of unsupported type");
                input.advance(header);
                self.rx = Rx::Skip(length);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
