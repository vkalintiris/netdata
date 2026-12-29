//! The response, its header block and the wire form of its body.

use std::time::{SystemTime, UNIX_EPOCH};

use zlib_rs::{Deflate, DeflateConfig, DeflateFlush, ReturnCode, Strategy};

use crate::protocol::{ContentType, rfc7231_date, status_text};
use crate::request::{Method, Request, Transport};

/// The pseudo status of the redirect to HTTPS; it goes out as `399` and counts as 301.
pub(crate) const HTTPS_UPGRADE: u16 = 399;
const CHUNK: usize = 16 * 1024;
const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];

/// What a handler fills in.
#[derive(Debug, Clone, Default)]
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
}

impl Response {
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
    fn compress(self, body: &[u8]) -> Vec<u8> {
        let config = DeflateConfig {
            level: self.level.clamp(1, 9),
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
        };
        // fixed and huffman-only coding can exceed compress_bound()
        let mut out = vec![0; body.len() + body.len() / 4 + 1024];
        let (written, rc) = zlib_rs::compress_slice(&mut out, body, config);
        debug_assert_eq!(rc, ReturnCode::Ok);
        let n = written.len();
        out.truncate(n);
        out
    }

    /// A stream that is flushed and never finished, which is what C does outside the data methods.
    fn compress_open(self, body: &[u8]) -> Vec<u8> {
        let mut deflate = Deflate::new(self.level.clamp(1, 9), false, 15);
        let mut out = GZIP_HEADER.to_vec();
        deflate_sync(&mut deflate, body, &mut out);
        out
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
    /// Bytes of the body after compression, before chunking.
    pub content: usize,
    pub keep_alive: bool,
    /// The status of the access log.
    pub code: u16,
}

/// Drops a body the status does not allow, compresses, and writes the header block, as
/// `web_client_build_http_header()` and the send functions of `web_client.c` do.
pub(crate) fn encode(
    req: &Request,
    resp: &mut Response,
    settings: &HeaderSettings,
    gzip: Gzip,
) -> Encoded {
    let cloud = req.client.transport == Transport::Cloud;
    let mut keep_alive = req.keep_alive;
    let mut zipped = req.gzip;
    let mut chunked = zipped && !cloud;
    if matches!(resp.code, 204 | 205 | 304) {
        resp.body.clear();
        (zipped, chunked, keep_alive) = (false, false, false);
    }

    let mut body = std::mem::take(&mut resp.body);
    if cloud && zipped && !body.is_empty() {
        body = gzip.compress(&body);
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
        if body.is_empty() {
            // C sends the header alone and closes
            keep_alive = false;
        } else {
            let data = matches!(
                req.method,
                Method::Get | Method::Post | Method::Put | Method::Delete
            );
            let compressed = if data {
                gzip.compress(&body)
            } else {
                gzip.compress_open(&body)
            };
            content = compressed.len();
            body = Vec::with_capacity(compressed.len() + 64);
            for chunk in compressed.chunks(CHUNK) {
                body.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
                body.extend_from_slice(chunk);
                body.extend_from_slice(b"\r\n");
            }
            body.extend_from_slice(b"0\r\n\r\n");
        }
    }

    Encoded {
        header: h,
        body,
        content,
        keep_alive,
        code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_strategy_fits_incompressible_data() {
        let mut x = 1u64;
        let body: Vec<u8> = (0..300_000)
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
                let compressed = gzip.compress(&body);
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
