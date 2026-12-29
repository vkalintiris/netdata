// SPDX-License-Identifier: GPL-3.0-or-later
//! The client and its connection (`mqtt_wss_client.c`).
//!
//! A [`Client`] is shared: any thread publishes through it without blocking on the network. The
//! [`Connection`] it opens is owned by one task, which drives all I/O through
//! [`Connection::next_event`].

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::mqtt::packet::{self, DecodeError};
use crate::mqtt::session::{Limits, PingAction, ReceiveError, Received, Session};
use crate::mqtt::{PublishError, Stats};
use crate::net::{self, SocketError};
use crate::proxy::{self, Proxy, ProxyError};
use crate::tls;
use crate::ws::{self, Decoder, Handshake, WsError};

/// C's keepalive when the caller asks for none.
const DEFAULT_KEEPALIVE: u16 = 400;
/// How long the connection task may sleep while nothing is due, so that the PUBACK sweep runs.
const IDLE_WAKE: Duration = Duration::from_secs(1);
const INBOUND_LIMIT: usize = packet::MAX_REMAINING + ws::BUFFER;

/// Limits of a client. The defaults are C's.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Initial and largest size of the send buffer, which holds headers and bookkeeping of the
    /// packets not yet acknowledged.
    pub send_buffer_initial: usize,
    pub send_buffer_max: usize,
    /// How long a PINGREQ may stay unanswered.
    pub ping_timeout: Duration,
    /// How long a publish may stay unacknowledged.
    pub ack_timeout: Duration,
    pub connect_timeout: Duration,
    pub proxy_timeout: Duration,
    /// TLS handshake, WebSocket upgrade and CONNACK together.
    pub setup_timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            send_buffer_initial: 1024 * 1024,
            send_buffer_max: 25 * 1024 * 1024,
            ping_timeout: Duration::from_secs(60),
            ack_timeout: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(10),
            proxy_timeout: Duration::from_secs(10),
            setup_timeout: Duration::from_secs(120),
        }
    }
}

/// The message the server publishes for us if the connection dies: QoS 2, not retained.
#[derive(Debug, Clone, Copy)]
pub struct Will<'a> {
    pub topic: &'a str,
    pub payload: &'a [u8],
}

/// One connection attempt.
#[derive(Clone, Copy)]
pub struct ConnectParams<'a> {
    pub host: &'a str,
    pub port: u16,
    pub client_id: &'a str,
    pub username: Option<&'a str>,
    pub password: Option<&'a str>,
    pub will: Option<Will<'a>>,
    /// Seconds; 0 means C's 400.
    pub keepalive: u16,
    pub proxy: Option<&'a Proxy>,
    pub tls: &'a tls::Config,
}

impl<'a> ConnectParams<'a> {
    /// No credentials, no will, no proxy, 60 s keepalive.
    pub fn new(host: &'a str, port: u16, client_id: &'a str, tls: &'a tls::Config) -> Self {
        Self {
            host,
            port,
            client_id,
            username: None,
            password: None,
            will: None,
            keepalive: 60,
            proxy: None,
            tls,
        }
    }
}

/// Why an established, or nearly established, connection ended.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("closed by remote end")]
    RemoteClosed,
    /// Socket or TLS failure.
    #[error("socket error: {0}")]
    Dropped(String),
    #[error("MQTT protocol error: {0}")]
    MqttProtocol(String),
    #[error("the server refused the connection with reason code {0}")]
    Refused(u8),
    #[error("WebSockets protocol error: {0}")]
    WsProtocol(String),
    #[error("message too big")]
    MessageTooBig,
    #[error("timed out waiting for CONNACK")]
    ConnectTimeout,
}

impl SessionError {
    /// The ACLK status string C reports for this, which Cloud may match on.
    pub fn status(&self) -> &'static str {
        match self {
            Self::RemoteClosed => "disconnected, closed by remote end",
            Self::Dropped(_) => "disconnected, socket error",
            Self::MqttProtocol(_) | Self::Refused(_) => "disconnected, MQTT protocol error",
            Self::WsProtocol(_) => "disconnected, WebSockets protocol error",
            Self::MessageTooBig => "disconnected, message too big",
            Self::ConnectTimeout => "disconnected, timed out waiting for CONNACK",
        }
    }
}

/// Why [`Client::connect`] failed. Only [`ConnectError::Session`] changes the ACLK status in C.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("invalid connection parameters: {0}")]
    InvalidParameters(&'static str),
    #[error("cannot connect: {0}")]
    Socket(#[from] SocketError),
    #[error("proxy negotiation failed: {0}")]
    Proxy(#[from] ProxyError),
    #[error(transparent)]
    Session(#[from] SessionError),
}

/// What a connection reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A message from the server. It has already been acknowledged.
    Message {
        topic: String,
        payload: Bytes,
        qos: u8,
    },
    /// The publish with this id was acknowledged.
    PubAck {
        packet_id: u16,
        latency: Duration,
    },
    /// A subscription was acknowledged. Reported for the latency statistics, as for the others.
    SubAck {
        latency: Duration,
    },
    PingResp {
        latency: Duration,
    },
    /// The keepalive was not answered: reconnect. The connection still works well enough to say
    /// goodbye, and sends no further keepalives.
    PingTimeout,
    /// The server sent DISCONNECT. Nothing more is exchanged. The close normally follows; if it
    /// does not, [`PingTimeout`](Self::PingTimeout) does.
    ServerDisconnect {
        reason: u8,
    },
}

#[derive(Debug)]
struct Shared {
    config: ClientConfig,
    state: Mutex<State>,
    wake: Notify,
}

#[derive(Debug)]
struct State {
    session: Session,
    /// Which [`Connection`] the session belongs to.
    epoch: u64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An MQTT client. Cheap to clone; all clones are the same client.
#[derive(Debug, Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl Client {
    pub fn new(config: ClientConfig) -> Self {
        let limits = Limits {
            buffer_initial: config.send_buffer_initial,
            buffer_max: config.send_buffer_max,
            ack_timeout: config.ack_timeout,
            ping_timeout: config.ping_timeout,
        };
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    session: Session::new(limits, Instant::now()),
                    epoch: 0,
                }),
                config,
                wake: Notify::new(),
            }),
        }
    }

    /// Connects and returns once the server accepted. A connection opened earlier is dead after
    /// this. Dropping the future abandons the attempt.
    ///
    /// `ipv4_only` is the memory of [`net::connect`], to be kept between attempts.
    pub async fn connect(
        &self,
        params: &ConnectParams<'_>,
        ipv4_only: &mut bool,
    ) -> Result<Connection, ConnectError> {
        let keepalive = match params.keepalive {
            0 => DEFAULT_KEEPALIVE,
            seconds => seconds,
        };
        let connect = packet::connect(&packet::Connect {
            client_id: params.client_id,
            username: params.username,
            password: params.password,
            will: params.will.map(|w| (w.topic, w.payload)),
            keepalive,
        })
        .map_err(|_| ConnectError::InvalidParameters("a field is longer than 65535 bytes"))?;
        let name = ServerName::try_from(params.host.to_string())
            .map_err(|_| ConnectError::InvalidParameters("cannot set TLS SNI host"))?;

        let epoch = {
            let mut state = self.shared.lock();
            state.session.close();
            state.epoch += 1;
            state.epoch
        };

        let config = &self.shared.config;
        let (host, port) = match params.proxy {
            Some(proxy) => (proxy.host.as_str(), proxy.port),
            None => (params.host, params.port),
        };
        tracing::info!("ACLK: connecting to {}:{}", params.host, params.port);
        let mut socket = net::connect(host, port, config.connect_timeout, ipv4_only).await?;
        if let Err(error) = socket.set_nodelay(true) {
            tracing::error!("Could not disable NAGLE: {error}");
        }
        if let Some(proxy) = params.proxy {
            proxy::negotiate(
                &mut socket,
                proxy,
                params.host,
                params.port,
                config.proxy_timeout,
            )
            .await?;
        }

        let setup = async {
            let stream = TlsConnector::from(params.tls.0.clone())
                .connect(name, socket)
                .await
                .map_err(|error| {
                    let reason = tls::certificate_error(&error)
                        .map(|r| format!("TLS certificate verification failed: {r}"))
                        .unwrap_or_else(|| error.to_string());
                    SessionError::Dropped(reason)
                })?;
            let (handshake, request) = Handshake::new(params.host);
            if request.len() > ws::MAX_HTTP_REQUEST {
                return Err(SessionError::WsProtocol(
                    "the upgrade request is too long".into(),
                ));
            }
            {
                let mut state = self.shared.lock();
                if state.epoch != epoch {
                    return Err(superseded());
                }
                state.session.connect(
                    connect,
                    Duration::from_secs(u64::from(keepalive)),
                    Instant::now(),
                );
            }
            let mut connection = Connection {
                shared: self.shared.clone(),
                epoch,
                io: Io::new(stream, request.into_bytes()),
                handshake: Some(handshake),
                decoder: Decoder::default(),
                mqtt: BytesMut::new(),
                ping_expired: false,
                failed: None,
            };
            while !matches!(connection.step().await?, Some(Step::Connected)) {}
            Ok(connection)
        };
        let result = tokio::time::timeout(config.setup_timeout, setup)
            .await
            .unwrap_or(Err(SessionError::ConnectTimeout));
        Ok(result?)
    }

    /// Queues a QoS 1 publish and returns the id its [`Event::PubAck`] will carry.
    ///
    /// The payload is kept until written; it is never sent again.
    pub fn publish(&self, topic: &str, payload: impl Into<Bytes>) -> Result<u16, PublishError> {
        let result = self
            .shared
            .lock()
            .session
            .publish(topic, payload.into(), Instant::now());
        if result.is_ok() {
            self.shared.wake.notify_one();
        }
        result
    }

    /// Subscribes with QoS 1.
    pub fn subscribe(&self, topic: &str) -> Result<(), PublishError> {
        let result = self.shared.lock().session.subscribe(topic, Instant::now());
        if result.is_ok() {
            self.shared.wake.notify_one();
        }
        result
    }

    /// Lets later publishes to `topic` on this connection use a topic alias. `None` when the
    /// aliases are used up.
    pub fn set_topic_alias(&self, topic: &str) -> Option<u16> {
        self.shared.lock().session.set_topic_alias(topic)
    }

    /// Whether publishes are accepted.
    pub fn is_connected(&self) -> bool {
        self.shared.lock().session.is_connected()
    }

    pub fn stats(&self) -> Stats {
        self.shared.lock().session.stats(Instant::now())
    }

    pub fn reset_byte_counters(&self) {
        self.shared.lock().session.reset_byte_counters();
    }
}

fn superseded() -> SessionError {
    SessionError::Dropped("a newer connection replaced this one".into())
}

/// The TLS stream and the two buffers around it.
struct Io {
    stream: TlsStream<TcpStream>,
    /// To be written, at most [`ws::BUFFER`] of frames.
    out: BytesMut,
    /// Read and not yet decoded.
    input: BytesMut,
    chunk: Vec<u8>,
    need_flush: bool,
    last_write: Option<Instant>,
}

struct Transferred {
    written: usize,
    read: Option<usize>,
}

impl Io {
    fn new(stream: TlsStream<TcpStream>, first: Vec<u8>) -> Self {
        Self {
            stream,
            out: BytesMut::from(first.as_slice()),
            input: BytesMut::new(),
            chunk: vec![0; ws::BUFFER],
            need_flush: false,
            last_write: None,
        }
    }

    /// Waits until bytes were written or read. Cancel safe: nothing moves without being reported.
    async fn transfer(&mut self) -> Result<Transferred, SessionError> {
        let failed = |e: std::io::Error| SessionError::Dropped(e.to_string());
        poll_fn(|cx| {
            let mut moved = Transferred {
                written: 0,
                read: None,
            };
            if self.need_flush
                && let Poll::Ready(result) = Pin::new(&mut self.stream).poll_flush(cx)
            {
                result.map_err(failed)?;
                self.need_flush = false;
            }
            if !self.out.is_empty()
                && let Poll::Ready(result) = Pin::new(&mut self.stream).poll_write(cx, &self.out)
            {
                let n = result.map_err(failed)?;
                if n == 0 {
                    return Poll::Ready(Err(SessionError::Dropped("write returned 0".into())));
                }
                self.out.advance(n);
                self.need_flush = true;
                moved.written = n;
            }
            let mut buffer = ReadBuf::new(&mut self.chunk);
            if let Poll::Ready(result) = Pin::new(&mut self.stream).poll_read(cx, &mut buffer) {
                result.map_err(failed)?;
                let n = buffer.filled().len();
                self.input.extend_from_slice(buffer.filled());
                moved.read = Some(n);
            }
            if moved.written > 0 || moved.read.is_some() {
                Poll::Ready(Ok(moved))
            } else {
                Poll::Pending
            }
        })
        .await
    }
}

enum Step {
    Connected,
    Event(Event),
}

/// An established connection. Nothing is sent, received or timed unless
/// [`next_event`](Self::next_event) is being awaited. Dropping it closes the socket without an
/// MQTT DISCONNECT, which is what to do after an error: Cloud refuses a new login while it still
/// sees the old connection.
pub struct Connection {
    shared: Arc<Shared>,
    epoch: u64,
    io: Io,
    /// Until the WebSocket upgrade is accepted.
    handshake: Option<Handshake>,
    decoder: Decoder,
    /// WebSocket payload, the MQTT byte stream.
    mqtt: BytesMut,
    ping_expired: bool,
    failed: Option<SessionError>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("epoch", &self.epoch)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        if state.epoch == self.epoch {
            state.session.close();
        }
    }
}

impl Connection {
    /// Runs the connection until there is something to report. Cancel safe, so it can be selected
    /// against timers and requests to disconnect.
    ///
    /// After an error the connection is finished and keeps returning it.
    pub async fn next_event(&mut self) -> Result<Event, SessionError> {
        loop {
            if let Some(Step::Event(event)) = self.step().await? {
                return Ok(event);
            }
        }
    }

    /// Flushes what is queued, sends an MQTT DISCONNECT and a WebSocket close 1000, and closes.
    /// `budget` is split over the four flushes; it never waits for the server. C uses 4 s.
    ///
    /// Publishing is refused from the moment this is called. Messages that arrive meanwhile are
    /// discarded.
    pub async fn disconnect(mut self, budget: Duration) {
        if self.failed.is_some() || !self.with_session(Session::start_disconnect) {
            return;
        }
        let phase = budget / 4;
        self.flush(phase, "send all remaining data").await;
        self.with_session(|session| session.disconnect(Instant::now()));
        self.flush(phase, "send the MQTT disconnect message").await;
        ws::encode_frame(&mut self.io.out, ws::CLOSE, &1000u16.to_be_bytes());
        self.flush(phase, "send the WebSocket close message").await;
        self.flush(phase, "send the last bytes").await;
    }

    /// Acts on the session unless a newer connection owns it.
    fn with_session(&self, act: impl FnOnce(&mut Session)) -> bool {
        let mut state = self.shared.lock();
        let ours = state.epoch == self.epoch;
        if ours {
            act(&mut state.session);
        }
        ours
    }

    async fn flush(&mut self, budget: Duration, what: &str) {
        let flushed = async {
            loop {
                let pending = self.frame_output();
                if !pending && self.io.out.is_empty() && !self.io.need_flush {
                    return Ok::<(), SessionError>(());
                }
                if self.io.out.is_empty() {
                    // only the TLS layer still holds bytes
                    tokio::io::AsyncWriteExt::flush(&mut self.io.stream)
                        .await
                        .map_err(|e| SessionError::Dropped(e.to_string()))?;
                    self.io.need_flush = false;
                    continue;
                }
                let moved = self.io.transfer().await?;
                self.account(&moved);
                // an end of stream would be reported again and again without yielding
                if moved.read == Some(0) {
                    return Err(SessionError::RemoteClosed);
                }
                // read so that the server is not blocked, and ignore what it says
                self.io.input.clear();
            }
        };
        match tokio::time::timeout(budget, flushed).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!("Could not {what} while disconnecting: {error}"),
            Err(_) => tracing::warn!("Could not {what} while disconnecting: out of time"),
        }
    }

    fn account(&mut self, moved: &Transferred) {
        if moved.written > 0 {
            self.io.last_write = Some(Instant::now());
        }
        let mut state = self.shared.lock();
        state.session.count_written(moved.written);
        state.session.count_read(moved.read.unwrap_or(0));
    }

    /// Frames queued packets while the write buffer has room. Returns whether some remain.
    fn frame_output(&mut self) -> bool {
        if self.handshake.is_some() {
            return false;
        }
        let mut state = self.shared.lock();
        if state.epoch != self.epoch {
            return false;
        }
        let now = Instant::now();
        while let Some(piece) = state.session.next_piece() {
            let n = ws::encode_frame(&mut self.io.out, ws::BINARY, piece);
            if n == 0 {
                break;
            }
            state.session.advance(n, now);
        }
        state.session.has_output()
    }

    fn decode_input(&mut self) -> Result<(), SessionError> {
        let decoded = match &mut self.handshake {
            Some(handshake) => handshake.parse(&mut self.io.input).map(|accepted| {
                if accepted {
                    tracing::info!("ACLK: Websocket Connection Accepted By Server");
                    self.handshake = None;
                }
            }),
            None => Ok(()),
        };
        let decoded = decoded.and_then(|()| match self.handshake {
            Some(_) => Ok(()),
            None => self.decoder.decode(
                &mut self.io.input,
                &mut self.mqtt,
                INBOUND_LIMIT,
                &mut self.io.out,
            ),
        });
        decoded.map_err(|error| match error {
            WsError::Protocol(text) => SessionError::WsProtocol(text),
            WsError::Closed { .. } => SessionError::RemoteClosed,
            WsError::TooBig => SessionError::MessageTooBig,
        })
    }

    /// Runs the timers, then handles the next inbound packet if a whole one has arrived. The timers
    /// go first so that a steady stream of messages cannot starve them.
    fn process(&mut self) -> Result<Option<Step>, SessionError> {
        let mut state = self.shared.lock();
        if state.epoch != self.epoch {
            return Err(superseded());
        }
        let now = Instant::now();
        state.session.sweep(now);
        // once expired there are no more keepalives, but the server is still listened to
        if !self.ping_expired {
            match state.session.ping_action(now, self.io.last_write).0 {
                PingAction::None => {}
                PingAction::Send => state.session.ping(now),
                PingAction::Expired => {
                    self.ping_expired = true;
                    state.session.ping_reset();
                    return Ok(Some(Step::Event(Event::PingTimeout)));
                }
            }
        }
        loop {
            // after its DISCONNECT the server's bytes are not looked at, as in C
            if state.session.server_disconnected() {
                self.mqtt.clear();
                break;
            }
            let packet = packet::decode(&mut self.mqtt).map_err(|error| match error {
                DecodeError::Malformed(text) => SessionError::MqttProtocol(text.into()),
                DecodeError::TooBig => SessionError::MessageTooBig,
            })?;
            let Some(packet) = packet else {
                break;
            };
            let received = state
                .session
                .receive(packet, Instant::now())
                .map_err(|error| match error {
                    ReceiveError::Protocol(text) => SessionError::MqttProtocol(text.into()),
                    ReceiveError::Refused(reason) => SessionError::Refused(reason),
                })?;
            let event = match received {
                Received::Nothing => continue,
                Received::ConnAck => return Ok(Some(Step::Connected)),
                Received::Message {
                    topic,
                    payload,
                    qos,
                } => Event::Message {
                    topic,
                    payload,
                    qos,
                },
                Received::PubAck { packet_id, latency } => Event::PubAck { packet_id, latency },
                Received::SubAck { latency } => Event::SubAck { latency },
                Received::PingResp { latency } => Event::PingResp { latency },
                Received::ServerDisconnect { reason } => Event::ServerDisconnect { reason },
            };
            return Ok(Some(Step::Event(event)));
        }

        Ok(None)
    }

    /// One turn of the connection: something to report, or one wait for I/O, a publish or a timer.
    async fn step(&mut self) -> Result<Option<Step>, SessionError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        let result = self.turn().await;
        if let Err(error) = &result {
            tracing::error!("ACLK: connection error: {error}");
            self.failed = Some(error.clone());
            let mut state = self.shared.lock();
            if state.epoch == self.epoch {
                state.session.close();
            }
        }
        result
    }

    async fn turn(&mut self) -> Result<Option<Step>, SessionError> {
        if let Some(step) = self.process()? {
            return Ok(Some(step));
        }
        self.frame_output();

        let now = Instant::now();
        let ping_due = match self.ping_expired {
            true => None,
            false => {
                let state = self.shared.lock();
                state.session.ping_action(now, self.io.last_write).1
            }
        };
        let wake_at = ping_due.map_or(now + IDLE_WAKE, |due| due.min(now + IDLE_WAKE));

        tokio::select! {
            moved = self.io.transfer() => {
                let moved = moved?;
                self.account(&moved);
                if moved.read == Some(0) {
                    return Err(SessionError::RemoteClosed);
                }
                if moved.read.is_some() {
                    self.decode_input()?;
                }
            }
            () = self.shared.wake.notified() => {}
            () = tokio::time::sleep_until(wake_at) => {}
        }
        Ok(None)
    }
}
