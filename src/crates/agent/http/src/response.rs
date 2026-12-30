//! The response, its header block and the wire form of its body.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use zlib_rs::{Deflate, DeflateConfig, DeflateFlush, Status, Strategy};

use crate::protocol::{ContentType, rfc7231_date, status_text};
use crate::request::{Method, Request, Transport};

/// The pseudo status of the redirect to HTTPS; it goes out as `399` and counts as 301.
pub(crate) const HTTPS_UPGRADE: u16 = 399;
const CHUNK: usize = 16 * 1024;
/// How much is compressed between two looks at the client.
const STEP: usize = 1024 * 1024;
const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];

/// An answer that is not there yet. No thread waits for it. It is dropped when the client leaves.
pub struct Later(Pin<Box<dyn Future<Output = Response> + Send>>);

impl Later {
    pub fn new(answer: impl Future<Output = Response> + Send + 'static) -> Self {
        Self(Box::pin(answer))
    }
}

impl Future for Later {
    type Output = Response;

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Response> {
        self.0.as_mut().poll(cx)
    }
}

impl fmt::Debug for Later {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Later")
    }
}

/// What a handler fills in.
#[derive(Debug, Default)]
pub struct Response {
    pub code: u16,
    pub content_type: ContentType,
    pub body: Vec<u8>,
    /// More header lines, each ending in CRLF.
    pub headers: String,
    /// Responses are not cacheable unless said otherwise. Only a 200 can be.
    pub cacheable: bool,
    /// Seconds since the epoch; 0 takes the current time.
    pub date: i64,
    /// 0 is derived from `date`.
    pub expires: i64,
    pub has_cookies: bool,
    pub tracking_required: bool,
    /// The answer comes later, and replaces everything here. Only for a request that [can
    /// wait](Request::can_wait).
    pub later: Option<Later>,
}

impl Response {
    /// The server has too much to do. The client should try again.
    pub(crate) fn busy() -> Self {
        let mut busy = Self {
            headers: "Retry-After: 5\r\n".into(),
            ..Self::default()
        };
        busy.text(503, "The server is busy. Please try again later.");
        busy
    }

    /// Replaces the body by a plain text message.
    pub fn text(&mut self, code: u16, message: impl Into<Vec<u8>>) -> u16 {
        self.content_type = ContentType::TextPlain;
        self.body = message.into();
        self.code = code;
        code
    }

    /// Replaces the body by an HTML message.
    pub fn html(&mut self, code: u16, message: impl Into<Vec<u8>>) -> u16 {
        self.text(code, message);
        self.content_type = ContentType::Html;
        code
    }

    /// 451: the access lists do not allow this client.
    pub fn denied_by_acl(&mut self) -> u16 {
        self.text(451, "You need to be authorized to access this resource")
    }

    /// 403 for a signed in user, 412 otherwise.
    pub fn permission_denied(&mut self, signed_in: bool) -> u16 {
        if signed_in {
            self.text(
                403,
                "You don't have enough permissions to access this resource",
            )
        } else {
            self.text(412, "You need to be authorized to access this resource")
        }
    }

    pub fn service_unavailable(&mut self) -> u16 {
        self.text(503, "This service is currently unavailable.")
    }

    /// For bodies made by plugins or children: a browser must not treat them as a document.
    pub fn add_data_headers(&mut self) {
        self.headers
            .push_str("X-Content-Type-Options: nosniff\r\nContent-Security-Policy: sandbox\r\n");
    }
}

/// The gzip settings of `[web]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gzip {
    /// 1 to 9.
    pub level: i32,
    pub strategy: GzipStrategy,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GzipStrategy {
    #[default]
    Default,
    Filtered,
    HuffmanOnly,
    Rle,
    Fixed,
}

impl GzipStrategy {
    /// The configuration values; anything else is the default strategy.
    pub fn from_name(name: &str) -> Self {
        match name {
            "filtered" => Self::Filtered,
            "huffman only" => Self::HuffmanOnly,
            "rle" => Self::Rle,
            "fixed" => Self::Fixed,
            _ => Self::Default,
        }
    }
}

impl Default for Gzip {
    fn default() -> Self {
        Self {
            level: 3,
            strategy: GzipStrategy::Default,
        }
    }
}

impl Gzip {
    fn deflate(self) -> Deflate {
        Deflate::new_with_config(DeflateConfig {
            level: self.level.clamp(1, 9),
            // 15, and 16 for the header of gzip
            window_bits: 31,
            mem_level: 8,
            strategy: match self.strategy {
                GzipStrategy::Default => Strategy::Default,
                GzipStrategy::Filtered => Strategy::Filtered,
                GzipStrategy::HuffmanOnly => Strategy::HuffmanOnly,
                GzipStrategy::Rle => Strategy::Rle,
                GzipStrategy::Fixed => Strategy::Fixed,
            },
            ..DeflateConfig::default()
        })
    }

    /// Gives the compressed body to `sink` in pieces of at most [`CHUNK`] bytes. `false` when `gone` said that nobody
    /// wants it, or when it failed.
    fn compress(self, body: &[u8], gone: &dyn Fn() -> bool, mut sink: impl FnMut(&[u8])) -> bool {
        let mut deflate = self.deflate();
        let mut buf = vec![0u8; CHUNK];
        let mut filled = 0;
        let mut steps = body.chunks(STEP).peekable();
        loop {
            let mut input = steps.next().unwrap_or_default();
            let last = steps.peek().is_none();
            let flush = if last {
                DeflateFlush::Finish
            } else {
                DeflateFlush::NoFlush
            };
            loop {
                let (consumed, produced) = (deflate.total_in(), deflate.total_out());
                let Some(free) = buf.get_mut(filled..) else {
                    return false;
                };
                let Ok(status) = deflate.compress(input, free, flush) else {
                    return false;
                };
                let consumed = (deflate.total_in() - consumed) as usize;
                filled += (deflate.total_out() - produced) as usize;
                input = input.get(consumed..).unwrap_or_default();
                let ended = matches!(status, Status::StreamEnd);
                let full = filled == buf.len();
                if full || ended {
                    sink(buf.get(..filled).unwrap_or_default());
                    filled = 0;
                }
                if ended {
                    return true;
                }
                // with room left in the buffer, everything was taken
                if !last && !full {
                    break;
                }
            }
            if gone() {
                return false;
            }
        }
    }

    /// A stream that is flushed and never finished, which is what C does outside the data methods.
    fn compress_open(self, body: &[u8]) -> Vec<u8> {
        let mut deflate = Deflate::new(self.level.clamp(1, 9), false, 15);
        let mut out = GZIP_HEADER.to_vec();
        deflate_sync(&mut deflate, body, &mut out);
        out
    }
}

/// Appends `bytes` as chunks of `Transfer-Encoding: chunked`.
fn push_chunks(out: &mut Vec<u8>, bytes: &[u8]) {
    for chunk in bytes.chunks(CHUNK) {
        out.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
}

/// Feeds `input` and appends everything up to a sync flush.
pub(crate) fn deflate_sync(deflate: &mut Deflate, mut input: &[u8], out: &mut Vec<u8>) -> bool {
    let mut buf = [0u8; CHUNK];
    loop {
        let (in_before, out_before) = (deflate.total_in(), deflate.total_out());
        if deflate
            .compress(input, &mut buf, DeflateFlush::SyncFlush)
            .is_err()
        {
            return false;
        }
        let consumed = (deflate.total_in() - in_before) as usize;
        let produced = (deflate.total_out() - out_before) as usize;
        input = &input[consumed..];
        out.extend_from_slice(&buf[..produced]);
        if input.is_empty() && produced < buf.len() {
            return true;
        }
    }
}

/// The settings every header block depends on.
#[derive(Debug, Clone, Default)]
pub struct HeaderSettings {
    pub server_version: String,
    pub x_frame_options: Option<String>,
    pub respect_do_not_track: bool,
}

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The bytes of a response as they go on the wire.
#[derive(Debug, Default)]
pub(crate) struct Encoded {
    pub header: Vec<u8>,
    pub body: Vec<u8>,
    /// Bytes of the body before compression.
    pub plain: usize,
    /// Bytes of the body after compression, before chunking.
    pub content: usize,
    pub keep_alive: bool,
    /// The status of the access log.
    pub code: u16,
}

/// Drops a body the status does not allow, compresses, and writes the header block, as
/// `web_client_build_http_header()` and the send functions of `web_client.c` do. `None` when the client was `gone`
/// before the body was compressed.
pub(crate) fn encode(
    req: &Request,
    resp: &mut Response,
    settings: &HeaderSettings,
    gzip: Gzip,
    gone: &dyn Fn() -> bool,
) -> Option<Encoded> {
    let cloud = req.client.transport == Transport::Cloud;
    let mut keep_alive = req.keep_alive;
    let mut zipped = req.gzip;
    let mut chunked = zipped && !cloud;
    if matches!(resp.code, 204 | 205 | 304) {
        resp.body.clear();
        (zipped, chunked, keep_alive) = (false, false, false);
    }

    let mut body = std::mem::take(&mut resp.body);
    let plain = body.len();
    // nothing to compress: a client must not be told of a gzip stream that has no bytes
    if body.is_empty() {
        (zipped, chunked) = (false, false);
    }
    if cloud && zipped {
        let mut zipped = Vec::new();
        if !gzip.compress(&body, gone, |piece| zipped.extend_from_slice(piece)) {
            return None;
        }
        body = zipped;
    }

    let cacheable = resp.cacheable && resp.code == 200;
    let date = if resp.date != 0 { resp.date } else { now() };
    // C forgets the expiry date of anything that is not a 200
    let expires = if resp.expires != 0 && resp.code == 200 {
        resp.expires
    } else {
        date + if cacheable { 86_400 } else { 0 }
    };

    let mut h = Vec::with_capacity(512);
    let mut line = |parts: &[&[u8]]| {
        for p in parts {
            h.extend_from_slice(p);
        }
        h.extend_from_slice(b"\r\n");
    };
    let status = format!("HTTP/1.1 {} {}", resp.code, status_text(resp.code));
    line(&[status.as_bytes()]);
    let mut code = resp.code;
    if code == HTTPS_UPGRADE {
        line(&[
            b"Location: https://",
            req.host.as_deref().unwrap_or_default(),
            &req.url_as_received,
        ]);
        code = 301;
    } else {
        let connection: &[u8] = if keep_alive { b"keep-alive" } else { b"close" };
        line(&[b"Connection: ", connection]);
        line(&[
            b"Server: Netdata Embedded HTTP Server ",
            settings.server_version.as_bytes(),
        ]);
        line(&[
            b"Access-Control-Allow-Origin: ",
            req.origin.as_deref().unwrap_or(b"*"),
        ]);
        line(&[b"Access-Control-Allow-Credentials: true"]);
        line(&[b"Date: ", rfc7231_date(date).as_bytes()]);
        line(&[
            b"Content-Type: ",
            resp.content_type.header_value().as_bytes(),
        ]);
    }
    if req.path_is_mcp && req.method != Method::Options {
        line(&[b"Access-Control-Expose-Headers: Mcp-Session-Id"]);
    }
    if let Some(x) = &settings.x_frame_options {
        line(&[b"X-Frame-Options: ", x.as_bytes()]);
    }
    if settings.respect_do_not_track {
        if resp.has_cookies || resp.tracking_required {
            line(&[b"Tk: T;cookies"]);
        } else {
            line(&[b"Tk: N"]);
        }
    }
    if req.method == Method::Options {
        line(&[b"Access-Control-Allow-Methods: GET, POST, OPTIONS"]);
        let mcp: &[u8] = if req.path_is_mcp {
            b", authorization, mcp-protocol-version, mcp-session-id, last-event-id"
        } else {
            b""
        };
        line(&[
            b"Access-Control-Allow-Headers: accept, x-requested-with, origin, content-type, cookie, \
              pragma, cache-control, x-auth-token, x-netdata-auth, x-transaction-id",
            mcp,
        ]);
        line(&[b"Access-Control-Max-Age: 1209600"]);
    } else {
        if cacheable {
            line(&[b"Cache-Control: public"]);
        } else {
            line(&[b"Cache-Control: no-cache, no-store, must-revalidate"]);
            line(&[b"Pragma: no-cache"]);
        }
        line(&[b"Expires: ", rfc7231_date(expires).as_bytes()]);
    }
    h.extend_from_slice(resp.headers.as_bytes());
    let mut line = |s: &str| {
        h.extend_from_slice(s.as_bytes());
        h.extend_from_slice(b"\r\n");
    };
    if zipped {
        line("Content-Encoding: gzip");
    }
    if chunked {
        line("Transfer-Encoding: chunked");
    } else if !body.is_empty() {
        line(&format!("Content-Length: {}", body.len()));
    } else {
        // the length is unknown to the client, so the connection has to end
        keep_alive = false;
    }
    line(&format!("X-Transaction-ID: {}", req.transaction.simple()));
    line("");

    let mut content = body.len();
    if chunked {
        let data = matches!(
            req.method,
            Method::Get | Method::Post | Method::Put | Method::Delete
        );
        let mut framed = Vec::new();
        if data {
            content = 0;
            let complete = gzip.compress(&body, gone, |piece| {
                content += piece.len();
                push_chunks(&mut framed, piece);
            });
            if !complete {
                return None;
            }
        } else {
            let open = gzip.compress_open(&body);
            content = open.len();
            push_chunks(&mut framed, &open);
        }
        body = framed;
        body.extend_from_slice(b"0\r\n\r\n");
    }

    Some(Encoded {
        header: h,
        body,
        plain,
        content,
        keep_alive,
        code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_without_a_body_promises_no_stream() {
        let request = Request {
            gzip: true,
            ..Request::default()
        };
        for code in [200, 202, 204] {
            let mut response = Response {
                code,
                ..Response::default()
            };
            let settings = HeaderSettings::default();
            let encoded = encode(&request, &mut response, &settings, Gzip::default(), &|| {
                false
            });
            let encoded = encoded.expect("nobody left");
            let header = String::from_utf8(encoded.header).unwrap();
            assert!(encoded.body.is_empty(), "{header}");
            assert!(!header.contains("Content-Encoding"), "{header}");
            assert!(!header.contains("Transfer-Encoding"), "{header}");
        }
    }

    #[test]
    fn compression_ends_with_the_client() {
        let body = vec![b'x'; 10 * STEP];
        let looks = std::cell::Cell::new(0);
        let gone = || {
            looks.set(looks.get() + 1);
            looks.get() == 3
        };
        assert!(!Gzip::default().compress(&body, &gone, |_| ()));
        assert_eq!(looks.get(), 3);
    }

    #[test]
    fn every_strategy_fits_incompressible_data() {
        let mut x = 1u64;
        let body: Vec<u8> = (0..STEP + 300_000)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                (x >> 56) as u8
            })
            .collect();
        for name in ["default", "filtered", "huffman only", "rle", "fixed"] {
            for level in [1, 3, 9] {
                let gzip = Gzip {
                    level,
                    strategy: GzipStrategy::from_name(name),
                };
                let mut plain = Vec::new();
                let mut compressed = Vec::new();
                let whole = gzip.compress(&body, &|| false, |piece| {
                    compressed.extend_from_slice(piece)
                });
                assert!(whole);
                std::io::Read::read_to_end(
                    &mut flate2::read::GzDecoder::new(&compressed[..]),
                    &mut plain,
                )
                .unwrap();
                assert!(plain == body, "{name} {level}");
            }
        }
    }
}
