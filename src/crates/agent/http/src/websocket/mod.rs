//! WebSockets: the handshake, and the task that serves an upgraded connection.

mod compression;
mod engine;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::acl::{Acl, Auth, AuthMethod, Role, access};
use crate::handler::Handler;
use crate::memory::Share;
use crate::request::{Bearer, MAX_REQUEST_SIZE, Request};
use crate::response::Response;
use crate::workers::{Key, Workers};
use compression::Options;
use engine::{Engine, Limits, Outbound, State};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const DEFAULT_FRAME_SIZE: usize = 4 * 1024 * 1024;
/// The largest text a broadcast may carry.
const MAX_BROADCAST: usize = 4 * 1024 * 1024;

pub mod close_code {
    pub const NORMAL: u16 = 1000;
    pub const GOING_AWAY: u16 = 1001;
    pub const PROTOCOL_ERROR: u16 = 1002;
    pub const INVALID_PAYLOAD: u16 = 1007;
    pub const POLICY_VIOLATION: u16 = 1008;
    pub const MESSAGE_TOO_BIG: u16 = 1009;
    pub const INTERNAL_ERROR: u16 = 1011;

    /// May appear in a close frame.
    pub fn is_valid(code: u16) -> bool {
        matches!(code, 1000..=1003 | 1007..=1011 | 3000..=4999)
    }
}

/// The subprotocols Netdata knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    JsonRpc,
    Echo,
    Mcp,
}

impl Protocol {
    pub fn name(self) -> &'static str {
        match self {
            Protocol::JsonRpc => "jsonrpc",
            Protocol::Echo => "echo",
            Protocol::Mcp => "mcp",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Protocol::JsonRpc, Protocol::Echo, Protocol::Mcp]
            .into_iter()
            .find(|p| p.name() == name)
    }
}

/// A whole message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

pub(crate) enum Command {
    /// The frames of one message.
    Data(Vec<u8>),
    Close(u16, String),
    /// A message did not fit in the backlog.
    Overflow,
    /// The session may take messages again.
    Wake,
}

/// Sends to one client, from any thread.
#[derive(Clone)]
pub struct Sender {
    tx: mpsc::UnboundedSender<Command>,
    outbound: Arc<Outbound>,
}

impl Sender {
    /// False when the connection is gone, or when the client is not keeping up, which drops it.
    pub fn send(&self, message: Message) -> bool {
        let Some(frames) = self.outbound.encode(&message) else {
            let _ = self.tx.send(Command::Overflow);
            return false;
        };
        self.tx.send(Command::Data(frames)).is_ok()
    }

    /// Makes the connection ask [`Session::full`] again. Every [`Sender::send`] does so too.
    pub fn wake(&self) {
        let _ = self.tx.send(Command::Wake);
    }

    pub fn close(&self, code: u16, reason: impl Into<String>) {
        let _ = self.tx.send(Command::Close(code, reason.into()));
    }
}

/// What the owner of a connection does with it. Calls run on the threads of heavy
/// requests, one at a time, so they may block.
pub trait Session: Send + 'static {
    fn on_connect(&mut self, _ws: &Sender) {}
    fn on_message(&mut self, ws: &Sender, message: Message);
    /// While it says so the session gets no messages and nothing is read from the client, except that it may have
    /// left, which [`Request::cancelled`] of its request knows. Asked often on an async thread, so it must not block.
    /// Whoever ends it calls [`Sender::wake`]. A client that has not taken what it was answered gets no more messages
    /// worked on either, without the session being asked.
    fn full(&self) -> bool {
        false
    }
    /// A close frame is about to be sent.
    fn on_close(&mut self, _ws: &Sender, _reason: &str) {}
    fn on_disconnect(&mut self) {}
}

/// The connected clients of a server.
#[derive(Clone, Default)]
pub struct Clients {
    next: Arc<AtomicU64>,
    senders: Arc<Mutex<HashMap<u64, Sender>>>,
}

impl Clients {
    /// Sends a text to every client. Messages over 4 MiB are refused.
    pub fn broadcast(&self, text: &str) -> bool {
        if text.len() > MAX_BROADCAST {
            tracing::error!("websocket broadcast too large: {} bytes", text.len());
            return false;
        }
        // compressing for every client is not for under the lock
        let senders: Vec<Sender> = {
            let senders = self.senders.lock().unwrap_or_else(|e| e.into_inner());
            senders.values().cloned().collect()
        };
        for sender in senders {
            sender.send(Message::Text(text.to_string()));
        }
        true
    }

    pub fn count(&self) -> usize {
        self.senders.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn insert(&self, sender: Sender) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut senders = self.senders.lock().unwrap_or_else(|e| e.into_inner());
        senders.insert(id, sender);
        id
    }

    fn remove(&self, id: u64) {
        let mut senders = self.senders.lock().unwrap_or_else(|e| e.into_inner());
        senders.remove(&id);
    }
}

/// An accepted handshake: the bytes of the 101 and the engine that takes over.
pub(crate) struct Accepted {
    pub response: Vec<u8>,
    engine: Engine,
    sender: Sender,
}

fn accept_key(key: &str) -> String {
    let mut input = format!("{key}{GUID}").into_bytes();
    // C hashes a 256 byte buffer
    input.truncate(255);
    base64::engine::general_purpose::STANDARD.encode(Sha1::digest(&input))
}

fn max_frame_size(query: &str) -> usize {
    let value: u64 = query
        .split_once("max_frame_size=")
        .map(|(_, v)| v.trim_start())
        .map_or(0, |v| {
            v.chars()
                .map_while(|c| c.to_digit(10))
                .fold(0u64, |n, d| n.saturating_mul(10).saturating_add(d.into()))
        });
    if value == 0 {
        DEFAULT_FRAME_SIZE
    } else {
        value.clamp(1024, MAX_FRAME_PARAM) as usize
    }
}

const MAX_FRAME_PARAM: u64 = 20 * 1024 * 1024;

/// The MCP preview key as old clients send it, in `?api_key=`.
fn query_has_preview_key(query: &str, handler: &dyn Handler) -> bool {
    query
        .split(['?', '&'])
        .filter_map(|pair| pair.split_once('='))
        .any(|(name, key)| {
            name == "api_key" && matches!(handler.bearer(key), Bearer::McpPreviewKey)
        })
}

/// `websocket_handle_handshake()`. On refusal `resp` holds the answer to send.
pub(crate) fn handshake(
    req: &mut Request,
    resp: &mut Response,
    handler: &dyn Handler,
) -> Option<Accepted> {
    crate::handler::ensure_authorization(req, handler);
    let refuse = |resp: &mut Response, code| {
        resp.code = code;
        None
    };
    let Some(key) = req.upgrade.key.as_deref().filter(|_| req.upgrade.websocket) else {
        return refuse(resp, 400);
    };
    let accept = accept_key(key);
    let preview_key = req.mcp_preview_key || query_has_preview_key(&req.query, handler);

    let header = req.upgrade.protocol.as_deref().map(Protocol::from_name);
    let url_protocol = header.is_none();
    let protocol = match header {
        Some(p) => p,
        None => req.path.strip_prefix('/').and_then(Protocol::from_name),
    };
    let Some(protocol) = protocol else {
        return refuse(resp, 400);
    };

    if protocol == Protocol::Mcp {
        if !req.acl.contains(Acl::MCP) {
            resp.denied_by_acl();
            return None;
        }
        if handler.bearer_protected() && !preview_key {
            resp.text(
                412,
                "MCP API key is required when bearer token protection is enabled",
            );
            return None;
        }
    } else if !req.acl.contains(Acl::DASHBOARD) {
        resp.denied_by_acl();
        return None;
    }

    let mut response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nServer: Netdata\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
    );
    if !url_protocol {
        response.push_str(&format!("Sec-WebSocket-Protocol: {}\r\n", protocol.name()));
    }
    let compression = req.upgrade.deflate.map(|offer| {
        let bits = |v: Option<u8>| v.filter(|b| *b != 0).unwrap_or(15);
        let options = Options {
            client_no_context_takeover: offer.client_no_context_takeover,
            client_window_bits: bits(offer.client_window_bits),
            server_window_bits: bits(offer.server_window_bits),
        };
        response.push_str("Sec-WebSocket-Extensions: permessage-deflate");
        if offer.client_no_context_takeover {
            response.push_str("; client_no_context_takeover");
        }
        if offer.server_no_context_takeover {
            response.push_str("; server_no_context_takeover");
        }
        if offer.server_window_bits.is_some() {
            response.push_str(&format!(
                "; server_max_window_bits={}",
                options.server_window_bits
            ));
        }
        if offer.client_window_bits.is_some() {
            response.push_str(&format!(
                "; client_max_window_bits={}",
                options.client_window_bits
            ));
        }
        response.push_str("\r\n");
        options
    });
    response.push_str("Sec-WebSocket-Version: 13\r\n\r\n");

    let limits = Limits {
        max_outbound_frame: max_frame_size(&req.query),
        // what a POST may bring; C allows 200 MiB to protocols that nothing serves
        max_inbound_message: MAX_REQUEST_SIZE,
    };
    // the preview key raises the identity of the session, not that of the logged request
    let session = if preview_key {
        let mut owner = req.clone();
        owner.auth = Auth {
            method: AuthMethod::God,
            role: Role::Admin,
            access: access::ALL,
            ..owner.auth
        };
        handler.websocket(&owner, protocol)
    } else {
        handler.websocket(req, protocol)
    };
    let (engine, sender) = Engine::new(compression, limits, session);
    resp.code = 101;
    Some(Accepted {
        response: response.into_bytes(),
        engine,
        sender,
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Timers {
    pub tick: Duration,
    pub ping_after: Duration,
    pub close_after: Duration,
    pub closing_wait: Duration,
}

impl Default for Timers {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(30),
            ping_after: Duration::from_secs(60),
            close_after: Duration::from_secs(1800),
            closing_wait: Duration::from_secs(5),
        }
    }
}

/// Where the callbacks of a session run, away from the async workers.
pub(crate) enum Callbacks {
    /// They take turns with the requests of the clients.
    Workers(Arc<Workers>, Key),
    /// The virtual time of tests stands still only for the threads of the runtime.
    #[cfg(test)]
    Runtime,
}

impl Callbacks {
    async fn run(
        &self,
        mut engine: Engine,
        work: impl FnOnce(&mut Engine) + Send + 'static,
    ) -> Option<Engine> {
        let work = move || {
            work(&mut engine);
            engine
        };
        match self {
            Self::Workers(workers, key) => workers.run(key, None, || false, work).await.ok(),
            #[cfg(test)]
            Self::Runtime => tokio::task::spawn_blocking(work).await.ok(),
        }
    }
}

/// Serves an upgraded connection until either side ends it. The 101 has already been written. `share` counts what
/// waits to be processed or written.
pub(crate) async fn serve<S>(
    stream: S,
    accepted: Accepted,
    clients: Clients,
    mut shutdown: watch::Receiver<bool>,
    timers: Timers,
    callbacks: Callbacks,
    share: Arc<Share>,
) where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let Accepted { engine, sender, .. } = accepted;
    let (mut reader, mut writer) = tokio::io::split(stream);
    if !engine.has_session() {
        let _ = writer.shutdown().await;
        return;
    }
    share.answers_many();
    let id = clients.insert(sender);
    let Some(mut engine) = callbacks.run(engine, Engine::connect).await else {
        clients.remove(id);
        return;
    };

    let mut buf = vec![0u8; 16 * 1024];
    // whether the client gets nothing more of what waits for it
    let mut lost = false;
    let mut unflushed = false;
    // until when what was read is worked on, once the client sends no more
    let mut ended: Option<Instant> = None;
    let mut activity = Instant::now();
    let mut tick = tokio::time::interval_at(activity + timers.tick, timers.tick);
    while !engine.remove {
        let pending = engine.sent < engine.out.len();
        tokio::select! {
            read = reader.read(&mut buf), if ended.is_none() && engine.reads() => match read {
                Ok(n @ 1..) => {
                    activity = Instant::now();
                    engine.push(&buf[..n]);
                    share.progress(n);
                }
                // it may still read what it is answered
                Ok(0) => ended = Some(Instant::now() + timers.closing_wait),
                Err(_) => break,
            },
            () = tokio::time::sleep_until(ended.unwrap_or(activity)), if ended.is_some() => {
                lost = true;
                break;
            }
            // Writing has no deadline: a slow client is dropped only when its backlog overflows, it goes quiet, or
            // others need the memory.
            written = async {
                if pending {
                    writer.write(&engine.out[engine.sent..]).await
                } else {
                    writer.flush().await.map(|()| 0)
                }
            }, if pending || unflushed => {
                match written {
                    Ok(n @ 1..) if pending => {
                        // who takes what it is owed is not idle, though its frames wait
                        if engine.behind() {
                            activity = Instant::now();
                        }
                        engine.advance(n);
                        share.progress(n);
                        unflushed = true;
                    }
                    Ok(_) if !pending => unflushed = false,
                    _ => {
                        lost = true;
                        break;
                    }
                }
            }
            Some(command) = engine.commands.recv() => engine.apply(command),
            _ = tick.tick() => {
                let idle = activity.elapsed();
                if engine.state == State::Open {
                    if idle > timers.close_after {
                        engine.close_and_wait(close_code::GOING_AWAY, "Timeout - no activity");
                    } else if idle > timers.ping_after {
                        engine.ping();
                    }
                } else if idle > timers.closing_wait {
                    break;
                }
            }
            () = share.evicted() => {
                lost = true;
                break;
            }
            () = stopped(&mut shutdown) => {
                engine.close_and_wait(close_code::GOING_AWAY, "Server shutting down");
                break;
            }
        }
        // most reads are a part of a message, or a ping
        if engine.needs_thread() {
            let Some(e) = callbacks.run(engine, Engine::process).await else {
                clients.remove(id);
                return;
            };
            engine = e;
        } else {
            engine.process();
        }
        if !share.hold(engine.held()) {
            tracing::warn!("websocket: no memory for the messages of a client, dropping it");
            lost = true;
            break;
        }
        // the client is watched while something of it waits here
        if engine.held() > 0 {
            share.progress(0);
        } else if !share.complete() {
            lost = true;
            break;
        }
        // all that was read is worked on
        if ended.is_some() && !engine.full() {
            break;
        }
    }

    clients.remove(id);
    // the end waits for a thread, behind what others ask: what nobody gets must not wait with it
    lost |= engine.overflowed;
    if lost {
        engine.discard();
        share.charge(0);
    }
    // a client that closed gets all of its answers, anyone else what goes out at once
    let at_once = Duration::from_millis(100);
    let limit = match ended {
        _ if engine.state == State::ClosingClient => timers.closing_wait,
        Some(end) => end.saturating_duration_since(Instant::now()).max(at_once),
        None => at_once,
    };
    if let Some(engine) = callbacks.run(engine, Engine::disconnect).await
        && !lost
    {
        flush(&mut writer, &engine.out[engine.sent..], limit).await;
    }
    let _ = tokio::time::timeout(Duration::from_millis(100), writer.shutdown()).await;
}

/// Completes when the server is stopping.
pub(crate) async fn stopped(stop: &mut watch::Receiver<bool>) {
    // the guard of the value must not outlive this function
    let _ = stop.wait_for(|stop| *stop).await;
}

/// The last write of a connection.
async fn flush<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8], limit: Duration) {
    let write = async {
        writer.write_all(bytes).await?;
        writer.flush().await
    };
    let _ = tokio::time::timeout(limit, write).await;
}
