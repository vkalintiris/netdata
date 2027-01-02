// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTTPS client of `https_client.c`: one request per connection, for the few small JSON
//! exchanges with Cloud before MQTT.

use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::Instant;
use tokio_rustls::TlsConnector;

use crate::net::{self, SocketError};
use crate::proxy::{self, Proxy, ProxyError};
use crate::url::atoi;
use crate::{tls, url};

/// Size of the receive buffer: a header line, or a body with a `content-length`, must fit in it.
const RX_BUFFER: usize = 16 * 1024;
const MAX_HEADER_FIELD: usize = 1024;
const MAX_CHUNKED_BODY: usize = 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub method: Method,
    pub host: &'a str,
    pub port: u16,
    /// Sent as is, starting with `/`.
    pub path: &'a str,
    /// Only sent with `Post`.
    pub body: &'a [u8],
    /// For the whole exchange. Also the budget of the proxy negotiation.
    pub timeout: Duration,
    pub proxy: Option<&'a Proxy>,
    pub tls: &'a tls::Config,
}

impl<'a> Request<'a> {
    /// A `GET` with C's 30 s timeout and no proxy.
    pub fn get(url: &'a url::Url, tls: &'a tls::Config) -> Self {
        Self {
            method: Method::Get,
            host: &url.host,
            port: url.port.unwrap_or(443),
            path: &url.path,
            body: &[],
            timeout: Duration::from_secs(30),
            proxy: None,
            tls,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Why a request failed. The messages are C's status strings.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Socket(#[from] SocketError),
    #[error("proxy negotiation failed")]
    Proxy(#[source] ProxyError),
    #[error("cannot set TLS SNI")]
    ServerName,
    #[error("TLS certificate verification failed")]
    Certificate(String),
    #[error("https client failed to write http header")]
    HeaderWrite,
    #[error("https client failed to write http payload")]
    PayloadWrite,
    #[error("https client read error")]
    Read,
    #[error("https client timeout")]
    Timeout,
    #[error("https client parsing of response failed")]
    Parse,
}

/// Performs one request. `ipv4_only` is the memory of `net::connect`.
pub async fn request(request: &Request<'_>, ipv4_only: &mut bool) -> Result<Response, Error> {
    let deadline = Instant::now() + request.timeout;
    let (host, port) = match request.proxy {
        Some(proxy) => (proxy.host.as_str(), proxy.port),
        None => (request.host, request.port),
    };
    tracing::info!("ACLK: connecting to {}:{}", request.host, request.port);
    let mut socket = net::connect(host, port, CONNECT_TIMEOUT, ipv4_only).await?;
    if let Some(proxy) = request.proxy {
        proxy::negotiate(
            &mut socket,
            proxy,
            request.host,
            request.port,
            request.timeout,
        )
        .await
        .map_err(Error::Proxy)?;
    }

    let name = ServerName::try_from(request.host.to_string()).map_err(|_| Error::ServerName)?;
    let connector = TlsConnector::from(request.tls.0.clone());
    let mut stream = match tokio::time::timeout_at(deadline, connector.connect(name, socket)).await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            return Err(match nd_tls::why_refused(&error) {
                Some(reason) => {
                    tracing::error!(
                        "ACLK: TLS certificate verification failed for host '{}': {reason}",
                        request.host
                    );
                    Error::Certificate(reason)
                }
                None => Error::HeaderWrite,
            });
        }
        // C completes the handshake inside the first write
        Err(_) => return Err(Error::HeaderWrite),
    };

    let body = match request.method {
        Method::Post => request.body,
        Method::Get => &[],
    };
    let head = head(request, body.len());
    let write = async {
        stream.write_all(head.as_bytes()).await?;
        stream.flush().await
    };
    match tokio::time::timeout_at(deadline, write).await {
        Ok(Ok(())) => {}
        _ => return Err(Error::HeaderWrite),
    }
    if !body.is_empty() {
        let write = async {
            stream.write_all(body).await?;
            stream.flush().await
        };
        match tokio::time::timeout_at(deadline, write).await {
            Ok(Ok(())) => {}
            _ => return Err(Error::PayloadWrite),
        }
    }

    let mut parser = Parser::default();
    let mut chunk = vec![0; RX_BUFFER];
    loop {
        let room = RX_BUFFER.saturating_sub(parser.buffer.len());
        if room == 0 {
            return Err(Error::Read);
        }
        let read = tokio::time::timeout_at(deadline, stream.read(&mut chunk[..room]))
            .await
            .map_err(|_| Error::Timeout)?;
        let n = match read {
            Ok(0) | Err(_) => return Err(Error::Read),
            Ok(n) => n,
        };
        parser.buffer.extend_from_slice(&chunk[..n]);
        if let Some(response) = parser.parse().map_err(|_| Error::Parse)? {
            tracing::info!(
                "ACLK: HTTPS request to \"{}\" finished with HTTP code: {}",
                request.host,
                response.status
            );
            return Ok(response);
        }
    }
}

fn head(request: &Request<'_>, body_length: usize) -> String {
    let method = match request.method {
        Method::Get => "GET",
        Method::Post => "POST",
    };
    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Netdata/rocks newhttpclient\r\n",
        request.path, request.host
    );
    if body_length > 0 {
        head.push_str(&format!("Content-Length: {body_length}\r\n"));
    }
    head.push_str("\r\n");
    head
}

#[derive(Debug, Default, Clone, Copy)]
enum State {
    #[default]
    Status,
    Headers,
    Body,
    ChunkSize,
    ChunkData(usize),
    ChunkEnd,
    LastChunkEnd,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Length {
    #[default]
    Unknown,
    Fixed(usize),
    Chunked,
}

/// The incremental response parser of `parse_http_response`.
#[derive(Debug, Default)]
struct Parser {
    buffer: Vec<u8>,
    state: State,
    status: u16,
    length: Length,
    body: Vec<u8>,
}

#[derive(Debug, PartialEq)]
struct Malformed;

fn find_crlf(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|w| w == b"\r\n")
}

impl Parser {
    fn finish(&mut self, body: Vec<u8>) -> Option<Response> {
        Some(Response {
            status: self.status,
            body,
        })
    }

    /// Consumes what it can of the buffer. `Some` when the response is complete.
    fn parse(&mut self) -> Result<Option<Response>, Malformed> {
        loop {
            match self.state {
                State::Status => {
                    let Some(end) = find_crlf(&self.buffer) else {
                        return Ok(None);
                    };
                    let line = &self.buffer[..end];
                    let code = line.strip_prefix(b"HTTP/1.1 ").ok_or(Malformed)?;
                    let [a, b, c, b' ', ..] = *code else {
                        return Err(Malformed);
                    };
                    let code = String::from_utf8_lossy(&[a, b, c]).into_owned();
                    self.status = u16::try_from(atoi(&code))
                        .ok()
                        .filter(|s| (100..600).contains(s))
                        .ok_or(Malformed)?;
                    self.buffer.drain(..end + 2);
                    self.state = State::Headers;
                }
                State::Headers => {
                    let Some(end) = find_crlf(&self.buffer) else {
                        return Ok(None);
                    };
                    if end == 0 {
                        self.state = State::Body;
                    } else {
                        let line = self.buffer[..end].to_vec();
                        self.header(&line)?;
                    }
                    self.buffer.drain(..end + 2);
                }
                State::Body => match self.length {
                    Length::Chunked => self.state = State::ChunkSize,
                    Length::Unknown => return Ok(self.finish(Vec::new())),
                    Length::Fixed(length) => {
                        if self.buffer.len() < length {
                            return Ok(None);
                        }
                        let body = self.buffer[..length].to_vec();
                        return Ok(self.finish(body));
                    }
                },
                State::ChunkSize => {
                    let Some(end) = find_crlf(&self.buffer) else {
                        return Ok(None);
                    };
                    if end == 0 || end >= MAX_HEADER_FIELD {
                        return Err(Malformed);
                    }
                    let size = chunk_size(&self.buffer[..end], self.body.len())?;
                    self.buffer.drain(..end + 2);
                    // a zero size is followed by the final CRLF only, there are no trailers
                    self.state = match size {
                        0 => State::LastChunkEnd,
                        _ => State::ChunkData(size),
                    };
                }
                State::ChunkData(left) => {
                    if self.buffer.is_empty() {
                        return Ok(None);
                    }
                    let n = left.min(self.buffer.len());
                    self.body.extend(self.buffer.drain(..n));
                    self.state = if n == left {
                        State::ChunkEnd
                    } else {
                        State::ChunkData(left - n)
                    };
                }
                State::ChunkEnd | State::LastChunkEnd => {
                    let Some(end) = self.buffer.first_chunk::<2>() else {
                        return Ok(None);
                    };
                    if end != b"\r\n" {
                        return Err(Malformed);
                    }
                    self.buffer.drain(..2);
                    match self.state {
                        State::LastChunkEnd => {
                            let body = std::mem::take(&mut self.body);
                            return Ok(self.finish(body));
                        }
                        _ => self.state = State::ChunkSize,
                    }
                }
            }
        }
    }

    /// One header line, without its CRLF. Only the two headers that frame the body matter.
    fn header(&mut self, line: &[u8]) -> Result<(), Malformed> {
        let separator = line.windows(2).position(|w| w == b": ").ok_or(Malformed)?;
        let (name, value) = (&line[..separator], &line[separator + 2..]);
        if name.len() >= MAX_HEADER_FIELD || value.len() >= MAX_HEADER_FIELD {
            return Err(Malformed);
        }
        // C compares NUL-terminated strings
        let value = value.split(|b| *b == 0).next().unwrap_or_default();
        if name.eq_ignore_ascii_case(b"content-length") {
            match self.length {
                Length::Unknown => {
                    // str2u() into an int
                    let text = String::from_utf8_lossy(value);
                    let digits = text
                        .trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
                        .bytes()
                        .take_while(u8::is_ascii_digit);
                    let number = digits.fold(0u32, |n, d| {
                        n.wrapping_mul(10).wrapping_add(u32::from(d - b'0'))
                    });
                    let number = i32::try_from(number).map_err(|_| Malformed)?;
                    self.length = Length::Fixed(number as usize);
                }
                // the first one wins
                Length::Fixed(_) => {}
                Length::Chunked => return Err(Malformed),
            }
        } else if name.eq_ignore_ascii_case(b"transfer-encoding") && value == b"chunked" {
            if self.length != Length::Unknown {
                return Err(Malformed);
            }
            self.length = Length::Chunked;
        }
        Ok(())
    }
}

/// `1*HEXDIG`, then blanks and an ignored extension. Checked against the cap before anything is
/// allocated.
fn chunk_size(line: &[u8], received: usize) -> Result<usize, Malformed> {
    if line.contains(&0) {
        return Err(Malformed);
    }
    let digits = line.iter().take_while(|b| b.is_ascii_hexdigit()).count();
    if digits == 0 {
        return Err(Malformed);
    }
    let mut size = 0usize;
    for byte in &line[..digits] {
        size = size * 16 + char::from(*byte).to_digit(16).ok_or(Malformed)? as usize;
        if size > MAX_CHUNKED_BODY - received {
            return Err(Malformed);
        }
    }
    let rest = line[digits..].iter().find(|b| !matches!(b, b' ' | b'\t'));
    match rest {
        None | Some(b';') => Ok(size),
        Some(_) => Err(Malformed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNKED: &[u8] = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";

    fn parse(input: &[u8], step: usize) -> Result<Option<Response>, Malformed> {
        let mut parser = Parser::default();
        for part in input.chunks(step) {
            parser.buffer.extend_from_slice(part);
            if let Some(response) = parser.parse()? {
                return Ok(Some(response));
            }
        }
        Ok(None)
    }

    fn chunked(body: &[u8]) -> Result<Option<Response>, Malformed> {
        parse(&[CHUNKED, body].concat(), 7)
    }

    fn ok(status: u16, body: &[u8]) -> Result<Option<Response>, Malformed> {
        Ok(Some(Response {
            status,
            body: body.to_vec(),
        }))
    }

    // the cases of https_client_chunked_unittest()
    #[test]
    fn chunked_bodies_are_joined_and_malformed_ones_refused() {
        assert_eq!(
            chunked(b"3\r\nabc\r\nA\r\n0123456789\r\n0\r\n\r\n"),
            ok(200, b"abc0123456789")
        );
        assert_eq!(
            chunked(b"1a;name=value\r\nabcdefghijklmnopqrstuvwxyz\r\n3 ;x\r\nend\r\n0\r\n\r\n"),
            ok(200, b"abcdefghijklmnopqrstuvwxyzend")
        );
        assert_eq!(
            chunked(b"0000B\r\nhello world\r\n0\r\n\r\n"),
            ok(200, b"hello world")
        );
        assert_eq!(chunked(b"0\r\n\r\n"), ok(200, b""));
        let malformed: [&[u8]; 9] = [
            b"7ffffffffffffffe\r\n",
            b"100001\r\n",
            b"zz\r\n",
            b"12zz\r\n",
            b"+1a\r\n",
            b" 1a\r\n",
            b"1\0\r\n",
            b"\r\n",
            b"3\r\nabc\r\n\r\n",
        ];
        for body in malformed {
            assert_eq!(chunked(body), Err(Malformed), "{body:?}");
        }
    }

    #[test]
    fn the_chunked_cap_holds_across_chunks() {
        let chunk = [b"8000\r\n".as_slice(), &[b'a'; 32768], b"\r\n"].concat();
        let mut parser = Parser::default();
        parser.buffer.extend_from_slice(CHUNKED);
        for _ in 0..32 {
            parser.buffer.extend_from_slice(&chunk);
            assert_eq!(parser.parse(), Ok(None));
        }
        parser.buffer.extend_from_slice(b"8000\r\n");
        assert_eq!(parser.parse(), Err(Malformed));
    }

    #[test]
    fn a_wrong_status_line_or_contradicting_headers_are_malformed() {
        let head = |headers: &str| format!("HTTP/1.1 201 Created\r\n{headers}\r\n").into_bytes();
        let with = |headers: &str, body: &str| {
            parse(&[head(headers), body.as_bytes().to_vec()].concat(), 3)
        };
        assert_eq!(with("Content-Length: 2\r\n", "hi"), ok(201, b"hi"));
        assert_eq!(
            with("content-length: 2\r\nContent-Length: 9\r\n", "hi"),
            ok(201, b"hi")
        );
        assert_eq!(with("", ""), ok(201, b""));
        assert_eq!(with("Content-Length: x\r\n", ""), ok(201, b""));
        for bad in [
            "Content-Length:2\r\n",
            "Content-Length: 4294967295\r\n",
            "Content-Length: 2\r\nTransfer-Encoding: chunked\r\n",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n",
        ] {
            assert_eq!(with(bad, "hi"), Err(Malformed), "{bad}");
        }
        let long = format!("X: {}\r\n", "v".repeat(MAX_HEADER_FIELD));
        assert_eq!(with(&long, ""), Err(Malformed));
        for status in [
            "HTTP/1.0 200 OK",
            "HTTP/1.1 200",
            "HTTP/1.1 099 x",
            "HTTP/1.1 600 x",
        ] {
            let reply = format!("{status}\r\n\r\n");
            assert_eq!(parse(reply.as_bytes(), 100), Err(Malformed), "{status}");
        }
    }
}
