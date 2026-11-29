//! The engine's side of the local channel to the Netdata Agent.
//!
//! The agent listens on a UNIX stream socket at
//! `$NETDATA_RUN_DIR/engine/channel.sock`. An engine connects, checks that the
//! agent runs as the same user, and sends `Hello`; the agent answers `Welcome`
//! (the engine is attached) or `Refused`. [`Channel::spawn`] runs this in a
//! task that attaches again after every loss, and reports what happens as
//! [`Event`]s. An engine attached with `accepts_links` receives the link
//! connections the agent hands over, as [`Event::Connection`]. The agent also
//! tells every engine the parents of its own host ([`Event::Parents`]) and the
//! hosts it receives by streaming with the next hop toward each
//! ([`Event::Nodes`]: the whole set after attaching, then changes), and checks
//! stream API keys for it ([`Channel::validate_stream_key`]). The crate keeps
//! no state of its own: after every [`Event::Attached`] the parents and the
//! set of hosts start again, so forget what was known. The schema is
//! `src/engine-channel/proto/channel.proto` in the agent's tree;
//! `src/generated/` holds the code generated from it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::AsyncWriteExt;

mod frame;

#[cfg(test)]
mod tests;

/// Messages of the channel, generated from the agent's schema.
pub mod pb {
    include!("generated/netdata.engine.channel.v1.rs");
}

/// The channel version this crate speaks.
pub const VERSION: u32 = 1;

const EVENT_QUEUE: usize = 64;
const RETRY_MIN: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(5);
const REQUEST_QUEUE: usize = 64;

/// How long [`Channel::validate_stream_key`] waits for the agent's answer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the agent's socket is and what the engine says in its `Hello`.
#[derive(Debug, Clone)]
pub struct Config {
    pub socket: PathBuf,
    /// A short name for the agent's logs.
    pub name: String,
    /// True when the engine wants the link connections the agent hands over.
    pub accepts_links: bool,
}

impl Config {
    /// The socket of the agent that started this process: $NETDATA_RUN_DIR/engine/channel.sock.
    pub fn from_env(name: impl Into<String>, accepts_links: bool) -> Option<Config> {
        let run_dir = std::env::var_os("NETDATA_RUN_DIR")?;
        if run_dir.is_empty() {
            return None;
        }

        Some(Config {
            socket: PathBuf::from(run_dir).join("engine").join("channel.sock"),
            name: name.into(),
            accepts_links,
        })
    }
}

/// Who the agent is, as it says in its `Welcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub machine_guid: String,
    pub hostname: String,
    pub agent_version: String,
    /// The agent's own certificate and key files, as configured, for
    /// accepting encrypted links. The files may not exist: each
    /// [`PassedConnection`] says whether TLS is available on it.
    pub link_certificate: Option<LinkCertificate>,
}

/// The files of the agent's TLS server certificate and its private key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCertificate {
    pub certificate: PathBuf,
    pub key: PathBuf,
}

/// A stream API key. A secret: `Debug` and `Display` do not print it.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> ApiKey {
        ApiKey(key.into())
    }

    /// The key itself. Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

impl std::fmt::Display for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Whether a parent said, in its `stream_info`, that it can hand over links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Links {
    /// Never asked, or the last question failed.
    Unknown,
    Yes,
    No,
}

impl From<i32> for Links {
    fn from(value: i32) -> Self {
        match pb::parent::Links::try_from(value) {
            Ok(pb::parent::Links::Yes) => Links::Yes,
            Ok(pb::parent::Links::No) => Links::No,
            _ => Links::Unknown,
        }
    }
}

/// One configured parent of the agent's own host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parent {
    /// As configured, without the ":SSL" suffix.
    pub destination: String,
    /// The stream to it uses TLS.
    pub tls: bool,
    /// The agent is streaming its own host to it now.
    pub connected: bool,
    /// Numeric address and port of that stream connection, while connected.
    pub address: Option<String>,
    pub links: Links,
    /// Machine GUID of the parent's agent, when its `stream_info` gave one.
    pub machine_guid: Option<String>,
}

/// The parents of the agent's own host, and how streaming verifies them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parents {
    /// The stream API key of this node; `None` when streaming has none.
    pub api_key: Option<ApiKey>,
    pub parents: Vec<Parent>,
    /// Verify a parent's certificate.
    pub verify_certificate: bool,
    /// Check the parent's name in its certificate.
    pub verify_server_name: bool,
    /// Trusted certificates beside the system store.
    pub ca_file: Option<PathBuf>,
    pub ca_path: Option<PathBuf>,
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

impl From<pb::Parents> for Parents {
    fn from(msg: pb::Parents) -> Self {
        let mut parents = Vec::with_capacity(msg.parents.len());
        for parent in msg.parents {
            parents.push(Parent {
                destination: parent.destination,
                tls: parent.tls,
                connected: parent.connected,
                address: non_empty(parent.address),
                links: Links::from(parent.links),
                machine_guid: non_empty(parent.machine_guid),
            });
        }

        Parents {
            api_key: non_empty(msg.api_key).map(ApiKey),
            parents,
            verify_certificate: msg.verify_certificate,
            verify_server_name: msg.verify_server_name,
            ca_file: non_empty(msg.ca_file).map(PathBuf::from),
            ca_path: non_empty(msg.ca_path).map(PathBuf::from),
        }
    }
}

/// What is known now about one host the agent receives by streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeState {
    /// The agent receives the host.
    Present {
        /// The machine GUID of the agent that sends the host's stream to
        /// this agent: the next hop toward the host. The host's own for a
        /// direct child. `None` when the sender did not say.
        via: Option<String>,
        /// 1 for a direct child's own host; more for a host that came
        /// through other agents.
        hops: u32,
    },
    /// The agent no longer receives the host; forget it.
    Gone,
}

/// One host of a [`Nodes`] event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeChange {
    /// The machine GUID of the host.
    pub machine_guid: String,
    pub state: NodeState,
}

/// One `Nodes` frame: part of the whole set of hosts the agent receives,
/// sent after attaching, or changes to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nodes {
    pub changes: Vec<NodeChange>,
    /// This frame ends the whole set; every `Nodes` after it carries changes.
    pub complete: bool,
}

impl From<pb::Nodes> for Nodes {
    fn from(msg: pb::Nodes) -> Self {
        let mut changes = Vec::with_capacity(msg.nodes.len());
        for node in msg.nodes {
            let state = if node.present {
                NodeState::Present {
                    via: non_empty(node.via),
                    hops: node.hops,
                }
            } else {
                NodeState::Gone
            };

            changes.push(NodeChange {
                machine_guid: node.machine_guid,
                state,
            });
        }

        Nodes {
            changes,
            complete: msg.complete,
        }
    }
}

/// The agent's answer to [`Channel::validate_stream_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyVerdict {
    Accepted,
    /// The reason is for the engine's log only; never send it to the dialler.
    Refused {
        reason: String,
    },
}

/// Why a request to the agent has no answer.
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    /// The channel is not attached to the agent.
    #[error("not attached to the agent")]
    Detached,

    /// The connection to the agent ended before the answer.
    #[error("the connection to the agent ended before the answer")]
    Lost,

    /// No answer arrived in time.
    #[error("no answer from the agent within {0:?}")]
    Timeout(Duration),

    /// The agent does not know this request.
    #[error("the agent does not support this request")]
    Unsupported,
}

/// Why the agent refused a `Hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedReason {
    /// No version in the engine's range is spoken by the agent.
    Version,
    /// Another attached engine already has the link connections.
    LinksTaken,
    /// The agent serves no more engines.
    TooManyEngines,
    /// A reason this crate does not know, with its wire value.
    Other(i32),
}

impl From<i32> for RefusedReason {
    fn from(value: i32) -> Self {
        match pb::refused::Reason::try_from(value) {
            Ok(pb::refused::Reason::Version) => RefusedReason::Version,
            Ok(pb::refused::Reason::LinksTaken) => RefusedReason::LinksTaken,
            Ok(pb::refused::Reason::TooManyEngines) => RefusedReason::TooManyEngines,
            _ => RefusedReason::Other(value),
        }
    }
}

/// Why the channel is not attached. Every one of them is followed by a retry.
#[derive(Debug, thiserror::Error)]
pub enum DetachReason {
    /// There is no socket at the configured path, or nobody listens on it.
    #[error("the agent's socket was not found")]
    NotFound,

    /// The agent answered the hello with `Refused`.
    #[error(
        "the agent refused the engine ({reason:?}; it speaks versions {version_min}..={version_max})"
    )]
    Refused {
        reason: RefusedReason,
        version_min: u32,
        version_max: u32,
    },

    /// The process on the other end runs as another user.
    #[error("the peer runs as uid {peer_uid}, not as this engine's uid {own_uid}")]
    PeerNotOurs { peer_uid: u32, own_uid: u32 },

    /// The agent sent something this side of the channel does not accept.
    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// A TCP connection the agent handed over. Every byte the client sent is
/// still unread, the opening included.
#[derive(Debug)]
pub struct PassedConnection {
    pub stream: tokio::net::TcpStream,
    /// The client's address as the agent formats it.
    pub client_ip: String,
    pub client_port: String,
    /// The agent has a TLS server certificate and the port allows TLS.
    pub tls_available: bool,
    /// The port forces TLS: accept nothing but a TLS handshake after the opening.
    pub tls_required: bool,
}

/// What happens on the channel.
#[derive(Debug)]
pub enum Event {
    /// The agent answered the hello. Everything known from an earlier
    /// attachment is stale: the parents and the whole set of hosts follow.
    Attached(Identity),
    /// The agent handed over a link connection.
    Connection(PassedConnection),
    /// The parents of the agent's own host: sent right after attaching, and
    /// again whenever they change.
    Parents(Parents),
    /// Hosts the agent receives by streaming: after attaching, the whole set
    /// in one or more events, the last with `complete`; then changes.
    Nodes(Nodes),
    /// The connection to the agent ended. The channel keeps trying to attach again.
    Detached(DetachReason),
}

struct Request {
    api_key: ApiKey,
    machine_guid: String,
    client_ip: String,
    reply: tokio::sync::oneshot::Sender<Result<KeyVerdict, RequestError>>,
}

struct Shared {
    identity: Mutex<Option<Identity>>,
    /// The way to the attached session; `None` while detached.
    requests: Mutex<Option<tokio::sync::mpsc::Sender<Request>>>,
}

/// Dropped with the last [`Channel`] clone, which tells the task.
struct Handle {
    _alive: tokio::sync::watch::Sender<()>,
}

/// A handle to the task that owns the connection to the agent.
#[derive(Clone)]
pub struct Channel {
    shared: Arc<Shared>,
    _handle: Arc<Handle>,
}

impl Channel {
    /// Starts the I/O task. It attaches, and attaches again after every loss, until every handle and
    /// the receiver are dropped. Must be called inside a tokio runtime.
    pub fn spawn(config: Config) -> (Channel, tokio::sync::mpsc::Receiver<Event>) {
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(EVENT_QUEUE);
        let (alive_tx, alive_rx) = tokio::sync::watch::channel(());

        let shared = Arc::new(Shared {
            identity: Mutex::new(None),
            requests: Mutex::new(None),
        });

        let task = Task {
            config,
            shared: shared.clone(),
            events: events_tx,
        };
        tokio::spawn(task.run(alive_rx));

        let channel = Channel {
            shared,
            _handle: Arc::new(Handle { _alive: alive_tx }),
        };
        (channel, events_rx)
    }

    /// The identity of the agent while attached.
    pub fn identity(&self) -> Option<Identity> {
        self.shared.identity.lock().unwrap().clone()
    }

    /// Asks the agent whether `api_key` is valid for `machine_guid` coming from
    /// `client_ip` (the `client_ip` of the [`PassedConnection`] it arrived on).
    /// Fails at once while detached, and after [`REQUEST_TIMEOUT`] without an
    /// answer.
    ///
    /// Do not await it in the task that receives the [`Event`]s: answers and
    /// events arrive on one connection, so an answer waits behind events that
    /// nobody takes.
    pub async fn validate_stream_key(
        &self,
        api_key: &ApiKey,
        machine_guid: &str,
        client_ip: &str,
    ) -> Result<KeyVerdict, RequestError> {
        let requests = self.shared.requests.lock().unwrap().clone();
        let Some(requests) = requests else {
            return Err(RequestError::Detached);
        };

        let (reply, answer) = tokio::sync::oneshot::channel();
        let request = Request {
            api_key: api_key.clone(),
            machine_guid: machine_guid.to_string(),
            client_ip: client_ip.to_string(),
            reply,
        };

        let exchange = async {
            requests
                .send(request)
                .await
                .map_err(|_| RequestError::Lost)?;
            answer.await.map_err(|_| RequestError::Lost)?
        };

        match tokio::time::timeout(REQUEST_TIMEOUT, exchange).await {
            Ok(result) => result,
            Err(_) => Err(RequestError::Timeout(REQUEST_TIMEOUT)),
        }
    }
}

struct Task {
    config: Config,
    shared: Arc<Shared>,
    events: tokio::sync::mpsc::Sender<Event>,
}

/// Completes once every [`Channel`] handle and the event receiver are gone.
async fn abandoned(
    mut alive: tokio::sync::watch::Receiver<()>,
    events: tokio::sync::mpsc::Sender<Event>,
) {
    while alive.changed().await.is_ok() {}
    events.closed().await;
}

impl Task {
    async fn run(self, alive: tokio::sync::watch::Receiver<()>) {
        let abandoned = abandoned(alive, self.events.clone());
        tokio::pin!(abandoned);

        let mut delay = RETRY_MIN;

        loop {
            let mut attached = false;
            let reason = tokio::select! {
                _ = &mut abandoned => break,
                reason = self.session(&mut attached) => reason,
            };

            self.set_identity(None);
            self.set_requests(None);
            if attached {
                delay = RETRY_MIN;
            }

            tracing::debug!(socket = %self.config.socket.display(), "engine channel detached: {reason}");

            // a full queue stops this task here: the intended back-pressure
            tokio::select! {
                _ = &mut abandoned => break,
                _ = self.events.send(Event::Detached(reason)) => {}
            }

            tokio::select! {
                _ = &mut abandoned => break,
                _ = tokio::time::sleep(delay) => {}
            }

            delay = (delay * 2).min(RETRY_MAX);
        }

        self.set_identity(None);
        self.set_requests(None);
    }

    fn set_identity(&self, identity: Option<Identity>) {
        *self.shared.identity.lock().unwrap() = identity;
    }

    fn set_requests(&self, requests: Option<tokio::sync::mpsc::Sender<Request>>) {
        *self.shared.requests.lock().unwrap() = requests;
    }

    /// One connection, from connect to loss. Returns why it ended.
    async fn session(&self, attached: &mut bool) -> DetachReason {
        match self.attach_and_serve(attached).await {
            Ok(never) => match never {},
            Err(reason) => reason,
        }
    }

    async fn attach_and_serve(
        &self,
        attached: &mut bool,
    ) -> Result<std::convert::Infallible, DetachReason> {
        let mut stream = match tokio::net::UnixStream::connect(&self.config.socket).await {
            Ok(stream) => stream,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(DetachReason::NotFound);
            }
            Err(e) => return Err(DetachReason::Io(e)),
        };

        let peer_uid = stream.peer_cred()?.uid();
        let own_uid = unsafe { libc::geteuid() };
        if peer_uid != own_uid {
            return Err(DetachReason::PeerNotOurs { peer_uid, own_uid });
        }

        let hello = pb::Frame {
            id: 1,
            body: Some(pb::frame::Body::Hello(pb::Hello {
                version_min: VERSION,
                version_max: VERSION,
                name: self.config.name.clone(),
                accepts_links: self.config.accepts_links,
            })),
        };
        stream.write_all(&frame::encode(&hello)).await?;

        let mut reader = frame::FrameReader::new();

        let (requests_tx, mut requests) = tokio::sync::mpsc::channel(REQUEST_QUEUE);

        let answer = reader.next(&stream).await?.frame;
        match answer.body {
            Some(pb::frame::Body::Welcome(welcome)) => {
                if welcome.version != VERSION {
                    return Err(DetachReason::Protocol(format!(
                        "the agent chose version {}, outside the range offered",
                        welcome.version
                    )));
                }

                let identity = welcome.identity.unwrap_or_default();
                let certificate = welcome.link_certificate.unwrap_or_default();
                let link_certificate =
                    if certificate.certificate_path.is_empty() && certificate.key_path.is_empty() {
                        None
                    } else {
                        Some(LinkCertificate {
                            certificate: PathBuf::from(certificate.certificate_path),
                            key: PathBuf::from(certificate.key_path),
                        })
                    };

                let identity = Identity {
                    machine_guid: identity.machine_guid,
                    hostname: identity.hostname,
                    agent_version: identity.agent_version,
                    link_certificate,
                };

                *attached = true;
                self.set_identity(Some(identity.clone()));
                // before the event: whoever sees it may ask the agent at once
                self.set_requests(Some(requests_tx));
                tracing::info!(socket = %self.config.socket.display(), "engine channel attached");

                // a slow consumer keeps the socket unread meanwhile
                if self.events.send(Event::Attached(identity)).await.is_err() {
                    tracing::debug!("engine channel event receiver is gone");
                }
            }
            Some(pb::frame::Body::Refused(refused)) => {
                return Err(DetachReason::Refused {
                    reason: RefusedReason::from(refused.reason),
                    version_min: refused.version_min,
                    version_max: refused.version_max,
                });
            }
            _ => {
                return Err(DetachReason::Protocol(
                    "the agent answered the hello with neither welcome nor refused".to_string(),
                ));
            }
        }

        let mut pending = Pending::default();
        let mut lost: Option<LostStreak> = None;

        loop {
            // reading a frame is cancel-safe: bytes and descriptors stay in the reader
            tokio::select! {
                received = reader.next(&stream) => {
                    self.on_frame(received?, &mut pending, &mut lost).await?;
                }
                Some(request) = requests.recv() => {
                    let frame = pending.add(request);
                    write_all(&stream, &frame::encode(&frame)).await?;
                }
            }
        }
    }

    async fn on_frame(
        &self,
        received: frame::Received,
        pending: &mut Pending,
        lost: &mut Option<LostStreak>,
    ) -> Result<(), DetachReason> {
        let id = received.frame.id;

        let event = match (received.frame.body, received.fd) {
            (Some(pb::frame::Body::Connection(connection)), Some(frame::Descriptor::Lost)) => {
                connection_lost(lost, &connection);
                return Ok(());
            }
            (
                Some(pb::frame::Body::Connection(connection)),
                Some(frame::Descriptor::Received(fd)),
            ) => {
                if let Some(streak) = lost.take() {
                    let losing = Duration::from_millis(streak.first.elapsed().as_millis() as u64);
                    tracing::info!(
                        lost = streak.lost,
                        since_first_loss = ?losing,
                        "link connection taken after lost connections"
                    );
                }

                let stream = std::net::TcpStream::from(fd);
                stream.set_nonblocking(true)?;
                Event::Connection(PassedConnection {
                    stream: tokio::net::TcpStream::from_std(stream)?,
                    client_ip: connection.client_ip,
                    client_port: connection.client_port,
                    tls_available: connection.tls_available,
                    tls_required: connection.tls_required,
                })
            }
            (Some(pb::frame::Body::Parents(parents)), None) => {
                Event::Parents(Parents::from(parents))
            }
            (Some(pb::frame::Body::Nodes(nodes)), None) => Event::Nodes(Nodes::from(nodes)),
            (Some(pb::frame::Body::StreamKeyVerdict(verdict)), None) => {
                let verdict = if verdict.accepted {
                    KeyVerdict::Accepted
                } else {
                    KeyVerdict::Refused {
                        reason: verdict.reason,
                    }
                };
                pending.answer(id, Ok(verdict));
                return Ok(());
            }
            (Some(pb::frame::Body::Unsupported(_)), None) if pending.contains(id) => {
                pending.answer(id, Err(RequestError::Unsupported));
                return Ok(());
            }
            _ => {
                return Err(DetachReason::Protocol(format!(
                    "unexpected frame from the agent (id {id})"
                )));
            }
        };

        // a slow consumer keeps the socket unread meanwhile
        if self.events.send(event).await.is_err() {
            tracing::debug!("engine channel event receiver is gone");
        }

        Ok(())
    }
}

/// The link connections lost in a row on one attachment: the agent passed
/// them, but this process had no free descriptor to take them.
struct LostStreak {
    lost: u64,
    first: std::time::Instant,
}

/// Logs a lost connection: at warning when it starts a streak, at debug
/// after that. The far node sees its connection closed and dials again.
fn connection_lost(lost: &mut Option<LostStreak>, connection: &pb::Connection) {
    match lost {
        Some(streak) => {
            streak.lost += 1;
            tracing::debug!(
                client_ip = %connection.client_ip,
                client_port = %connection.client_port,
                lost = streak.lost,
                "link connection lost"
            );
        }
        None => {
            *lost = Some(LostStreak {
                lost: 1,
                first: std::time::Instant::now(),
            });
            tracing::warn!(
                client_ip = %connection.client_ip,
                client_port = %connection.client_port,
                open_files_limit = %open_files_limit(),
                "link connection lost: the agent passed it, but this process has no free \
                 descriptor (it is at its limit of open files); raise the limit of open files"
            );
        }
    }
}

/// The soft limit of open files of this process, as text.
fn open_files_limit() -> String {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };

    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return "unknown".to_string();
    }
    if limit.rlim_cur == libc::RLIM_INFINITY {
        return "unlimited".to_string();
    }
    limit.rlim_cur.to_string()
}

/// Requests sent to the agent and not answered yet, by frame id.
struct Pending {
    /// The hello used id 1.
    next_id: u64,
    replies: HashMap<u64, tokio::sync::oneshot::Sender<Result<KeyVerdict, RequestError>>>,
}

impl Default for Pending {
    fn default() -> Self {
        Pending {
            next_id: 2,
            replies: HashMap::new(),
        }
    }
}

impl Pending {
    /// Records the request and returns its frame.
    fn add(&mut self, request: Request) -> pb::Frame {
        // callers that gave up no longer wait for their answer
        self.replies.retain(|_, reply| !reply.is_closed());

        let id = self.next_id;
        self.next_id += 1;
        self.replies.insert(id, request.reply);

        pb::Frame {
            id,
            body: Some(pb::frame::Body::ValidateStreamKey(pb::ValidateStreamKey {
                api_key: request.api_key.0,
                machine_guid: request.machine_guid,
                client_ip: request.client_ip,
            })),
        }
    }

    fn contains(&self, id: u64) -> bool {
        self.replies.contains_key(&id)
    }

    fn answer(&mut self, id: u64, result: Result<KeyVerdict, RequestError>) {
        match self.replies.remove(&id) {
            Some(reply) => {
                // the caller may have given up meanwhile
                let _ = reply.send(result);
            }
            None => tracing::debug!(id, "an answer from the agent for no waiting request"),
        }
    }
}

/// Writes all of `buf`; the reader keeps using the same socket meanwhile.
async fn write_all(stream: &tokio::net::UnixStream, mut buf: &[u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        stream.writable().await?;
        match stream.try_write(buf) {
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
