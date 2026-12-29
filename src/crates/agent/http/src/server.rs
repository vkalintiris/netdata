//! Accepting, TLS detection, the request cycle, keep-alive and the handoffs. Follows
//! `static-threaded.c` and `web_client_process_request_from_web_server()`.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::acl::{AccessLists, Acl, Auth, AuthMethod, Role};
use crate::conn::{Connection, Stream};
use crate::handler::{Completed, Handler, StreamReply, ensure_authorization};
use crate::listen::{DEFAULT_PORT, ListenSocket, Listener};
use crate::request::{
    Cancel, Client, MAX_REQUEST_SIZE, Method, ParseRules, Request, RequestReader, Transport,
    Validation,
};
use crate::response::{Encoded, Gzip, HTTPS_UPGRADE, HeaderSettings, Response, encode};
use crate::tls::TlsConfig;
use crate::websocket::{self, Clients};

const READ_SIZE: usize = 16 * 1024;

/// The `[web]` section.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind_to: String,
    pub default_port: u16,
    pub backlog: i32,
    /// Connections and listeners together; 0 takes a quarter of the open files limit.
    pub max_sockets: usize,
    /// Zero disables a timeout.
    pub idle_timeout: Duration,
    pub first_request_timeout: Duration,
    pub access: AccessLists,
    pub headers: HeaderSettings,
    /// `None` disables compression.
    pub gzip: Option<Gzip>,
    pub tls: Option<TlsConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind_to: "*".into(),
            default_port: DEFAULT_PORT,
            backlog: 4096,
            max_sockets: 0,
            idle_timeout: Duration::from_secs(60),
            first_request_timeout: Duration::from_secs(60),
            access: AccessLists::default(),
            headers: HeaderSettings::default(),
            gzip: Some(Gzip::default()),
            tls: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("cannot setup listen port(s) from '{0}'. Is Netdata already running?")]
    NoListener(String),
}

struct Shared {
    config: Config,
    handler: Arc<dyn Handler>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    clients: Clients,
    connections: AtomicU64,
}

/// The web server: open sockets and what serves them.
pub struct Server {
    shared: Arc<Shared>,
    listeners: Vec<Listener>,
}

impl Server {
    /// Opens the sockets and loads the certificate.
    pub fn bind(config: Config, handler: Arc<dyn Handler>) -> Result<Self, ServerError> {
        let tls = config.tls.as_ref().and_then(crate::tls::acceptor);
        let port = match config.default_port {
            0 => DEFAULT_PORT,
            port => port,
        };
        let listeners = crate::listen::open(&config.bind_to, port, config.backlog);
        if listeners.is_empty() {
            return Err(ServerError::NoListener(config.bind_to));
        }
        let shared = Arc::new(Shared {
            config,
            handler,
            tls,
            clients: Clients::default(),
            connections: AtomicU64::new(0),
        });
        Ok(Self { shared, listeners })
    }

    pub fn listeners(&self) -> &[Listener] {
        &self.listeners
    }

    /// The connected WebSocket clients, for broadcasts.
    pub fn websocket_clients(&self) -> Clients {
        self.shared.clients.clone()
    }

    /// Serves until `stop` completes, then closes the WebSockets and every connection.
    pub async fn run(self, stop: impl Future<Output = ()> + Send) {
        let max = match self.shared.config.max_sockets {
            0 => crate::sys::open_files_limit() / 4,
            n => n,
        };
        let permits = max
            .saturating_sub(self.listeners.len())
            .clamp(1, Semaphore::MAX_PERMITS);
        let permits = Arc::new(Semaphore::new(permits));
        let (stopping, stopped) = watch::channel(false);
        let connections = Arc::new(std::sync::Mutex::new(JoinSet::new()));

        let mut accepting = JoinSet::new();
        let mut udp = Vec::new();
        for listener in self.listeners {
            let acceptor = Acceptor {
                shared: self.shared.clone(),
                port_acl: listener.acl,
                permits: permits.clone(),
                stopped: stopped.clone(),
                connections: connections.clone(),
            };
            match listener.socket {
                ListenSocket::Tcp(socket) => match TcpListener::from_std(socket) {
                    Ok(socket) => {
                        accepting.spawn(acceptor.tcp(socket));
                    }
                    Err(e) => tracing::error!("cannot serve {}: {e}", listener.name),
                },
                ListenSocket::Unix(socket) => match UnixListener::from_std(socket) {
                    Ok(socket) => {
                        accepting.spawn(acceptor.unix(socket));
                    }
                    Err(e) => tracing::error!("cannot serve {}: {e}", listener.name),
                },
                ListenSocket::Udp(socket) => udp.push(socket),
            }
        }

        stop.await;
        accepting.shutdown().await;
        let _ = stopping.send(true);
        let mut connections =
            std::mem::take(&mut *connections.lock().unwrap_or_else(|e| e.into_inner()));
        let drain = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(Duration::from_secs(5), drain)
            .await
            .is_err()
        {
            connections.shutdown().await;
        }
    }
}

struct Acceptor {
    shared: Arc<Shared>,
    port_acl: Acl,
    permits: Arc<Semaphore>,
    stopped: watch::Receiver<bool>,
    connections: Arc<std::sync::Mutex<JoinSet<()>>>,
}

impl Acceptor {
    /// Waits while the server is full: the listener is not read then.
    async fn permit(&self) -> Option<OwnedSemaphorePermit> {
        self.permits.clone().acquire_owned().await.ok()
    }

    fn spawn(&self, stream: Stream, client: Client, permit: OwnedSemaphorePermit) {
        let session = Session {
            shared: self.shared.clone(),
            stopped: self.stopped.clone(),
            port_acl: self.port_acl,
        };
        let mut set = self.connections.lock().unwrap_or_else(|e| e.into_inner());
        while set.try_join_next().is_some() {}
        set.spawn(session.run(stream, client, permit));
    }

    fn client(&self, transport: Transport) -> Client {
        Client {
            id: self.shared.connections.fetch_add(1, Ordering::Relaxed) + 1,
            transport,
            ..Client::default()
        }
    }

    async fn failed(e: std::io::Error) {
        tracing::error!("accept failed: {e}");
        // out of descriptors: do not spin
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    async fn tcp(self, listener: TcpListener) {
        while let Some(permit) = self.permit().await {
            let (stream, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    Self::failed(e).await;
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let _ = socket2::SockRef::from(&stream).set_keepalive(true);
            let mut client = self.client(Transport::Tcp);
            let ip = peer.ip().to_canonical();
            client.ip = if ip.is_loopback() && (ip.is_ipv6() || ip.to_string() == "127.0.0.1") {
                "localhost".into()
            } else {
                ip.to_string()
            };
            client.port = peer.port().to_string();
            client.peer = Some(peer);
            self.spawn(Stream::Tcp(stream), client, permit);
        }
    }

    async fn unix(self, listener: UnixListener) {
        while let Some(permit) = self.permit().await {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(e) => {
                    Self::failed(e).await;
                    continue;
                }
            };
            let mut client = self.client(Transport::Unix);
            // what getnameinfo() says about a unix socket
            client.ip = "localhost".into();
            client.port = "UNIX".into();
            self.spawn(Stream::Unix(stream), client, permit);
        }
    }
}

/// What to do with a parsed request.
enum Action {
    Respond,
    /// Bytes without an HTTP header, then close.
    Raw(u16, Vec<u8>),
    Close,
    WebSocket(Box<websocket::Accepted>),
    Takeover(Box<dyn FnOnce(Connection) + Send>),
}

fn can_access_any(req: &Request) -> bool {
    let surfaces = [
        Acl::DASHBOARD,
        Acl::REGISTRY,
        Acl::BADGES,
        Acl::MANAGEMENT,
        Acl::NETDATACONF,
    ];
    surfaces.iter().any(|&s| req.acl.contains(s)) || (req.path_is_mcp && req.acl.contains(Acl::MCP))
}

const REDIRECT_PAGE: &str = "<!DOCTYPE html><!-- SPDX-License-Identifier: GPL-3.0-or-later --><html>\
<body onload=\"window.location.href ='https://'+ window.location.hostname + ':' + \
window.location.port + window.location.pathname + window.location.search\">Redirecting to safety \
connection, case your browser does not support redirection, please click <a \
onclick=\"window.location.href ='https://'+ window.location.hostname + ':'  + window.location.port \
+ window.location.pathname + window.location.search\">here</a>.</body></html>";

/// The answer to a request the parser refused.
fn refusal(verdict: Validation, received: usize, req: &mut Request, resp: &mut Response) {
    let message = match verdict {
        Validation::Redirect => {
            resp.html(HTTPS_UPGRADE, REDIRECT_PAGE);
            return;
        }
        Validation::Incomplete => {
            req.url_as_received = b"too big request".to_vec();
            format!(
                "Received request is too big  (received {received} bytes, max is {MAX_REQUEST_SIZE} bytes).\r\n"
            )
        }
        Validation::UriTooLong => {
            req.url_as_received = b"too long request URI".to_vec();
            resp.text(414, "Request URI is too long.\r\n");
            return;
        }
        Validation::MalformedUrl => "Malformed URL...\r\n".into(),
        Validation::MalformedHeader => "Malformed request header...\r\n".into(),
        Validation::TooManyReadRetries => "Too many retries to read request.\r\n".into(),
        _ => "HTTP method requested is not supported...\r\n".into(),
    };
    resp.text(400, message);
}

/// Runs the access checks and the handler for a valid request.
fn process(req: &mut Request, resp: &mut Response, handler: &dyn Handler) -> Action {
    if req.method == Method::Get && req.upgrade.connection_upgrade && req.upgrade.websocket {
        req.method = Method::WebSocket;
    }
    match req.method {
        Method::Stream => {
            if !req.acl.contains(Acl::STREAMING) {
                resp.denied_by_acl();
                return Action::Raw(resp.code, std::mem::take(&mut resp.body));
            }
            match handler.stream(req) {
                StreamReply::Takeover(owner) => return Action::Takeover(owner),
                StreamReply::Refuse { code, body } => return Action::Raw(code, body),
            }
        }
        Method::WebSocket => {
            // C builds no header for this refusal: the connection just closes
            if !req.acl.contains(Acl::DASHBOARD) && !req.acl.contains(Acl::MCP) {
                return Action::Close;
            }
            if let Some(accepted) = websocket::handshake(req, resp, handler) {
                return Action::WebSocket(Box::new(accepted));
            }
        }
        _ if !can_access_any(req) => {
            resp.denied_by_acl();
        }
        Method::Options => {
            resp.text(200, "OK");
        }
        Method::Get | Method::Post | Method::Put | Method::Delete => {
            ensure_authorization(req, handler);
            handler.handle(req, resp);
        }
    }
    Action::Respond
}

fn new_response() -> Response {
    Response {
        code: 200,
        ..Response::default()
    }
}

struct Session {
    shared: Arc<Shared>,
    stopped: watch::Receiver<bool>,
    port_acl: Acl,
}

/// Writes everything, giving up when nothing moves for `idle`.
async fn send(stream: &mut Stream, mut bytes: &[u8], idle: Duration) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let n = within(idle, stream.write(bytes)).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
    }
    within(idle, stream.flush()).await
}

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    if limit.is_zero() {
        return work.await;
    }
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// Whether the first byte of a connection opens a plain request. C compares a signed `char`, so
/// bytes above ASCII also count as TLS.
fn is_plaintext(first: u8) -> bool {
    first as i8 > 0x17
}

async fn detect_tls(
    stream: TcpStream,
    acceptor: &tokio_rustls::TlsAcceptor,
    client: &mut Client,
    idle: Duration,
) -> std::io::Result<Stream> {
    let mut first = [0u8; 1];
    if stream.peek(&mut first).await? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    if is_plaintext(first[0]) {
        return Ok(Stream::Tcp(stream));
    }
    // C restarts the idle timeout with every packet; here it bounds the whole handshake
    let stream = within(idle, acceptor.accept(stream)).await?;
    client.tls = true;
    Ok(Stream::Tls(Box::new(stream)))
}

impl Session {
    /// Applies the access lists, which may look names up.
    async fn admit(&self, mut client: Client) -> Option<(Client, Acl)> {
        let shared = self.shared.clone();
        let port_acl = self.port_acl;
        tokio::task::spawn_blocking(move || {
            let lists = &shared.config.access;
            if !lists
                .connections
                .allows(client.peer, &client.ip, &mut client.host)
            {
                tracing::warn!(
                    "permission denied for client '{}', port '{}'",
                    client.ip,
                    client.port
                );
                return None;
            }
            let acl = lists.connection_acl(port_acl, client.peer, &client.ip, &mut client.host);
            Some((client, acl))
        })
        .await
        .ok()
        .flatten()
    }

    async fn run(mut self, stream: Stream, client: Client, permit: OwnedSemaphorePermit) {
        let mut stopped = self.stopped.clone();
        let started = tokio::time::Instant::now();
        let first = self.shared.config.first_request_timeout;
        let deadline = (!first.is_zero()).then(|| started + first);

        let Some((mut client, acl)) = self.admit(client).await else {
            return;
        };
        let stream = match (stream, &self.shared.tls) {
            (Stream::Tcp(tcp), Some(acceptor)) => {
                let idle = self.shared.config.idle_timeout;
                let detect = detect_tls(tcp, acceptor, &mut client, idle);
                let detected = tokio::select! {
                    d = until(deadline, detect) => d,
                    () = websocket::stopped(&mut stopped) => return,
                };
                match detected {
                    Some(Ok(stream)) => stream,
                    _ => return,
                }
            }
            (stream, _) => stream,
        };

        tracing::debug!("connected: {} [{}]:{}", client.id, client.ip, client.port);
        let id = client.id;
        self.serve(stream, client, acl, deadline, permit).await;
        tracing::debug!("disconnected: {id}");
    }

    fn request(&self, client: &Client, acl: Acl) -> Request {
        Request {
            client: client.clone(),
            port_acl: self.port_acl,
            acl,
            transaction: Uuid::new_v4(),
            ..Request::default()
        }
    }

    async fn serve(
        &mut self,
        mut stream: Stream,
        client: Client,
        acl: Acl,
        first_deadline: Option<tokio::time::Instant>,
        permit: OwnedSemaphorePermit,
    ) {
        let shared = self.shared.clone();
        let config = &shared.config;
        let mut reader = RequestReader::default();
        let mut req = self.request(&client, acl);
        let mut buf = vec![0u8; READ_SIZE];
        let mut served = false;

        loop {
            // As in C, the idle timeout counts as soon as anything has arrived, and the first
            // request also has its own, whichever ends first.
            let received = served || !reader.is_empty() || matches!(stream, Stream::Tls(_));
            let idle = (received && !config.idle_timeout.is_zero())
                .then(|| tokio::time::Instant::now() + config.idle_timeout);
            let deadline = if served {
                idle
            } else {
                idle.into_iter().chain(first_deadline).min()
            };
            let read = tokio::select! {
                r = until(deadline, stream.read(&mut buf)) => r,
                () = websocket::stopped(&mut self.stopped) => return,
            };
            let Some(Ok(n @ 1..)) = read else { return };
            reader.push(&buf[..n]);

            let started = Instant::now();
            let verdict = {
                let bearer = |token: &str| shared.handler.bearer(token);
                let rules = ParseRules {
                    respect_do_not_track: config.headers.respect_do_not_track,
                    gzip: config.gzip.is_some(),
                    tls_available: shared.tls.is_some(),
                    bearer: &bearer,
                };
                reader.validate(&mut req, &rules)
            };
            if verdict == Validation::Incomplete && reader.len() <= MAX_REQUEST_SIZE {
                continue;
            }
            served = true;

            let mut resp = new_response();
            let mut action = Action::Respond;
            if verdict == Validation::Ok {
                // a descriptor of its own, so that a handler never polls a reused one
                let socket = stream.fd().try_clone_to_owned().ok().map(Arc::new);
                req.cancel = Cancel(socket.as_ref().map(Arc::downgrade).unwrap_or_default());
                let handler = shared.handler.clone();
                let mut owned = std::mem::take(&mut req);
                let work = tokio::task::spawn_blocking(move || {
                    let action = process(&mut owned, &mut resp, handler.as_ref());
                    (owned, resp, action)
                });
                let Ok(done) = work.await else {
                    tracing::error!("the request handler failed");
                    return;
                };
                (req, resp, action) = done;
                drop(socket);
            } else {
                refusal(verdict, reader.len(), &mut req, &mut resp);
            }

            match action {
                Action::Respond => {}
                Action::Close => return,
                Action::Raw(code, body) => {
                    let size = body.len();
                    let sent = send(&mut stream, &body, config.idle_timeout).await;
                    let sent = sent.map_or(0, |()| size);
                    self.completed(&req, code, (size, sent, sent), started, Instant::now());
                    let _ = stream.shutdown().await;
                    return;
                }
                Action::Takeover(owner) => {
                    self.completed(&req, 200, (0, 0, 0), started, Instant::now());
                    drop(permit);
                    let client = req.client;
                    owner(Connection { stream, client });
                    return;
                }
                Action::WebSocket(accepted) => {
                    let header = &accepted.response;
                    if send(&mut stream, header, config.idle_timeout)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let bytes = (0, 0, header.len());
                    self.completed(&req, 101, bytes, started, Instant::now());
                    drop(permit);
                    let clients = shared.clients.clone();
                    let stopped = self.stopped.clone();
                    websocket::serve(stream, *accepted, clients, stopped, Default::default()).await;
                    return;
                }
            }

            // C answers a broken WebSocket handshake with the request still in its buffer
            if req.method == Method::WebSocket && resp.code == 400 {
                resp.body = reader.bytes().to_vec();
            }

            let size = resp.body.len();
            let gzip = config.gzip.unwrap_or_default();
            let encoded: Encoded = {
                let headers = config.headers.clone();
                let owned = std::mem::take(&mut req);
                // compression of a large body is not for the async workers
                let work = tokio::task::spawn_blocking(move || {
                    let encoded = encode(&owned, &mut resp, &headers, gzip);
                    (owned, encoded)
                });
                let Ok(done) = work.await else { return };
                req = done.0;
                done.1
            };
            let ready = Instant::now();
            let sent = async {
                send(&mut stream, &encoded.header, config.idle_timeout).await?;
                send(&mut stream, &encoded.body, config.idle_timeout).await
            }
            .await;
            let total = encoded.header.len() + encoded.body.len();
            let (content, wire) = match sent {
                Ok(()) => (encoded.content, total),
                Err(_) => (0, 0),
            };
            let bytes = (size, content, wire);
            self.completed(&req, encoded.code, bytes, started, ready);
            if wire == 0 || !encoded.keep_alive {
                let _ = within(Duration::from_secs(1), stream.shutdown()).await;
                return;
            }
            // nothing is pipelined: bytes beyond the request are dropped with it
            reader.clear();
            req = self.request(&client, acl);
        }
    }

    /// Reports a request: prepared between `started` and `ready`, sent since.
    fn completed(
        &self,
        req: &Request,
        code: u16,
        (size, sent, wire): (usize, usize, usize),
        started: Instant,
        ready: Instant,
    ) {
        let done = Completed {
            code,
            size,
            sent,
            wire,
            prepare: ready - started,
            send: ready.elapsed(),
        };
        report(self.shared.handler.as_ref(), req, &done);
    }
}

/// C logs nothing for a request whose target was never seen.
fn report(handler: &dyn Handler, req: &Request, done: &Completed) {
    if !req.url_as_received.is_empty() {
        handler.completed(req, done);
    }
}

/// `None` when the deadline passes first.
async fn until<F: Future>(deadline: Option<tokio::time::Instant>, work: F) -> Option<F::Output> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, work).await.ok(),
        None => Some(work.await),
    }
}

/// The reply to a request relayed by Netdata Cloud.
#[derive(Debug)]
pub struct CloudReply {
    pub code: u16,
    /// Header block and body; empty when the request was not valid.
    pub data: Vec<u8>,
}

/// What requests from Cloud may reach, `[cloud] scope`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloudScope {
    #[default]
    Full,
    /// Only what tells which nodes there are.
    LicenseManager,
}

impl CloudScope {
    fn acl(self) -> Acl {
        Acl::ACLK
            | match self {
                Self::Full => Acl::ALL_FEATURES,
                Self::LicenseManager => Acl::NODES,
            }
    }
}

/// Runs a raw HTTP request that came over the cloud link and reports it to
/// [`Handler::completed`], as `http_api_v2()` does: the cloud's
/// member identity unless its headers say otherwise, the features of `scope`, one gzip body.
/// Blocking.
pub fn execute_cloud(
    raw: &[u8],
    handler: &dyn Handler,
    headers: &HeaderSettings,
    gzip: Option<Gzip>,
    scope: CloudScope,
) -> CloudReply {
    let mut req = Request {
        client: Client {
            transport: Transport::Cloud,
            ..Client::default()
        },
        port_acl: scope.acl(),
        acl: scope.acl(),
        auth: Auth {
            method: AuthMethod::Cloud,
            role: Role::Member,

            // what C calls the old member: signed in, same space, anonymous and sensitive data
            access: 0x1b,
            ..Auth::default()
        },
        transaction: Uuid::new_v4(),
        ..Request::default()
    };
    let started = Instant::now();
    let mut reader = RequestReader::default();
    reader.push(raw);
    let bearer = |token: &str| handler.bearer(token);
    let rules = ParseRules {
        respect_do_not_track: headers.respect_do_not_track,
        gzip: gzip.is_some(),
        tls_available: false,
        bearer: &bearer,
    };
    let verdict = reader.validate(&mut req, &rules);
    if verdict != Validation::Ok {
        let code = if verdict == Validation::UriTooLong {
            414
        } else {
            400
        };
        // C logs the size of its buffer, which still holds the request
        let done = Completed {
            code,
            size: raw.len(),
            sent: raw.len(),
            wire: 0,
            prepare: Duration::ZERO,
            send: Duration::ZERO,
        };
        report(handler, &req, &done);
        return CloudReply {
            code,
            data: Vec::new(),
        };
    }
    let mut resp = new_response();
    handler.handle_cloud(&req, &mut resp);
    let size = resp.body.len();
    let encoded = encode(&req, &mut resp, headers, gzip.unwrap_or_default());
    let mut data = encoded.header;
    data.extend_from_slice(&encoded.body);
    let done = Completed {
        code: encoded.code,
        size,
        sent: encoded.content,
        wire: data.len(),
        prepare: started.elapsed(),
        // the caller sends it
        send: Duration::ZERO,
    };
    report(handler, &req, &done);
    CloudReply {
        code: encoded.code,
        data,
    }
}
