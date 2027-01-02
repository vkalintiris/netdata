//! The request: completeness, method and target, headers. Follows `http_request_validate()`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Weak;
use std::time::Instant;

use tokio::sync::watch;
use uuid::Uuid;

use crate::acl::{Acl, Auth, AuthMethod, Role, access};
use crate::memory::Room;
use crate::protocol::{ContentType, url_decode};
use crate::system::{Socket, peer_closed};

/// The request, headers and body together, may not exceed this.
pub const MAX_REQUEST_SIZE: usize = 1024 * 1024;
const MAX_FETCH_TRIES: usize = MAX_REQUEST_SIZE.div_ceil(512);
const MAX_HOST_LEN: usize = 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Method {
    #[default]
    Get,
    Options,
    Post,
    Put,
    Delete,
    /// A child asking to stream its metrics.
    Stream,
    /// A GET that asks to be upgraded.
    WebSocket,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Options => "OPTIONS",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
            Method::Stream => "STREAM",
            Method::WebSocket => "WEBSOCKET",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Transport {
    #[default]
    Tcp,
    Unix,
    /// A request relayed by Netdata Cloud; there is no socket.
    Cloud,
}

/// What is known about the other side of a connection.
#[derive(Debug, Clone, Default)]
pub struct Client {
    /// Counts the connections of this server.
    pub id: u64,
    pub transport: Transport,
    pub(crate) peer: Option<SocketAddr>,
    /// Numeric, `localhost` for the loopback addresses, `-` for a unix socket.
    pub ip: String,
    pub port: String,
    /// The name from a reverse lookup, when an access list needed it.
    pub host: String,
    pub tls: bool,
}

/// The WebSocket related headers.
#[derive(Debug, Clone, Default)]
pub(crate) struct Upgrade {
    pub(crate) connection_upgrade: bool,
    pub(crate) websocket: bool,
    pub(crate) key: Option<String>,
    /// `None` without the header.
    pub(crate) protocol: Option<String>,
    pub(crate) deflate: Option<Deflate>,
}

/// The parameters of a `permessage-deflate` offer; window bits of 0 mean "not given a value".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Deflate {
    pub(crate) client_no_context_takeover: bool,
    pub(crate) server_no_context_takeover: bool,
    pub(crate) client_window_bits: Option<u8>,
    pub(crate) server_window_bits: Option<u8>,
}

/// One parsed request.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub client: Client,
    pub method: Method,
    /// The target exactly as sent.
    pub url_as_received: Vec<u8>,
    /// The decoded path, without the query. Empty for STREAM.
    pub path: String,
    /// The decoded query, starting with `?` when there is one. For STREAM, the whole target.
    pub query: String,
    pub body: Vec<u8>,
    pub body_type: ContentType,
    /// The `Content-Type` of a body as sent, empty without one. [`Request::body_type`] knows only some types.
    pub content_type: Vec<u8>,
    pub(crate) origin: Option<Vec<u8>>,
    pub host: Option<Vec<u8>>,
    /// Kept for STREAM only.
    pub user_agent: Option<String>,
    pub(crate) forwarded_host: Option<String>,
    /// The first `X-Forwarded-For` address, when it is one.
    pub forwarded_for: String,
    pub auth_token: Option<String>,
    /// The bearer token that [`Request::auth`] comes from. The handler accepted it, so it is
    /// known and not expired; a token it refused is never here.
    pub verified_bearer: Option<String>,
    /// The first registry cookie.
    pub registry_cookie: String,
    pub mcp_session_id: Uuid,
    pub mcp_preview_key: bool,
    pub transaction: Uuid,
    pub(crate) accept_json: bool,
    pub accept_sse: bool,
    pub(crate) accept_text: bool,
    pub do_not_track: bool,
    pub keep_alive: bool,
    pub(crate) gzip: bool,
    pub auth: Auth,
    /// What the port offers, and what this client may use of it.
    pub port_acl: Acl,
    pub acl: Acl,
    /// The path is `/mcp` or `/sse`, or below them.
    pub(crate) path_is_mcp: bool,
    pub(crate) upgrade: Upgrade,
    /// The last address of `X-Forwarded-For`: whom the nearest proxy speaks for.
    pub(crate) nearest: Option<IpAddr>,
    pub(crate) link: Link,
}

/// What ties a request to the server that runs it. The server owns both: a copy of the request that outlives the
/// handler must neither keep the connection open nor hold memory.
#[derive(Debug, Clone, Default)]
pub(crate) struct Link {
    /// Not there for a request that came another way.
    pub(crate) socket: Option<Weak<Socket>>,
    pub(crate) room: Room,
    pub(crate) stopping: Option<watch::Receiver<bool>>,
    pub(crate) received: Option<Instant>,
}

impl Link {
    /// The client left, or its connection was given up.
    pub fn gone(&self) -> bool {
        self.socket
            .as_ref()
            .is_some_and(|socket| socket.upgrade().is_none_or(|socket| peer_closed(&socket)))
    }

    pub fn stopping(&self) -> bool {
        self.stopping.as_ref().is_some_and(|stop| *stop.borrow())
    }
}

impl Request {
    /// The client closed the connection while the request was being served, or the server stops: the handler has to
    /// end. Of a WebSocket it is that of the whole session.
    pub fn cancelled(&self) -> bool {
        self.link.stopping() || self.link.gone()
    }

    /// When the request was complete, before it waited for its turn: what a `timeout` counts from. `None` when it did
    /// not come through a socket.
    pub fn received(&self) -> Option<Instant> {
        self.link.received
    }

    /// The memory for the answer. A handler that makes a large one asks for it while the answer grows.
    pub fn room(&self) -> Room {
        self.link.room.clone()
    }

    /// Whether the server takes a [`Later`](crate::Later). Cloud and tests do not.
    pub fn can_wait(&self) -> bool {
        let socket = self.link.socket.as_ref();
        socket.is_some_and(|socket| socket.strong_count() > 0)
    }

    /// [`Request::url_as_received`] for a log: without the values that let somebody in.
    pub fn url_for_log(&self) -> String {
        crate::url_log::without_secrets(&self.url_as_received)
    }

    /// `X-Forwarded-For` when present, else the address of the connection.
    pub fn client_address(&self) -> &str {
        if self.forwarded_for.is_empty() {
            &self.client.ip
        } else {
            &self.forwarded_for
        }
    }
}

/// The verdict on the bytes received so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validation {
    Ok,
    Incomplete,
    NotSupported,
    MalformedUrl,
    UriTooLong,
    MalformedHeader,
    /// A body without a length, or in chunks.
    LengthRequired,
    TooManyReadRetries,
    /// A plain request on a port that wants TLS.
    Redirect,
}

/// What a bearer token turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bearer {
    Unknown,
    /// The MCP developer preview key.
    McpPreviewKey,
    Identity(Auth),
}

/// What the parser needs from the server's configuration.
pub struct ParseRules<'a> {
    pub respect_do_not_track: bool,
    pub gzip: bool,
    /// The server has a certificate, so it can redirect to HTTPS.
    pub tls_available: bool,
    pub bearer: &'a dyn Fn(&str) -> Bearer,
}

fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

fn is_space(c: u8) -> bool {
    c.is_ascii_whitespace() || c == 0x0b
}

fn find(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// The text C sees: up to the first NUL.
fn c_text(buf: &[u8]) -> &[u8] {
    &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]
}

/// The values of every `name:` line of a complete header section.
fn header_values<'a>(head: &'a [u8], name: &'a str) -> impl Iterator<Item = &'a [u8]> {
    head.split(|&c| c == b'\n').skip(1).filter_map(move |line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let (n, rest) = line.split_at_checked(name.len())?;
        let value = rest.strip_prefix(b":")?;
        n.eq_ignore_ascii_case(name.as_bytes())
            .then(|| trim_ows(value))
    })
}

fn content_length(values: impl Iterator<Item = impl AsRef<[u8]>>) -> Option<usize> {
    let mut length = None;
    for v in values {
        let v = std::str::from_utf8(v.as_ref()).ok()?;
        if v.is_empty() || !v.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let parsed: usize = v.parse().ok()?;
        if length.is_some_and(|l| l != parsed) {
            return None;
        }
        length = Some(parsed);
    }
    length
}

enum LineCheck {
    /// Offsets of the colon and of the CR that ends the line.
    Line(usize, usize),
    /// Not completely received.
    Partial(usize),
    Malformed,
}

/// The syntax of the header line at `at` (RFC 9110 5.5, RFC 9112 5).
fn check_line(s: &[u8], at: usize) -> LineCheck {
    let line = &s[at..];
    if matches!(line.first(), Some(b' ' | b'\t')) {
        return LineCheck::Malformed;
    }
    let stop = |from: usize, extra: &[u8]| {
        line[from..]
            .iter()
            .position(|c| matches!(c, b'\r' | b'\n') || extra.contains(c))
            .map(|p| p + from)
    };
    let Some(colon) = stop(0, b":") else {
        return LineCheck::Partial(s.len());
    };
    if line[colon] != b':' || colon == 0 || matches!(line[colon - 1], b' ' | b'\t') {
        return LineCheck::Malformed;
    }
    let Some(end) = stop(colon + 1, b"") else {
        return LineCheck::Partial(s.len());
    };
    match (line[end], line.get(end + 1)) {
        (b'\r', None) => LineCheck::Partial(s.len()),
        (b'\r', Some(b'\n')) => LineCheck::Line(at + colon, at + end),
        _ => LineCheck::Malformed,
    }
}

fn header_section_is_valid(text: &[u8]) -> bool {
    let Some(end) = find(text, 0, b"\r\n\r\n") else {
        return true;
    };
    let mut at = find(text, 0, b"\r\n").unwrap_or(end);
    while at < end {
        match check_line(text, at + 2) {
            LineCheck::Line(_, cr) => at = cr,
            LineCheck::Partial(_) => return true,
            LineCheck::Malformed => return false,
        }
    }
    true
}

/// The methods, each with the space that ends it in the request line.
const METHODS: [(&str, Method); 6] = [
    ("GET ", Method::Get),
    ("OPTIONS ", Method::Options),
    ("POST ", Method::Post),
    ("PUT ", Method::Put),
    ("DELETE ", Method::Delete),
    ("STREAM ", Method::Stream),
];

/// Whether more bytes are needed to tell the method.
fn method_is_partial(received: &[u8]) -> bool {
    !received.is_empty()
        && METHODS
            .iter()
            .any(|(name, _)| received.len() < name.len() && name.as_bytes().starts_with(received))
}

/// Collects the bytes of one request and judges them after every read.
#[derive(Debug, Default)]
pub struct RequestReader {
    buf: Vec<u8>,
    tries: usize,
    /// Length at the previous attempt.
    last_len: usize,
    /// Total length of a POST or PUT: 0 unknown yet, `usize::MAX` when it does not say.
    expected: usize,
    /// The client waits for a word before it sends the body.
    asks: bool,
    /// More came with the last request than belongs to it.
    surplus: bool,
}

impl RequestReader {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes received.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.buf
    }

    pub(crate) fn surplus(&self) -> bool {
        self.surplus
    }

    /// Whether the client waits for `100 Continue`. True once for a request.
    pub(crate) fn asks_to_continue(&mut self) -> bool {
        std::mem::take(&mut self.asks)
    }

    /// Ready for the next request of a kept-alive connection.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    fn reset_progress(&mut self) {
        (self.tries, self.last_len, self.expected) = (0, 0, 0);
    }

    fn is_post_or_put(&self) -> bool {
        self.buf.starts_with(b"POST ") || self.buf.starts_with(b"PUT ")
    }

    /// Whether everything has arrived, searching for the end of the headers from `from`.
    /// Moves the body of a complete POST or PUT to the request.
    fn complete(&mut self, from: usize, req: &mut Request) -> bool {
        let len = self.buf.len();
        if len < 4 {
            return false;
        }
        let from = from.max(4) - 4;
        let text = c_text(&self.buf);
        if !self.is_post_or_put() {
            let end = find(text, from, b"\r\n\r\n");
            self.surplus = end.is_some_and(|end| end + 4 < len);
            return end.is_some();
        }
        if self.expected == usize::MAX {
            return false;
        }
        let framing = || {
            let end = find(text, 0, b"\r\n\r\n")?;
            let length = content_length(header_values(&text[..end], "Content-Length"))?;
            Some((end, (end + 4).checked_add(length)?))
        };
        if self.expected == 0 {
            // the first attempt may hold the whole request
            let start = if self.last_len == len && self.tries == 1 {
                0
            } else {
                from + 4
            };
            if find(text, start.min(text.len()), b"\r\n\r\n").is_none() {
                return false;
            }
            self.expected = framing().map_or(usize::MAX, |(_, total)| total);
            if let Some(end) = find(text, 0, b"\r\n\r\n") {
                let expects = header_values(&text[..end], "Expect").next();
                self.asks = expects.is_some_and(|v| v.eq_ignore_ascii_case(b"100-continue"));
            }
        }
        if len < self.expected {
            return false;
        }
        let Some((end, total)) = framing() else {
            return false;
        };
        self.surplus = len > total;
        req.body_type = header_values(&text[..end], "Content-Type").next().map_or(
            ContentType::TextPlain,
            |v| {
                let media = v
                    .split(|&c| is_space(c) || c == b';')
                    .next()
                    .unwrap_or_default();
                ContentType::from_name(&String::from_utf8_lossy(media))
            },
        );
        req.content_type = header_values(&text[..end], "Content-Type")
            .next()
            .unwrap_or_default()
            .to_vec();
        // the reader keeps the headers only: a body can be large
        let headers = self.buf[..end + 4].to_vec();
        let mut body = std::mem::replace(&mut self.buf, headers);
        body.truncate(total);
        body.drain(..end + 4);
        body.shrink_to_fit();
        req.body = body;
        true
    }

    fn malformed_header(&mut self, req: &mut Request) -> Validation {
        // earlier lines may have asked for keep-alive: the answer closes anyway
        req.keep_alive = false;
        self.reset_progress();
        Validation::MalformedHeader
    }

    /// Judges what has been received. `req` accumulates the parsed request.
    pub fn validate(&mut self, req: &mut Request, rules: &ParseRules) -> Validation {
        let last = self.last_len;
        let expected_before = self.expected;
        let len = self.buf.len();
        self.last_len = len;
        self.tries += 1;

        // C waits for ever for the end of a body in chunks or without a length
        let without_length = |r: &Self| r.expected == usize::MAX;
        // a POST or PUT waits for its body; check its headers as soon as they are all there
        let headers_malformed = |r: &Self| {
            expected_before == 0 && r.expected != 0 && !header_section_is_valid(c_text(&r.buf))
        };

        let complete = if last != 0 {
            let from = last.saturating_sub(4);
            let from = if len <= from { 0 } else { from };
            if !self.complete(from, req) {
                if headers_malformed(self) {
                    return self.malformed_header(req);
                }
                if without_length(self) {
                    self.reset_progress();
                    return Validation::LengthRequired;
                }
                if self.tries > MAX_FETCH_TRIES {
                    tracing::info!("disabling slow client after {} reads", self.tries);
                    self.reset_progress();
                    return Validation::TooManyReadRetries;
                }
                // a method that was not whole at the last look has not been judged yet
                if !method_is_partial(&self.buf[..last]) {
                    return Validation::Incomplete;
                }
                false
            } else {
                true
            }
        } else {
            self.complete(0, req)
        };

        if method_is_partial(&self.buf) {
            return Validation::Incomplete;
        }
        let method = METHODS
            .iter()
            .find(|(name, _)| self.buf.starts_with(name.as_bytes()));
        let Some(&(name, method)) = method else {
            self.reset_progress();
            return Validation::NotSupported;
        };
        req.method = method;
        let target = name.len();
        if method == Method::Stream && !req.client.tls && req.port_acl.contains(Acl::SSL_FORCE) {
            let text = String::from_utf8_lossy(c_text(&self.buf));
            let hostname = text
                .split_once("hostname=")
                .and_then(|(_, rest)| rest.split_once('&'))
                .map_or("not available", |(name, _)| name);
            tracing::error!(
                "the server requires encrypted connections, enable SSL on child '{hostname:.255}'"
            );
            self.reset_progress();
            return Validation::NotSupported;
        }
        if !complete {
            if headers_malformed(self) {
                return self.malformed_header(req);
            }
            if without_length(self) {
                self.reset_progress();
                return Validation::LengthRequired;
            }
            return Validation::Incomplete;
        }

        let text = c_text(&self.buf).to_vec();
        let line_end = text[target..]
            .iter()
            .position(|&c| c == b'\r' || c == b'\n')
            .map_or(text.len(), |p| p + target);
        // a stray CR or LF would stay in the target, which the redirect echoes
        match (text.get(line_end), text.get(line_end + 1)) {
            (Some(b'\n'), _) => return self.malformed_header(req),
            (Some(b'\r'), Some(&next)) if next != b'\n' => return self.malformed_header(req),
            _ => {}
        }
        let Some(protocol) = find(&text[..line_end], target, b" HTTP/") else {
            return Validation::Incomplete;
        };

        let mut at = protocol;
        while at < text.len() {
            let Some(cr) = find(&text, at, b"\r") else {
                break;
            };
            at = cr + 1;
            if at >= text.len() {
                break;
            }
            let lf = text[at] == b'\n';
            at += 1;
            if !lf {
                continue;
            }
            if text[at..].starts_with(b"\r\n") {
                let decoded = decode_target(req, &self.buf[target..protocol]);
                self.reset_progress();
                if decoded != Validation::Ok {
                    return decoded;
                }
                let wants_tls = req.port_acl.contains(Acl::SSL_FORCE)
                    || req.port_acl.contains(Acl::SSL_DEFAULT);
                if req.client.transport == Transport::Tcp
                    && rules.tls_available
                    && !req.client.tls
                    && wants_tls
                    && req.method != Method::Stream
                {
                    return Validation::Redirect;
                }
                return Validation::Ok;
            }
            match check_line(&text, at) {
                LineCheck::Line(colon, cr) => {
                    let value = trim_ows(&text[colon + 1..cr]);
                    apply_header(req, rules, &text[at..colon], value);
                    at = cr;
                }
                LineCheck::Partial(end) => at = end,
                LineCheck::Malformed => return self.malformed_header(req),
            }
        }
        Validation::Incomplete
    }
}

fn decode_target(req: &mut Request, target: &[u8]) -> Validation {
    if target.len() >= MAX_REQUEST_SIZE {
        return Validation::UriTooLong;
    }
    if req.url_as_received.is_empty() {
        req.url_as_received = target.to_vec();
    }
    req.path_is_mcp = false;
    let Some(decoded) = url_decode(target) else {
        return Validation::MalformedUrl;
    };
    if req.method == Method::Stream {
        req.path.clear();
        req.query = decoded;
        return Validation::Ok;
    }
    let split = decoded.find('?').unwrap_or(decoded.len());
    req.query = decoded[split..].to_string();
    req.path = decoded;
    req.path.truncate(split);
    req.path_is_mcp = ["/mcp", "/sse"].iter().any(|p| {
        req.path
            .strip_prefix(p)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    Validation::Ok
}

fn truncated(v: &[u8], max: usize) -> &[u8] {
    &v[..v.len().min(max)]
}

fn lossy(v: &[u8], max: usize) -> String {
    String::from_utf8_lossy(truncated(v, max)).into_owned()
}

fn contains_ignore_case(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn apply_header(req: &mut Request, rules: &ParseRules, name: &[u8], v: &[u8]) {
    let cloud = req.client.transport == Transport::Cloud && req.acl.intersects(Acl::ACLK);
    let name = String::from_utf8_lossy(name).to_ascii_lowercase();
    match name.as_str() {
        "origin" => req.origin = Some(v.to_vec()),
        "connection" => {
            req.keep_alive |= contains_ignore_case(v, "keep-alive");
            req.upgrade.connection_upgrade |= contains_ignore_case(v, "upgrade");
        }
        "dnt" if rules.respect_do_not_track => match v.first() {
            Some(b'0') => req.do_not_track = false,
            Some(b'1') => req.do_not_track = true,
            _ => {}
        },
        "user-agent" if req.method == Method::Stream => req.user_agent = Some(lossy(v, v.len())),
        "accept" => accept(req, v),
        "x-auth-token" => req.auth_token = Some(lossy(v, v.len())),
        "cookie" => cookie(req, v),
        "host" => req.host = Some(truncated(v, MAX_HOST_LEN).to_vec()),
        "accept-encoding" => req.gzip |= rules.gzip && contains_ignore_case(v, "gzip"),
        "x-forwarded-host" => req.forwarded_host = Some(lossy(v, MAX_HOST_LEN)),
        "x-forwarded-for" => {
            let mut entries = v.split(|&c| c == b',');
            if let Some(address) = entries.next().and_then(forwarded_for) {
                req.forwarded_for = address;
            }
            let last = v.rsplit(|&c| c == b',').next().and_then(forwarded_for);
            req.nearest = last.and_then(|address| address.parse().ok());
        }
        "x-transaction-id" => {
            if let Some(id) = uuid(v).filter(|id| !id.is_nil()) {
                req.transaction = id;
            }
        }
        "x-netdata-account-id" if cloud => {
            if let Some(id) = uuid(v) {
                req.auth.account_id = id;
            }
        }
        "x-netdata-role" if cloud => {
            // only the six names of a role, in any case; anything else is a member
            req.auth.role = match lossy(v, 98).to_ascii_lowercase().as_str() {
                "admin" => Role::Admin,
                "manager" => Role::Manager,
                "troubleshooter" => Role::Troubleshooter,
                "observer" => Role::Observer,
                "billing" => Role::Billing,
                _ => Role::Member,
            };
        }
        "x-netdata-permissions" if cloud => {
            req.auth.access = permissions(v);
            req.auth.method = AuthMethod::Cloud;
        }
        "x-netdata-user-name" if cloud => req.auth.user_name = lossy(v, 63),
        "x-netdata-auth" | "authorization" if !cloud => bearer(req, rules, v),
        "upgrade" => req.upgrade.websocket |= v.eq_ignore_ascii_case(b"websocket"),
        "sec-websocket-key" => req.upgrade.key = Some(lossy(v, v.len())),
        "sec-websocket-version" if v != b"13" => req.upgrade.websocket = false,
        "sec-websocket-protocol" => req.upgrade.protocol = Some(lossy(v, v.len())),
        "sec-websocket-extensions" => req.upgrade.deflate = deflate_offer(v),
        "mcp-session-id" => {
            req.mcp_session_id = Some(v)
                .filter(|v| v.len() == 36)
                .and_then(|v| Uuid::try_parse_ascii(v).ok())
                .unwrap_or_default();
        }
        _ => {}
    }
}

fn uuid(value: &[u8]) -> Option<Uuid> {
    nd_text::uuid::parse(truncated(value, 72)).map(Uuid::from_bytes)
}

/// The permissions that we know, of a number in base 16 that is read as far as it goes. The others fall out: Cloud sets all
/// 64 bits for a user who may do everything.
fn permissions(v: &[u8]) -> u32 {
    let v = v
        .strip_prefix(b"0x")
        .or_else(|| v.strip_prefix(b"0X"))
        .unwrap_or(v);
    v.iter()
        .map_while(|&c| (c as char).to_digit(16))
        .fold(0, |bits, digit| bits << 4 | digit)
        & access::ALL
}

fn accept(req: &mut Request, v: &[u8]) {
    (req.accept_json, req.accept_sse, req.accept_text) = (false, false, false);
    for entry in v.split(|&c| c == b',') {
        let media = trim_ows(entry.split(|&c| c == b';').next().unwrap_or_default());
        let is = |name: &str| {
            media
                .get(..name.len())
                .is_some_and(|m| m.eq_ignore_ascii_case(name.as_bytes()))
        };
        req.accept_json |= is("application/json");
        req.accept_sse |= is("text/event-stream");
        req.accept_text |= is("text/plain");
    }
}

fn cookie(req: &mut Request, v: &[u8]) {
    if !req.registry_cookie.is_empty() {
        return;
    }
    for pair in v.split(|&c| c == b';') {
        if let Some(value) = trim_ows(pair).strip_prefix(b"netdata_registry_id=") {
            req.registry_cookie = lossy(value, 36);
            return;
        }
    }
}

fn valid_port(s: &str) -> bool {
    (1..=5).contains(&s.len())
        && s.bytes().all(|c| c.is_ascii_digit())
        && s.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p))
}

/// An entry without its port, only when it is an address: it ends up in protocol lines.
fn forwarded_for(entry: &[u8]) -> Option<String> {
    let first = std::str::from_utf8(entry).ok()?;
    let first = first.trim_matches(|c: char| c.is_ascii() && is_space(c as u8));
    let (address, valid): (&str, fn(&str) -> bool) = if let Some(rest) = first.strip_prefix('[') {
        let (address, after) = rest.split_once(']')?;
        if !after.is_empty() && !after.strip_prefix(':').is_some_and(valid_port) {
            return None;
        }
        (address, |a| a.parse::<Ipv6Addr>().is_ok())
    } else {
        match first.split_once(':') {
            Some((address, port)) if !port.contains(':') => {
                if !valid_port(port) {
                    return None;
                }
                (address, |a| a.parse::<Ipv4Addr>().is_ok())
            }
            _ => (first, |a| a.parse::<IpAddr>().is_ok()),
        }
    };
    (address.len() < 46 && valid(address)).then(|| address.to_string())
}

fn bearer(req: &mut Request, rules: &ParseRules, v: &[u8]) {
    let Some((scheme, token)) = v.split_at_checked(7) else {
        return;
    };
    if !scheme.eq_ignore_ascii_case(b"Bearer ") {
        return;
    }
    let token = String::from_utf8_lossy(token);
    let token = token.trim_start_matches(|c: char| c.is_ascii() && is_space(c as u8));
    // browsers may send these
    if matches!(token, "" | "null" | "undefined") {
        return;
    }
    match (rules.bearer)(token) {
        Bearer::Unknown => {}
        Bearer::McpPreviewKey => req.mcp_preview_key = true,
        Bearer::Identity(mut auth) => {
            auth.method = AuthMethod::Bearer;
            req.auth = auth;
            req.verified_bearer = Some(token.to_string());
        }
    }
}

fn window_bits(value: &str) -> Option<u8> {
    let digits: String = value
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u8>().ok().filter(|b| (8..=15).contains(b))
}

/// The first `permessage-deflate` offer of the header.
fn deflate_offer(v: &[u8]) -> Option<Deflate> {
    let v = lossy(v, 1023);
    let offer = v
        .split(',')
        .map(str::trim)
        .find_map(|e| e.strip_prefix("permessage-deflate"))?;
    let mut deflate = Deflate::default();
    let Some(params) = offer.strip_prefix(';') else {
        return Some(deflate);
    };
    for param in params.split(';').map(str::trim) {
        match param {
            "client_no_context_takeover" => deflate.client_no_context_takeover = true,
            "server_no_context_takeover" => deflate.server_no_context_takeover = true,
            "server_max_window_bits" => deflate.server_window_bits = Some(0),
            "client_max_window_bits" => deflate.client_window_bits = Some(0),
            _ => {
                if let Some(bits) = param.strip_prefix("server_max_window_bits=") {
                    deflate.server_window_bits = window_bits(bits).or(deflate.server_window_bits);
                } else if let Some(bits) = param.strip_prefix("client_max_window_bits=") {
                    deflate.client_window_bits = window_bits(bits).or(deflate.client_window_bits);
                }
            }
        }
    }
    Some(deflate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_that_we_do_not_know_fall_out() {
        assert_eq!(permissions(b"0x7ff"), 0x7ff);
        assert_eq!(permissions(b"0xffffffffffffffff"), 0x7ff);
        assert_eq!(permissions(b"0x100000000000000001"), 1);
        assert_eq!(permissions(b"0x1800"), 0);
        assert_eq!(permissions(b"none"), 0);
    }
}
