//! The engine's side of the local channel to the Netdata Agent.
//!
//! The agent listens on a UNIX stream socket at
//! `$NETDATA_RUN_DIR/engine/channel.sock`. An engine connects, checks that the
//! agent runs as the same user, and sends `Hello`; the agent answers `Welcome`
//! (the engine is attached) or `Refused`. [`Channel::spawn`] runs this in a
//! task that attaches again after every loss, and reports what happens as
//! [`Event`]s. An engine attached with `accepts_links` receives the link
//! connections the agent hands over, as [`Event::Connection`]. The schema is
//! `src/engine-channel/proto/channel.proto` in the agent's tree;
//! `src/generated/` holds the code generated from it.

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
    /// The agent answered the hello. Everything known from an earlier attachment is stale.
    Attached(Identity),
    /// The agent handed over a link connection.
    Connection(PassedConnection),
    /// The connection to the agent ended. The channel keeps trying to attach again.
    Detached(DetachReason),
}

struct Shared {
    identity: Mutex<Option<Identity>>,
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
    }

    fn set_identity(&self, identity: Option<Identity>) {
        *self.shared.identity.lock().unwrap() = identity;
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
                let identity = Identity {
                    machine_guid: identity.machine_guid,
                    hostname: identity.hostname,
                    agent_version: identity.agent_version,
                };

                *attached = true;
                self.set_identity(Some(identity.clone()));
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

        loop {
            let received = reader.next(&stream).await?;

            let (Some(pb::frame::Body::Connection(connection)), Some(fd)) =
                (received.frame.body, received.fd)
            else {
                return Err(DetachReason::Protocol(format!(
                    "unexpected frame from the agent (id {})",
                    received.frame.id
                )));
            };

            let stream = std::net::TcpStream::from(fd);
            stream.set_nonblocking(true)?;
            let passed = PassedConnection {
                stream: tokio::net::TcpStream::from_std(stream)?,
                client_ip: connection.client_ip,
                client_port: connection.client_port,
                tls_available: connection.tls_available,
                tls_required: connection.tls_required,
            };

            // a slow consumer keeps the socket unread meanwhile
            if self.events.send(Event::Connection(passed)).await.is_err() {
                tracing::debug!("engine channel event receiver is gone");
            }
        }
    }
}
