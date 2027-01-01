//! Accepting, TLS detection, the request cycle, keep-alive and the handoffs. Follows
//! `static-threaded.c` and `web_client_process_request_from_web_server()`.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::acl::{AccessLists, Acl, Auth, AuthMethod, Role};
use crate::conn::{Connection, Stream};
use crate::handler::{Completed, Handler, Lane, StreamReply, ensure_authorization};
use crate::listen::{DEFAULT_PORT, ListenSocket, Listener};
use crate::memory::{Memory, Room, Share};
use crate::request::{
    Client, Link, MAX_REQUEST_SIZE, Method, ParseRules, Request, RequestReader, Transport,
    Validation,
};
use crate::response::{Encoded, Gzip, HTTPS_UPGRADE, HeaderSettings, Later, Response, encode};
use crate::system::UnixListener;
use crate::tls::TlsConfig;
use crate::websocket::{self, Callbacks, Clients};
use crate::workers::{Key, NotRun, Workers};

const READ_SIZE: usize = 16 * 1024;
/// Threads for light requests, and for looking up the names of clients.
const LIGHT_THREADS: usize = 4;
const NAME_THREADS: usize = 8;
/// A body up to this size is compressed on an async thread, when no other is at hand.
const SMALL_BODY: usize = 64 * 1024;
/// How often a client that waits for a [`Later`] is looked at.
const LOOK: Duration = Duration::from_millis(100);
/// How often a lasting failure to accept is said again.
const SAY_AGAIN: Duration = Duration::from_secs(60);
/// Bytes that the kernel takes of an answer beyond what is on its way. With more, a slow client would seem to take
/// nothing for long, and the memory of one that never reads would not be counted.
#[cfg(any(target_os = "linux", target_os = "android"))]
const UNSENT: u32 = 64 * 1024;
/// How long the end of the server waits, for the answers that are on their way and for the handlers. Less than the 3 s
/// that the daemon gives to this step of its shutdown.
const STOP: Duration = Duration::from_millis(2500);

/// How many sockets clients may have when nobody set it: a quarter of the files that the process may have open.
pub fn default_max_sockets() -> usize {
    let files = nd_sys::open_files_limits().map_or(1024, |(soft, _)| soft);
    usize::try_from(files / 4).unwrap_or(usize::MAX)
}

/// The `[web]` section.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind_to: String,
    pub default_port: u16,
    pub backlog: i32,
    /// Who the process will run as, when it is root now.
    pub user: Option<u32>,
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
            user: None,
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

/// What requests may use of the machine. None of it is an option of netdata.conf, except where noted.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Threads of heavy requests that one client may have: `[web] web server threads`. There are twice as many, and of
    /// `n` busy clients each gets an equal part, with as much left for the next one.
    pub threads: usize,
    /// Of each of the threads.
    pub stack_size: usize,
    /// How long a request waits for a thread before it is refused with 503.
    pub queue_wait: Duration,
    /// Bytes of all requests, and of all answers that are made or sent. One at a time may go beyond.
    pub answer_memory: usize,
}

impl Default for Limits {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        let memory = (nd_sys::physical_memory() / 16).clamp(64 * MIB, 512 * MIB);
        Self {
            // as C, for an agent that is no parent
            threads: cpus.clamp(6, 256),
            stack_size: 2 * 1024 * 1024,
            queue_wait: Duration::from_secs(30),
            answer_memory: memory as usize,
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
    limits: Limits,
    load: Load,
    light: Workers,
    names: Workers,
}

impl Shared {
    fn workers(&self, lane: Lane) -> &Workers {
        match lane {
            Lane::Light => &self.light,
            Lane::Heavy => &self.load.heavy,
        }
    }
}

/// How busy a server is, to be asked at any time.
#[derive(Clone)]
pub struct Load {
    memory: Arc<Memory>,
    heavy: Arc<Workers>,
    refused: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadFigures {
    /// Heavy requests that wait for a thread, and that run.
    pub waiting: usize,
    pub running: usize,
    /// Bytes of the requests, and of the answers that are made or sent.
    pub answer_bytes: usize,
    /// Requests refused since the start because the server was busy.
    pub refused: u64,
}

impl Load {
    fn new(limits: &Limits) -> Self {
        let threads = limits.threads.max(1).saturating_mul(2);
        Self {
            memory: Memory::new(limits.answer_memory),
            heavy: Arc::new(Workers::new("WEB", threads, limits.stack_size)),
            refused: Arc::default(),
        }
    }

    pub fn figures(&self) -> LoadFigures {
        let (waiting, running) = self.heavy.load();
        LoadFigures {
            waiting,
            running,
            answer_bytes: self.memory.used(),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }

    fn refuse(&self) -> Response {
        self.refused.fetch_add(1, Ordering::Relaxed);
        Response::busy()
    }
}

/// The web server: open sockets and what serves them.
pub struct Server {
    config: Config,
    handler: Arc<dyn Handler>,
    tls: Option<tokio_rustls::TlsAcceptor>,
    clients: Clients,
    limits: Limits,
    load: Load,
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
        let listeners = crate::listen::open(&config.bind_to, port, config.backlog, config.user);
        if listeners.is_empty() {
            return Err(ServerError::NoListener(config.bind_to));
        }
        let limits = Limits::default();
        Ok(Self {
            config,
            handler,
            tls,
            clients: Clients::default(),
            limits,
            load: Load::new(&limits),
            listeners,
        })
    }

    /// Replaces the default limits.
    pub fn with_limits(self, limits: Limits) -> Self {
        Self {
            limits,
            load: Load::new(&limits),
            ..self
        }
    }

    /// For charts. To be taken after [`Server::with_limits`].
    pub fn load(&self) -> Load {
        self.load.clone()
    }

    pub fn listeners(&self) -> &[Listener] {
        &self.listeners
    }

    /// Serves until `stop` completes, then closes the WebSockets and every connection. Every handler learns of it from
    /// [`Request::cancelled`]. Returns how many of them did not end in time and still run: 0, unless one does not ask.
    pub async fn run(self, stop: impl Future<Output = ()> + Send) -> usize {
        let limits = self.limits;
        let light = |name, threads| Workers::new(name, threads, limits.stack_size);
        let shared = Arc::new(Shared {
            config: self.config,
            handler: self.handler,
            tls: self.tls,
            clients: self.clients,
            connections: AtomicU64::new(0),
            limits,
            load: self.load,
            light: light("WEBLIGHT", LIGHT_THREADS),
            names: light("WEBNAMES", NAME_THREADS),
        });
        let max = match shared.config.max_sockets {
            0 => default_max_sockets(),
            n => n,
        };
        let permits = max
            .saturating_sub(self.listeners.len())
            .clamp(1, Semaphore::MAX_PERMITS);
        let permits = Arc::new(Semaphore::new(permits));
        let (stopping, stopped) = watch::channel(false);
        let connections = Arc::new(Mutex::new(JoinSet::new()));

        let mut accepting = JoinSet::new();
        let mut udp = Vec::new();
        for listener in self.listeners {
            let acceptor = Acceptor {
                shared: shared.clone(),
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
        let end = tokio::time::Instant::now() + STOP;
        // the handlers get some of the time for themselves
        let drain = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout_at(end - STOP / 5, drain)
            .await
            .is_err()
        {
            connections.shutdown().await;
        }
        let running = || shared.load.heavy.load().1 + shared.light.load().1;
        while running() > 0 && tokio::time::Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let left = running();
        if left > 0 {
            tracing::error!(
                "{left} handlers of web requests still run after the web server stopped"
            );
        }
        left
    }
}

struct Acceptor {
    shared: Arc<Shared>,
    port_acl: Acl,
    permits: Arc<Semaphore>,
    stopped: watch::Receiver<bool>,
    connections: Arc<Mutex<JoinSet<()>>>,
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
            buf: vec![0; READ_SIZE],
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

    async fn tcp(self, listener: TcpListener) {
        let mut failures = Failures::default();
        while let Some(permit) = self.permit().await {
            let (stream, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    failures.wait(e).await;
                    continue;
                }
            };
            let _ = stream.set_nodelay(true);
            let socket = socket2::SockRef::from(&stream);
            let _ = socket.set_keepalive(true);
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let _ = socket.set_tcp_notsent_lowat(UNSENT);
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
        let mut failures = Failures::default();
        while let Some(permit) = self.permit().await {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(e) => {
                    failures.wait(e).await;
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

/// The failures of one listener to accept.
#[derive(Default)]
struct Failures {
    said: Option<Instant>,
    unsaid: u64,
}

impl Failures {
    /// The failures that were not said, when this one is to be said.
    fn say(&mut self, now: Instant) -> Option<u64> {
        if self
            .said
            .is_some_and(|at| now.duration_since(at) < SAY_AGAIN)
        {
            self.unsaid += 1;
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.unsaid))
    }

    async fn wait(&mut self, e: std::io::Error) {
        match self.say(Instant::now()) {
            Some(0) => tracing::error!("accept failed: {e}"),
            Some(unsaid) => tracing::error!("accept failed: {e} ({unsaid} more times since)"),
            None => {}
        }
        // out of descriptors: do not spin
        tokio::time::sleep(Duration::from_millis(100)).await;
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
        Validation::LengthRequired => {
            resp.text(411, "The request has a body without a Content-Length.\r\n");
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

/// The key that a client shares threads and memory by. Whoever has an IPv6 address has a /64 of them.
fn key(address: IpAddr) -> Key {
    match address.to_canonical() {
        IpAddr::V6(ip) => {
            let network = ip.segments();
            Key::from(format!("{:x?}", network.get(..4).unwrap_or_default()))
        }
        ip => Key::from(ip.to_string()),
    }
}

fn connection_key(client: &Client) -> Key {
    let peer = client.peer.as_ref().map(SocketAddr::ip);
    peer.map_or_else(|| Key::from(client.ip.as_str()), key)
}

/// The user behind a proxy of this machine, which says for whom it asks. Only for the fair share: anybody here can
/// write such a header.
fn user_key(req: &Request) -> Option<Key> {
    let peer = req.client.peer.as_ref().map(SocketAddr::ip);
    let local = peer.is_none_or(|ip| ip.to_canonical().is_loopback());
    req.nearest.filter(|_| local).map(key)
}

/// Makes the bytes of an answer. It is not refused any more: the request may have changed something.
fn finish(req: &Request, resp: &mut Response, share: &Share, shared: &Shared) -> Encoded {
    let config = &shared.config;
    share.charge(resp.body.len());
    let gzip = config.gzip.unwrap_or_default();
    let encoded = encode(req, resp, &config.headers, gzip, &|| req.link.gone())
        .or_else(|| encode(req, &mut left(), &config.headers, gzip, &|| false))
        .unwrap_or_default();
    share.charge(encoded.header.len() + encoded.body.len());
    encoded
}

/// The answer to a client that is not there any more, for the access log.
fn left() -> Response {
    let mut resp = new_response();
    resp.text(499, "The client left.");
    resp
}

/// The answer of a handler that panicked.
fn failed() -> Response {
    let mut resp = new_response();
    resp.text(500, "The request failed.");
    resp
}

/// The answer to a request that waited for somebody else when the server stopped. Not a refusal that invites to try
/// again: nobody knows what was done.
fn interrupted() -> Response {
    let mut resp = new_response();
    resp.text(
        503,
        "The agent is stopping. What was asked for may have been done.",
    );
    resp
}

/// What became of a request.
struct Done {
    req: Request,
    resp: Response,
    action: Action,
    /// Made with the answer, on the same thread. Not there when the answer is not either.
    encoded: Option<Encoded>,
}

fn new_response() -> Response {
    Response {
        code: 200,
        ..Response::default()
    }
}

/// A request as it was received.
struct Received {
    /// `None` when there was no memory for it.
    verdict: Option<Validation>,
    bytes: usize,
    at: Instant,
}

struct Session {
    shared: Arc<Shared>,
    stopped: watch::Receiver<bool>,
    port_acl: Acl,
    /// What was just read.
    buf: Vec<u8>,
}

/// Writes everything, giving up when nothing moves for `idle`. `share` is told how much the client took.
async fn send(
    stream: &mut Stream,
    mut bytes: &[u8],
    idle: Duration,
    share: &Share,
) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let n = within(idle, stream.write(bytes)).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        share.progress(n);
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

/// Tells the handler of a client, whatever ends the connection.
struct Connected(Arc<dyn Handler>);

impl Connected {
    fn new(handler: Arc<dyn Handler>) -> Self {
        handler.connected();
        Self(handler)
    }
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.0.disconnected();
    }
}

impl Session {
    /// Applies the access lists. Names are looked up apart from everything else, as that may take long.
    async fn admit(&self, mut client: Client) -> Option<(Client, Acl)> {
        let shared = self.shared.clone();
        let port_acl = self.port_acl;
        let slow = shared.config.access.need_name(&client.ip);
        let key = connection_key(&client);
        let judge = move || {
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
        };
        if !slow {
            return judge();
        }
        let wait = self.shared.limits.queue_wait;
        let judged = self.shared.names.run(&key, Some(wait), || false, judge);
        judged.await.ok().flatten()
    }

    async fn run(mut self, stream: Stream, client: Client, permit: OwnedSemaphorePermit) {
        let mut stopped = self.stopped.clone();
        let started = tokio::time::Instant::now();
        let first = self.shared.config.first_request_timeout;
        let deadline = (!first.is_zero()).then(|| started + first);

        let admitted = tokio::select! {
            a = until(deadline, self.admit(client)) => a.flatten(),
            () = websocket::stopped(&mut stopped) => return,
        };
        let Some((mut client, acl)) = admitted else {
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
        let _here = Connected::new(self.shared.handler.clone());
        self.serve(stream, client, acl, deadline, permit).await;
        tracing::debug!("disconnected: {id}");
    }

    /// Runs the handler. `None` when it failed.
    async fn handle(&self, req: Request, key: &Key, share: &Arc<Share>) -> Option<Done> {
        let lane = match req.method {
            Method::Get | Method::Post | Method::Put | Method::Delete
                if !(req.upgrade.connection_upgrade && req.upgrade.websocket) =>
            {
                self.shared.handler.lane(&req)
            }
            _ => Lane::Light,
        };
        let link = req.link.clone();
        let stopping = link.clone();
        // the request comes back when it has to be refused
        let shelf = Arc::new(Mutex::new(Some(req)));
        let take = |shelf: &Mutex<Option<Request>>| {
            let mut shelf = shelf.lock().unwrap_or_else(|e| e.into_inner());
            shelf.take()
        };
        let (shared, inside, share) = (self.shared.clone(), shelf.clone(), share.clone());
        let work = move || {
            if stopping.stopping() {
                return None;
            }
            let mut req = take(&inside)?;
            let mut resp = new_response();
            let served = AssertUnwindSafe(|| process(&mut req, &mut resp, shared.handler.as_ref()));
            let action = match catch_unwind(served) {
                Ok(action) => action,
                Err(_) => {
                    tracing::error!("the handler of a request panicked");
                    resp = failed();
                    Action::Respond
                }
            };
            // the handler gave up when it was told so
            if matches!(action, Action::Respond) && share.refused() {
                resp = shared.load.refuse();
            }
            // whoever needs it for longer has it
            req.body = Vec::new();
            // the server has more to say to a handshake that failed
            let complete = matches!(action, Action::Respond)
                && resp.later.is_none()
                && req.method != Method::WebSocket;
            let encoded = complete.then(|| finish(&req, &mut resp, &share, &shared));
            Some(Done {
                req,
                resp,
                action,
                encoded,
            })
        };
        let wait = Some(self.shared.limits.queue_wait);
        let workers = self.shared.workers(lane);
        let out = || link.stopping() || link.gone();
        let resp = match workers.run(key, wait, out, work).await {
            Ok(Some(done)) => return Some(done),
            Err(NotRun::Failed) => return None,
            // it waited when the server stopped, and nothing was done
            _ if link.stopping() => self.shared.load.refuse(),
            Ok(None) => return None,
            Err(NotRun::Busy) => self.shared.load.refuse(),
            Err(NotRun::Gone) => left(),
        };
        Some(Done {
            req: take(&shelf)?,
            resp,
            action: Action::Respond,
            encoded: None,
        })
    }

    /// Waits for an answer without a thread, as long as the client does.
    async fn wait(&self, mut later: Later, req: &Request, share: &Share) -> Response {
        if req.link.stopping() || !share.reserve() {
            return self.shared.load.refuse();
        }
        let answer = std::future::poll_fn(|context| {
            let poll = AssertUnwindSafe(|| Pin::new(&mut later).poll(context));
            catch_unwind(poll).unwrap_or_else(|_| {
                tracing::error!("an answer that was waited for panicked");
                std::task::Poll::Ready(failed())
            })
        });
        tokio::pin!(answer);
        let mut look = tokio::time::interval(LOOK);
        let mut stopped = self.stopped.clone();
        loop {
            tokio::select! {
                biased;
                resp = &mut answer => {
                    share.charge(resp.body.len());
                    return resp;
                }
                () = websocket::stopped(&mut stopped) => return interrupted(),
                _ = look.tick() => if req.link.gone() {
                    return left();
                },
            }
        }
    }

    /// Encodes an answer that the thread of the handler did not. Never refused: the work is done. `None` when the
    /// client left.
    async fn encode(
        &self,
        req: &Request,
        mut resp: Response,
        key: &Key,
        share: &Arc<Share>,
    ) -> Option<Encoded> {
        let (shared, share, owned) = (self.shared.clone(), share.clone(), req.clone());
        let size = resp.body.len();
        let mut work = move || finish(&owned, &mut resp, &share, &shared);
        if size <= SMALL_BODY {
            return Some(work());
        }
        let heavy = &self.shared.load.heavy;
        heavy.run(key, None, || req.link.gone(), work).await.ok()
    }

    /// Sends an answer, and gives up when the client takes nothing for the idle timeout, or is slow and others need the
    /// memory.
    async fn send(&self, stream: &mut Stream, encoded: &Encoded, share: &Share) -> bool {
        let idle = self.shared.config.idle_timeout;
        share.progress(0);
        let whole = async {
            send(stream, &encoded.header, idle, share).await?;
            send(stream, &encoded.body, idle, share).await
        };
        tokio::select! {
            sent = whole => sent.is_ok(),
            () = share.evicted() => false,
        }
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

    /// Reads until a request is complete or wrong. `None` when the connection is to be closed. `deadline` is that of the
    /// whole request; without one it counts from the first byte.
    async fn receive(
        &mut self,
        stream: &mut Stream,
        reader: &mut RequestReader,
        req: &mut Request,
        mut deadline: Option<tokio::time::Instant>,
        served: bool,
        share: &Share,
    ) -> Option<Received> {
        let shared = self.shared.clone();
        let config = &shared.config;
        loop {
            // as in C, the idle timeout counts as soon as anything has arrived
            let received = served || !reader.is_empty() || matches!(stream, Stream::Tls(_));
            let idle = (received && !config.idle_timeout.is_zero())
                .then(|| tokio::time::Instant::now() + config.idle_timeout);
            let read = tokio::select! {
                r = until(idle.into_iter().chain(deadline).min(), stream.read(&mut self.buf)) => r,
                () = websocket::stopped(&mut self.stopped) => return None,
                () = share.evicted() => return Some(Received {
                    verdict: None,
                    bytes: reader.len(),
                    at: Instant::now(),
                }),
            };
            let Some(Ok(n @ 1..)) = read else { return None };
            reader.push(&self.buf[..n]);
            share.progress(n);
            let all = config.first_request_timeout;
            if deadline.is_none() && !all.is_zero() {
                deadline = Some(tokio::time::Instant::now() + all);
            }

            let (at, bytes) = (Instant::now(), reader.len());
            let verdict = share.hold(bytes).then(|| {
                let bearer = |token: &str| shared.handler.bearer(token);
                let rules = ParseRules {
                    respect_do_not_track: config.headers.respect_do_not_track,
                    gzip: config.gzip.is_some(),
                    tls_available: shared.tls.is_some(),
                    bearer: &bearer,
                };
                reader.validate(req, &rules)
            });
            if verdict == Some(Validation::Incomplete) && bytes <= MAX_REQUEST_SIZE {
                if reader.asks_to_continue() {
                    const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
                    send(stream, CONTINUE, config.idle_timeout, share)
                        .await
                        .ok()?;
                }
                continue;
            }
            let verdict = verdict.filter(|_| share.complete());
            return Some(Received { verdict, bytes, at });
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
        let mut deadline = first_deadline;
        let mut served = false;
        let connection_key = connection_key(&client);

        loop {
            let mut key = connection_key.clone();
            let share = shared.load.memory.share(&key);
            let mut req = self.request(&client, acl);
            let received = self
                .receive(
                    &mut stream,
                    &mut reader,
                    &mut req,
                    deadline.take(),
                    served,
                    &share,
                )
                .await;
            let Some(Received {
                verdict,
                bytes: received,
                at: started,
            }) = received
            else {
                return;
            };
            served = true;
            // The answer says that the connection ends, so the client asks again for what came behind the request. C
            // drops it and lets the client wait.
            req.keep_alive &= verdict.is_some() && !reader.surplus();

            let mut resp = new_response();
            let mut action = Action::Respond;
            let mut encoded = None;
            // a descriptor of its own, so that a handler never polls a reused one
            let mut socket = None;
            if verdict == Some(Validation::Ok) {
                if let Some(user) = user_key(&req) {
                    share.belongs_to(&user);
                    key = user;
                }
                socket = stream.socket().try_clone_to_owned().ok().map(Arc::new);
                req.link = Link {
                    socket: socket.as_ref().map(Arc::downgrade),
                    room: Room(Arc::downgrade(&share)),
                    stopping: Some(self.stopped.clone()),
                    received: Some(started),
                };
                let Some(done) = self.handle(req, &key, &share).await else {
                    tracing::error!("the answer to a request could not be made");
                    return;
                };
                (req, resp, action, encoded) = (done.req, done.resp, done.action, done.encoded);
                if let Some(later) = resp.later.take() {
                    resp = self.wait(later, &req, &share).await;
                }
            } else if let Some(verdict) = verdict {
                refusal(verdict, received, &mut req, &mut resp);
            } else {
                resp = shared.load.refuse();
            }

            match action {
                Action::Respond => {}
                Action::Close => return,
                Action::Raw(code, body) => {
                    let size = body.len();
                    let sent = send(&mut stream, &body, config.idle_timeout, &share).await;
                    let sent = sent.map_or(0, |()| size);
                    self.completed(
                        &req,
                        code,
                        received,
                        (size, sent, sent),
                        started,
                        Instant::now(),
                    );
                    let _ = stream.shutdown().await;
                    return;
                }
                Action::Takeover(owner) => {
                    self.completed(&req, 200, received, (0, 0, 0), started, Instant::now());
                    drop(permit);
                    owner(Connection { stream });
                    return;
                }
                Action::WebSocket(accepted) => {
                    let header = &accepted.response;
                    if send(&mut stream, header, config.idle_timeout, &share)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let bytes = (0, 0, header.len());
                    self.completed(&req, 101, received, bytes, started, Instant::now());
                    let clients = shared.clients.clone();
                    let stopped = self.stopped.clone();
                    let callbacks = Callbacks::Workers(shared.load.heavy.clone(), key);
                    let timers = Default::default();
                    // it keeps its place among the connections, and its share of the memory
                    websocket::serve(
                        stream, *accepted, clients, stopped, timers, callbacks, share,
                    )
                    .await;
                    return;
                }
            }

            // C answers a broken WebSocket handshake with the request still in its buffer
            if req.method == Method::WebSocket && resp.code == 400 {
                resp.body = reader.bytes().to_vec();
            }

            let encoded = match encoded {
                Some(encoded) => encoded,
                None => match self.encode(&req, resp, &key, &share).await {
                    Some(encoded) => encoded,
                    None => {
                        self.completed(&req, 499, received, (0, 0, 0), started, Instant::now());
                        return;
                    }
                },
            };
            drop(socket);
            let ready = Instant::now();
            let sent = self.send(&mut stream, &encoded, &share).await;
            let (content, wire) = if sent {
                (encoded.content, encoded.header.len() + encoded.body.len())
            } else {
                (0, 0)
            };
            let bytes = (encoded.plain, content, wire);
            self.completed(&req, encoded.code, received, bytes, started, ready);
            if wire == 0 || !encoded.keep_alive {
                let _ = within(Duration::from_secs(1), stream.shutdown()).await;
                if verdict != Some(Validation::Ok) {
                    // a client that still sends would lose the answer to a reset
                    let rest = async {
                        let mut buf = [0; 1024];
                        while stream.read(&mut buf).await? > 0 {}
                        Ok(())
                    };
                    let _ = within(Duration::from_secs(1), rest).await;
                }
                return;
            }
            reader.clear();
        }
    }

    /// Reports a request: prepared between `started` and `ready`, sent since.
    fn completed(
        &self,
        req: &Request,
        code: u16,
        received: usize,
        (size, sent, wire): (usize, usize, usize),
        started: Instant,
        ready: Instant,
    ) {
        let done = Completed {
            code,
            size,
            sent,
            received,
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
            received: raw.len(),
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
    let gzip = gzip.unwrap_or_default();
    let encoded = encode(&req, &mut resp, headers, gzip, &|| false).unwrap_or_default();
    let mut data = encoded.header;
    data.extend_from_slice(&encoded.body);
    let done = Completed {
        code: encoded.code,
        size: encoded.plain,
        sent: encoded.content,
        received: raw.len(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ipv6_client_is_its_network() {
        let of = |peer: &str| {
            let peer: SocketAddr = peer.parse().unwrap();
            key(peer.ip())
        };
        assert_eq!(of("[2001:db8:1:2::3]:1"), of("[2001:db8:1:2:ffff::9]:2"));
        assert_ne!(of("[2001:db8:1:2::3]:1"), of("[2001:db8:1:3::3]:1"));
        assert_ne!(of("192.0.2.1:1"), of("192.0.2.2:1"));
        assert_eq!(of("192.0.2.1:1"), of("[::ffff:192.0.2.1]:1"));
    }

    #[test]
    fn behind_a_local_proxy_everybody_is_somebody() {
        let of = |peer: &str, nearest: Option<&str>| {
            user_key(&Request {
                client: Client {
                    peer: Some(peer.parse().unwrap()),
                    ..Client::default()
                },
                nearest: nearest.map(|ip| ip.parse().unwrap()),
                ..Request::default()
            })
        };
        for proxy in ["127.0.0.1:1", "[::1]:1", "[::ffff:127.0.0.1]:1"] {
            assert_eq!(of(proxy, Some("192.0.2.1")), Some(Key::from("192.0.2.1")));
            assert_eq!(of(proxy, None), None);
        }
        // others could write what they like
        assert_eq!(of("192.0.2.9:1", Some("192.0.2.1")), None);
    }

    #[test]
    fn a_lasting_failure_to_accept_is_said_once_and_then_rarely() {
        let start = Instant::now();
        let mut failures = Failures::default();
        let said: Vec<_> = (0..1201)
            .filter_map(|tenths| failures.say(start + Duration::from_millis(100 * tenths)))
            .collect();
        assert_eq!(said, [0, 599, 599]);
    }
}
