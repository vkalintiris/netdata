//! A running link: yamux over the stream, two lanes, a gRPC session on each.

use std::future::poll_fn;
use std::io;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::account::Parts;
use crate::call::LinkClosed;
use crate::io::{Arrivals, Watched};
use crate::lane::Lane;
use crate::serve::Serving;
use crate::setup::{AcceptTls, Admission, DialTls};
use crate::{
    AcceptError, ApiKey, DialError, Direction, Established, LinkChannel, LinkConfig, LocalNode,
    PeerNode, Services,
};

// The URI tonic needs for a channel; nothing resolves it, the connector
// hands out the lane whatever it asks for.
const CHANNEL_URI: &str = "http://link.invalid";

/// Who sent a call, as the serving engine knows it. The serving side puts it
/// in the extensions of every request it serves, so a handler reads it with
/// `request.extensions().get::<Caller>()`, next to the call's
/// [`crate::RequestId`].
///
/// The neighbour (its machine GUID, host name and the direction of the link)
/// is authenticated by the link. The origin of a passed call is what the
/// neighbour says, and the neighbour is this engine's parent: a path is
/// accepted only from the parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The neighbour the call came from.
    pub machine_guid: String,
    pub hostname: String,
    /// `Accepted`: the neighbour dialled the link and is our child.
    /// `Dialled`: we dialled the neighbour, it is our parent.
    pub direction: Direction,
    /// The machine GUID of the node the call started at: the first entry of
    /// its path when it was passed, otherwise the neighbour itself.
    pub origin: String,
    /// True when an engine passed the call on to this node.
    pub passed: bool,
}

/// Why a link closed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Closed {
    #[error("closed by this engine")]
    Local,
    /// The connection ended: the far engine closed the link or went away. A
    /// clean end and a reset are not told apart, because which of the two a
    /// closing engine causes depends on timing.
    #[error("the far engine closed the link or went away")]
    Peer,
    /// The far side broke the multiplexer's protocol, or the connection
    /// failed in another way than by ending.
    #[error("the multiplexer failed: {0}")]
    Multiplexer(String),
    #[error("the far engine opened a second lane")]
    SecondLane,
    #[error("the gRPC server session ended")]
    ServerSession,
    #[error("the gRPC client session ended")]
    ClientSession,
    /// Nothing arrived from the far engine for this long, although the
    /// sessions' pings ask it to send.
    #[error("nothing arrived from the far engine for {}", silence(.0))]
    Silent(Duration),
    #[error("the task that drives the link stopped without a reason")]
    Abandoned,
}

/// A length of silence as the reason prints it: whole seconds when it is
/// whole seconds, as the budget's are.
fn silence(length: &Duration) -> String {
    match length.subsec_nanos() {
        0 => format!("{} s", length.as_secs()),
        _ => format!("{} ms", length.as_millis()),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LaneError {
    #[error("opening the lane failed: {0}")]
    Open(#[source] yamux::ConnectionError),
    #[error("starting the gRPC client failed: {0}")]
    Client(#[source] tonic::transport::Error),
}

/// What every part of a link shares: the first reason to close, and the
/// signal that stops the driver.
pub(crate) struct Shared {
    reason: Mutex<Option<Closed>>,
    stop: tokio_util::sync::CancellationToken,
}

impl Shared {
    /// Closes the link. The first reason given is the one `closed()` reports.
    pub(crate) fn close(&self, reason: Closed) {
        {
            let mut current = self.reason.lock().unwrap_or_else(|e| e.into_inner());
            if current.is_none() {
                *current = Some(reason);
            }
        }
        self.stop.cancel();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// Resolves once the link is closing or closed.
    pub(crate) fn stopped(&self) -> tokio_util::sync::WaitForCancellationFutureOwned {
        self.stop.clone().cancelled_owned()
    }

    fn reason(&self) -> Closed {
        let current = self.reason.lock().unwrap_or_else(|e| e.into_inner());
        current.clone().unwrap_or(Closed::Abandoned)
    }
}

/// A running link. Clones share the link; dropping the last one closes it.
#[derive(Clone)]
pub struct Link {
    handle: Arc<Handle>,
}

struct Handle {
    peer: PeerNode,
    direction: Direction,
    channel: tonic::transport::Channel,
    shared: Arc<Shared>,
    closed: tokio::sync::watch::Receiver<Option<Closed>>,
    // The far node's machine GUID, the target of a channel made for it.
    peer_target: tonic::codegen::http::HeaderValue,
    // The link's parts of the engine's accounts, for the channels of the link.
    parts: Parts,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.close(Closed::Local);
    }
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("peer", &self.handle.peer)
            .field("direction", &self.handle.direction)
            .finish_non_exhaustive()
    }
}

impl Link {
    /// The far node.
    pub fn peer(&self) -> &PeerNode {
        &self.handle.peer
    }

    pub fn direction(&self) -> Direction {
        self.handle.direction
    }

    /// A gRPC channel whose calls are served by the far engine: they name the
    /// far node as their target. Calls fail once the link is closed; the
    /// channel never reconnects.
    pub fn channel(&self) -> LinkChannel {
        self.channel_to(self.handle.peer_target.clone())
    }

    /// A channel on this link whose calls name `target`, a node the far
    /// engine passes them on to.
    pub(crate) fn channel_to(&self, target: tonic::codegen::http::HeaderValue) -> LinkChannel {
        LinkChannel::new(
            self.handle.channel.clone(),
            self.handle.shared.clone(),
            self.handle.parts.clone(),
            target,
        )
    }

    /// The link's parts of the engine's accounts.
    #[cfg(all(test, feature = "lab"))]
    pub(crate) fn parts(&self) -> &Parts {
        &self.handle.parts
    }

    /// Resolves once the link is closed and every task of it has ended.
    pub async fn closed(&self) -> Closed {
        let mut closed = self.handle.closed.clone();
        let reason = match closed.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone(),
            Err(_) => None,
        };

        reason.unwrap_or(Closed::Abandoned)
    }

    /// True once the link is closing or closed.
    pub(crate) fn is_closed(&self) -> bool {
        self.handle.shared.is_closed()
    }

    /// Closes the link; `closed()` then resolves with `Closed::Local`.
    pub fn close(&self) {
        self.handle.shared.close(Closed::Local);
    }
}

/// The acceptor's side: the setup exchange, then the lanes. `services` are the
/// services this engine offers the far one. The link passes no call on: one
/// that names another node is refused or answered as unreachable.
/// Its messages have accounts of their own, of `config.message_part` each.
pub async fn accept<A: Admission>(
    tcp: tokio::net::TcpStream,
    client_ip: &str,
    tls: AcceptTls,
    local: &LocalNode,
    admission: &A,
    services: Services,
    config: &LinkConfig,
) -> Result<Link, AcceptError> {
    let parts = Parts::alone(config.message_part);
    let serving = Serving::new(services, local, None, None, parts);
    accept_with(tcp, client_ip, tls, local, admission, serving, config).await
}

/// [`accept`], serving calls through `serving`.
pub(crate) async fn accept_with<A: Admission>(
    tcp: tokio::net::TcpStream,
    client_ip: &str,
    tls: AcceptTls,
    local: &LocalNode,
    admission: &A,
    serving: Serving,
    config: &LinkConfig,
) -> Result<Link, AcceptError> {
    let established = crate::accept_setup(tcp, client_ip, tls, local, admission, config).await?;
    let link = start(established, serving, config).await?;

    Ok(link)
}

/// The dialler's side: the setup exchange, then the lanes. `services` are the
/// services this engine offers the far one. The link passes no call on: one
/// that names another node is refused or answered as unreachable.
/// Its messages have accounts of their own, of `config.message_part` each.
pub async fn dial(
    tcp: tokio::net::TcpStream,
    tls: DialTls,
    local: &LocalNode,
    api_key: &ApiKey,
    services: Services,
    config: &LinkConfig,
) -> Result<Link, DialError> {
    let parts = Parts::alone(config.message_part);
    let serving = Serving::new(services, local, None, None, parts);
    dial_with(tcp, tls, local, api_key, serving, config).await
}

/// [`dial`], serving calls through `serving`.
pub(crate) async fn dial_with(
    tcp: tokio::net::TcpStream,
    tls: DialTls,
    local: &LocalNode,
    api_key: &ApiKey,
    serving: Serving,
    config: &LinkConfig,
) -> Result<Link, DialError> {
    let established = crate::dial_setup(tcp, tls, local, api_key, config).await?;
    let link = start(established, serving, config).await?;

    Ok(link)
}

/// Turns an established link into a running one.
async fn start(
    established: Established,
    serving: Serving,
    config: &LinkConfig,
) -> Result<Link, LaneError> {
    let Established {
        peer,
        version: _,
        direction,
        io,
    } = established;

    let tls = io.is_tls();
    let parts = serving.parts().clone();

    let mode = match direction {
        Direction::Accepted => yamux::Mode::Server,
        Direction::Dialled => yamux::Mode::Client,
    };
    let arrivals = Arc::new(Arrivals::new());
    let below = Watched::new(io, arrivals.clone());
    let below = tokio::io::BufWriter::with_capacity(config.write_buffer, below);
    let below = tokio_util::compat::TokioAsyncReadCompatExt::compat(below);
    let mut conn = yamux::Connection::new(below, yamux_config(config), mode);

    // A new outbound stream needs no round trip; yamux announces it with the
    // first bytes written on it.
    let outbound = poll_fn(|cx| conn.poll_new_outbound(cx))
        .await
        .map_err(LaneError::Open)?;

    let shared = Arc::new(Shared {
        reason: Mutex::new(None),
        stop: tokio_util::sync::CancellationToken::new(),
    });
    // A direct call's caller; the serving side fills in the origin of each
    // call it serves.
    let caller = Caller {
        machine_guid: peer.machine_guid.clone(),
        hostname: peer.hostname.clone(),
        direction,
        origin: peer.machine_guid.clone(),
        passed: false,
    };
    // The setup accepted only a canonical machine GUID.
    let peer_target = tonic::codegen::http::HeaderValue::from_str(&peer.machine_guid)
        .unwrap_or_else(|_| unreachable!("a canonical UUID is a valid header value"));
    let (alive, lanes_gone) = tokio::sync::mpsc::channel(1);
    let (closed_tx, mut closed) = tokio::sync::watch::channel(None);

    let client_lane = Lane::new(
        outbound,
        config.lane_write_buffer,
        shared.clone(),
        Closed::ClientSession,
        caller.clone(),
        alive.clone(),
    );

    let driver = Driver {
        conn,
        arrivals,
        shared: shared.clone(),
        serving: Some(serving),
        caller,
        config: config.clone(),
        alive,
        lanes_gone,
        closed: closed_tx,
    };
    tokio::spawn(driver.run());

    // The client session must start after the driver, which moves its bytes.
    let connector = Connector {
        lane: Some(client_lane),
    };
    let channel = match endpoint(config).connect_with_connector(connector).await {
        Ok(channel) => channel,
        Err(err) => {
            shared.close(Closed::ClientSession);
            let _ = closed.wait_for(Option::is_some).await;
            return Err(LaneError::Client(err));
        }
    };

    tracing::debug!(
        peer = %peer.machine_guid,
        ?direction,
        tls,
        "link up"
    );

    Ok(Link {
        handle: Arc::new(Handle {
            peer,
            direction,
            channel,
            shared,
            closed,
            peer_target,
            parts,
        }),
    })
}

fn yamux_config(config: &LinkConfig) -> yamux::Config {
    let credit = yamux::DEFAULT_CREDIT as usize;

    // yamux has one receive limit for the whole connection. Every stream is
    // guaranteed 256 KiB of it and grows into the rest with use, so the limit
    // leaves room for both lanes to reach `lane_receive_window`.
    let growth = config.lane_receive_window.saturating_sub(credit);
    let window = config.lane_max_streams * credit + 2 * growth;

    let mut cfg = yamux::Config::default();
    cfg.set_max_num_streams(config.lane_max_streams);
    cfg.set_max_connection_receive_window(Some(window));
    cfg.set_split_send_size(config.lane_split_send_size);
    cfg
}

fn server(config: &LinkConfig) -> tonic::transport::Server {
    tonic::transport::Server::builder()
        .max_concurrent_streams(config.max_concurrent_calls)
        .initial_stream_window_size(config.call_window)
        .initial_connection_window_size(config.connection_window)
        .http2_adaptive_window(Some(false))
        .max_frame_size(config.max_frame_size)
        // hyper's server session always pings while idle; it has no switch.
        .http2_keepalive_interval(Some(config.keepalive_interval))
        // The link decides when the far side is silent; see `Driver::run`.
        .http2_keepalive_timeout(Some(config.session_ping_timeout))
        .http2_max_pending_accept_reset_streams(Some(config.max_abandoned_calls))
}

fn endpoint(config: &LinkConfig) -> tonic::transport::Endpoint {
    tonic::transport::Endpoint::from_static(CHANNEL_URI)
        .concurrency_limit(config.max_concurrent_calls as usize)
        .initial_stream_window_size(config.call_window)
        .initial_connection_window_size(config.connection_window)
        .http2_adaptive_window(false)
        .max_frame_size(config.max_frame_size)
        .http2_keep_alive_interval(config.keepalive_interval)
        .keep_alive_timeout(config.session_ping_timeout)
        .keep_alive_while_idle(true)
}

/// Hands the own lane to tonic once. tonic calls it again only after the
/// session on that lane ended, which dropped the lane and so closed the link;
/// a link never reconnects, so that call fails, with the error that makes
/// the call `Unreachable`.
struct Connector {
    lane: Option<Lane>,
}

impl tonic::codegen::Service<tonic::transport::Uri> for Connector {
    type Response = hyper_util::rt::TokioIo<Lane>;
    type Error = LinkClosed;
    type Future = std::future::Ready<Result<Self::Response, LinkClosed>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), LinkClosed>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _uri: tonic::transport::Uri) -> Self::Future {
        let result = match self.lane.take() {
            Some(lane) => Ok(hyper_util::rt::TokioIo::new(lane)),
            None => Err(LinkClosed),
        };

        std::future::ready(result)
    }
}

type Conn = yamux::Connection<tokio_util::compat::Compat<tokio::io::BufWriter<Watched>>>;

/// True when the error says that the connection ended: closed, reset, or cut
/// (TLS reports an end without its close notification as an error).
fn connection_ended(err: &yamux::ConnectionError) -> bool {
    let io = match err {
        yamux::ConnectionError::Closed => return true,
        yamux::ConnectionError::Io(io) => io,
        yamux::ConnectionError::Decode(yamux::FrameDecodeError::Io(io)) => io,
        _ => return false,
    };

    matches!(
        io.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    )
}

/// The one task that polls yamux. Nothing on the link moves unless it does.
struct Driver {
    conn: Conn,
    // When bytes last arrived on `conn`.
    arrivals: Arc<Arrivals>,
    shared: Arc<Shared>,
    // Taken when the far side's lane arrives.
    serving: Option<Serving>,
    caller: Caller,
    config: LinkConfig,
    alive: tokio::sync::mpsc::Sender<()>,
    lanes_gone: tokio::sync::mpsc::Receiver<()>,
    closed: tokio::sync::watch::Sender<Option<Closed>>,
}

impl Driver {
    async fn run(mut self) {
        // A session's ping waits behind the data sent before it, so its
        // answer can be late on a slow link that works; any bytes that arrive
        // say the far engine is there. The sleep wakes only when the limit has
        // passed since the last arrival it knew of.
        let limit = self.config.keepalive_interval + self.config.keepalive_timeout;
        let silence = tokio::time::sleep_until(self.arrivals.last() + limit);
        tokio::pin!(silence);

        loop {
            let next = tokio::select! {
                // In this order: the connection is polled, and so reads what
                // waits for it, before the silence is judged. A task that was
                // kept from running must not take its own delay for silence.
                biased;

                _ = self.shared.stop.cancelled() => break,
                next = poll_fn(|cx| self.conn.poll_next_inbound(cx)) => next,
                () = &mut silence => {
                    let due = self.arrivals.last() + limit;
                    if due > silence.deadline() {
                        silence.as_mut().reset(due);
                        continue;
                    }
                    self.shared.close(Closed::Silent(limit));
                    break;
                }
            };

            match next {
                Some(Ok(stream)) => match self.serving.take() {
                    Some(serving) => self.serve(stream, serving).await,
                    None => {
                        self.shared.close(Closed::SecondLane);
                        break;
                    }
                },
                Some(Err(err)) if connection_ended(&err) => {
                    tracing::debug!(peer = %self.caller.machine_guid, "link connection ended: {err}");
                    self.shared.close(Closed::Peer);
                    break;
                }
                Some(Err(err)) => {
                    self.shared.close(Closed::Multiplexer(err.to_string()));
                    break;
                }
                None => {
                    self.shared.close(Closed::Peer);
                    break;
                }
            }
        }

        let Driver {
            conn,
            shared,
            caller,
            alive,
            mut lanes_gone,
            closed,
            ..
        } = self;

        // Dropping the connection ends every lane: readers see the end of
        // their stream, writers an error. Both sessions then end and drop
        // their lanes, which is what the wait below sees.
        drop(conn);
        drop(alive);
        let _ = lanes_gone.recv().await;

        let reason = shared.reason();
        tracing::debug!(peer = %caller.machine_guid, %reason, "link closed");
        closed.send_replace(Some(reason));
    }

    /// Starts the server session on the far side's lane. The incoming stream
    /// holds one lane, so `serve_with_incoming` returns as soon as it has
    /// spawned the session's task; the lane ends that task. Calls reach the
    /// services, or the next hop, through [`Serving`].
    async fn serve(&mut self, stream: yamux::Stream, serving: Serving) {
        let lane = Lane::new(
            stream,
            self.config.lane_write_buffer,
            self.shared.clone(),
            Closed::ServerSession,
            self.caller.clone(),
            self.alive.clone(),
        );
        let incoming = tokio_stream::once(Ok::<Lane, io::Error>(lane));

        let served = server(&self.config)
            .serve_with_incoming(serving, incoming)
            .await;
        if let Err(err) = served {
            tracing::debug!("the gRPC server did not start on the lane: {err}");
            self.shared.close(Closed::ServerSession);
        }
    }
}
