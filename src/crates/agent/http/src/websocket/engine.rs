//! The protocol state machine of one connection, without I/O. Follows `websocket-receive.c`,
//! `websocket-message.c` and `websocket-send.c`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::compression::{Compressor, Decompressor, InflateFailure, Options};
use super::{Command, Message, Sender, Session, close_code};
use crate::request::MAX_REQUEST_SIZE;

/// The largest frame accepted, headers included.
const MAX_FRAME: usize = 20 * 1024 * 1024;
/// A client with this many unsent bytes is dropped: the size of the C output buffer.
pub(crate) const MAX_BACKLOG: usize = 20 * 1024 * 1024;
/// With this many unsent bytes the client is behind: the session gets no more messages. A buffer keeps no more than this
/// once it is empty, as no share counts what it keeps.
const BEHIND: usize = 64 * 1024;
/// How much is still read from a client that is behind, so that one that sends all before it reads is not stuck.
const READ_AHEAD: usize = MAX_REQUEST_SIZE;

const CONTINUATION: u8 = 0;
const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Open,
    /// We sent the close frame.
    ClosingServer,
    /// The client did, and we answered.
    ClosingClient,
    Closed,
}

struct Frame {
    fin: bool,
    rsv1: bool,
    rsv23: u8,
    opcode: u8,
    mask: Option<[u8; 4]>,
    header: usize,
    payload: u64,
}

fn parse_header(buf: &[u8]) -> Option<Frame> {
    let [b0, b1, ..] = *buf else { return None };
    let mut header = 2;
    let payload = match b1 & 0x7f {
        126 => {
            header = 4;
            u64::from(u16::from_be_bytes(buf.get(2..4)?.try_into().ok()?))
        }
        127 => {
            header = 10;
            u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?)
        }
        n => u64::from(n),
    };
    let mask = if b1 & 0x80 != 0 {
        let key: [u8; 4] = buf.get(header..header + 4)?.try_into().ok()?;
        header += 4;
        Some(key)
    } else {
        None
    };
    Some(Frame {
        fin: b0 & 0x80 != 0,
        rsv1: b0 & 0x40 != 0,
        rsv23: b0 & 0x30,
        opcode: b0 & 0x0f,
        mask,
        header,
        payload,
    })
}

fn append_unmasked(out: &mut Vec<u8>, payload: &[u8], mask: Option<[u8; 4]>) {
    let start = out.len();
    out.extend_from_slice(payload);
    if let Some(key) = mask {
        for (byte, k) in out[start..].iter_mut().zip(key.iter().cycle()) {
            *byte ^= k;
        }
    }
}

/// A server frame: never masked.
fn push_frame(out: &mut Vec<u8>, opcode: u8, fin: bool, compressed: bool, payload: &[u8]) {
    out.push(u8::from(fin) << 7 | u8::from(compressed) << 6 | opcode);
    match payload.len() {
        n @ 0..126 => out.push(n as u8),
        n @ 126..=0xffff => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
}

/// What senders share with the connection. Messages are framed and compressed as they are sent,
/// so the backlog counts the bytes that go on the wire, as in the C output buffer.
pub(crate) struct Outbound {
    compressor: Option<Mutex<Compressor>>,
    max_frame: usize,
    /// Frame bytes on their way to the connection.
    queued: AtomicUsize,
    /// Bytes the connection has not written yet.
    buffered: AtomicUsize,
}

impl Outbound {
    /// The frames of one message, or `None` when they do not fit in the backlog.
    pub fn encode(&self, message: &Message) -> Option<Vec<u8>> {
        let (opcode, payload) = match message {
            Message::Text(t) => (TEXT, t.as_bytes()),
            Message::Binary(b) => (BINARY, b.as_slice()),
        };
        let compressed = self.compressor.as_ref().and_then(|c| {
            c.lock()
                .unwrap_or_else(|e| e.into_inner())
                .compress(payload)
        });
        let (data, compressed) = match &compressed {
            Some(c) => (c.as_slice(), true),
            None => (payload, false),
        };
        // do not copy what cannot fit anyway
        if data.len() >= MAX_BACKLOG {
            return None;
        }
        let mut frames = Vec::with_capacity(data.len() + 16);
        let count = data.len().div_ceil(self.max_frame).max(1);
        for i in 0..count {
            let start = i * self.max_frame;
            let end = data.len().min(start + self.max_frame);
            push_frame(
                &mut frames,
                if i == 0 { opcode } else { CONTINUATION },
                i + 1 == count,
                compressed && i == 0,
                &data[start..end],
            );
        }
        let queued = self.queued.fetch_add(frames.len(), Ordering::Relaxed);
        if queued + self.buffered.load(Ordering::Relaxed) + frames.len() >= MAX_BACKLOG {
            self.queued.fetch_sub(frames.len(), Ordering::Relaxed);
            return None;
        }
        Some(frames)
    }
}

pub(crate) struct Limits {
    pub max_outbound_frame: usize,
    pub max_inbound_message: usize,
}

pub(crate) struct Engine {
    pub state: State,
    /// The connection is to be closed once `out` has been written.
    pub remove: bool,
    /// The client did not keep up.
    pub overflowed: bool,
    /// The first `sent` bytes of `out` have been written.
    pub out: Vec<u8>,
    pub sent: usize,
    input: Vec<u8>,
    message: Vec<u8>,
    opcode: u8,
    compressed: bool,
    in_fragments: bool,
    decompressor: Option<Decompressor>,
    limits: Limits,
    session: Option<Box<dyn Session>>,
    sender: Sender,
    /// The next thing another part of the program wants to send.
    pub commands: mpsc::UnboundedReceiver<Command>,
}

impl Engine {
    pub fn new(
        compression: Option<Options>,
        limits: Limits,
        session: Option<Box<dyn Session>>,
    ) -> (Self, Sender) {
        let (tx, commands) = mpsc::unbounded_channel();
        let outbound = Arc::new(Outbound {
            compressor: compression.and_then(Compressor::new).map(Mutex::new),
            max_frame: limits.max_outbound_frame,
            queued: AtomicUsize::new(0),
            buffered: AtomicUsize::new(0),
        });
        let sender = Sender { tx, outbound };
        let engine = Engine {
            state: State::Open,
            remove: false,
            overflowed: false,
            out: Vec::new(),
            sent: 0,
            input: Vec::new(),
            message: Vec::new(),
            opcode: 0,
            compressed: false,
            in_fragments: false,
            decompressor: compression.map(Decompressor::new),
            limits,
            session,
            sender: sender.clone(),
            commands,
        };
        (engine, sender)
    }

    pub fn connect(&mut self) {
        if let Some(session) = &mut self.session {
            session.on_connect(&self.sender);
        }
        self.drain();
    }

    pub fn apply(&mut self, command: Command) {
        match command {
            Command::Data(frames) => self.push_data(&frames),
            Command::Close(code, reason) => self.close_and_wait(code, &reason),
            Command::Overflow => self.overflow(),
            Command::Wake => {}
        }
        self.limit_backlog();
    }

    fn drain(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            self.apply(command);
        }
    }

    /// Data frames made by a sender; nothing follows a close frame.
    fn push_data(&mut self, frames: &[u8]) {
        if self.state == State::Open {
            self.out.extend_from_slice(frames);
        }
        // a sender in between sees too little rather than the bytes twice
        let outbound = &self.sender.outbound;
        outbound.queued.fetch_sub(frames.len(), Ordering::Relaxed);
        self.publish();
    }

    /// Tells the senders how much is waiting to be written.
    fn publish(&self) {
        let unsent = self.out.len() - self.sent;
        self.sender
            .outbound
            .buffered
            .store(unsent, Ordering::Relaxed);
    }

    /// `n` more bytes of `out` have been written.
    pub fn advance(&mut self, n: usize) {
        self.sent += n;
        if self.sent >= self.out.len() / 2 {
            self.out.drain(..self.sent);
            self.sent = 0;
        }
        if self.out.is_empty() {
            self.out.shrink_to(BEHIND);
        }
        self.publish();
    }

    /// Frees what waits for a client that gets nothing of it any more.
    pub fn discard(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Data(frames) = command {
                let queued = &self.sender.outbound.queued;
                queued.fetch_sub(frames.len(), Ordering::Relaxed);
            }
        }
        (self.out, self.sent) = (Vec::new(), 0);
        self.input = Vec::new();
        self.message = Vec::new();
        self.publish();
    }

    /// The client is not keeping up.
    fn overflow(&mut self) {
        if !self.remove {
            tracing::warn!("websocket: too much outgoing data, dropping the client");
            self.remove = true;
            self.overflowed = true;
        }
    }

    fn limit_backlog(&mut self) {
        self.publish();
        if self.out.len() - self.sent >= MAX_BACKLOG {
            self.overflow();
        }
    }

    pub fn ping(&mut self) {
        if self.state == State::Open {
            push_frame(&mut self.out, PING, true, false, &[]);
        }
    }

    /// Sends the close frame unless one is already on its way. The session sees the reason first
    /// and may still send.
    pub fn send_close(&mut self, mut code: u16, mut reason: &str) {
        if self.state != State::Open {
            return;
        }
        if !close_code::is_valid(code) {
            (code, reason) = (close_code::PROTOCOL_ERROR, "Invalid close code");
        }
        if let Some(session) = &mut self.session {
            session.on_close(&self.sender, reason);
        }
        // whatever on_close queued goes out before the close frame
        while let Ok(command) = self.commands.try_recv() {
            if let Command::Data(frames) = command {
                self.push_data(&frames);
            }
        }
        let mut payload = code.to_be_bytes().to_vec();
        payload.extend_from_slice(&reason.as_bytes()[..reason.len().min(123)]);
        push_frame(&mut self.out, CLOSE, true, false, &payload);
    }

    /// A close that we start: afterwards only control frames are honoured.
    pub fn close_and_wait(&mut self, code: u16, reason: &str) {
        self.send_close(code, reason);
        if self.state == State::Open {
            self.state = State::ClosingServer;
        }
    }

    fn exception(&mut self, code: u16, reason: &str) {
        tracing::debug!("websocket: {reason} ({code})");
        self.close_and_wait(code, reason);
        if matches!(
            code,
            close_code::PROTOCOL_ERROR | close_code::POLICY_VIOLATION | close_code::INVALID_PAYLOAD
        ) {
            self.remove = true;
        }
    }

    /// A broken frame also ends the connection.
    fn frame_error(&mut self, code: u16, reason: &str) {
        self.exception(code, reason);
        self.remove = true;
    }

    /// Bytes that wait to be processed or written.
    pub fn held(&self) -> usize {
        self.input.len() + self.message.len() + self.out.len() - self.sent
    }

    /// Takes received bytes, for [`Engine::process`].
    pub fn push(&mut self, bytes: &[u8]) {
        self.input.extend_from_slice(bytes);
    }

    /// Whether processing may call the session. Everything can but a part of a frame that is not too large, and pings.
    pub fn needs_thread(&self) -> bool {
        if self.remove || self.full() {
            return false;
        }
        let mut rest = self.input.as_slice();
        while let Some(frame) = parse_header(rest) {
            if self.oversized(&frame).is_some() {
                return true;
            }
            let Some(next) = rest.get(frame.header + frame.payload as usize..) else {
                return false;
            };
            let plain = frame.fin && !frame.rsv1 && frame.rsv23 == 0 && frame.payload <= 125;
            if !plain || !matches!(frame.opcode, PING | PONG) {
                return true;
            }
            rest = next;
        }
        false
    }

    /// No messages for now: the session says so, or the client has not taken what it was answered.
    pub fn full(&self) -> bool {
        self.behind() || self.session_full()
    }

    fn session_full(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.full())
    }

    pub fn behind(&self) -> bool {
        self.out.len() - self.sent >= BEHIND
    }

    /// Whether more is to be read from the client.
    pub fn reads(&self) -> bool {
        !self.session_full() && (!self.behind() || self.input.len() < READ_AHEAD)
    }

    /// Processes the frames that are complete, as long as the session takes them.
    pub fn process(&mut self) {
        let input = std::mem::take(&mut self.input);
        let mut at = 0;
        while !self.remove && !self.full() {
            let Some(used) = self.frame(&input[at..]) else {
                break;
            };
            at += used;
        }
        self.input = input;
        self.input.drain(..at);
        if self.input.is_empty() {
            self.input.shrink_to(BEHIND);
        }
        // pongs pile up too
        self.limit_backlog();
    }

    /// Why a frame is refused from its header, before its payload is kept.
    fn oversized(&self, frame: &Frame) -> Option<&'static str> {
        if frame.payload > MAX_FRAME as u64
            || frame.header as u64 + frame.payload >= MAX_FRAME as u64
        {
            return Some("Frame too large");
        }
        if !matches!(frame.opcode, CONTINUATION | TEXT | BINARY) {
            return None;
        }
        let (so_far, compressed) = if frame.opcode == CONTINUATION {
            (self.message.len(), self.compressed)
        } else {
            (0, frame.rsv1)
        };
        let mut limit = self.limits.max_inbound_message;
        if compressed {
            // deflate can grow incompressible data a little
            limit += limit / 16;
        }
        (so_far + frame.payload as usize > limit).then_some("Message too large")
    }

    /// Consumes one frame; `None` when more bytes are needed or the connection is done.
    fn frame(&mut self, buf: &[u8]) -> Option<usize> {
        let frame = parse_header(buf)?;
        if let Some(reason) = self.oversized(&frame) {
            self.frame_error(close_code::MESSAGE_TOO_BIG, reason);
            return None;
        }
        let payload_len = frame.payload as usize;
        let total = frame.header + payload_len;
        let payload = buf.get(frame.header..total)?;

        if frame.rsv23 != 0 || (frame.rsv1 && self.decompressor.is_none()) {
            let reason = if frame.rsv23 & 0x20 != 0 {
                "RSV2 bit set"
            } else if frame.rsv23 != 0 {
                "RSV3 bit set"
            } else {
                "RSV1 bit set without compression"
            };
            self.frame_error(close_code::PROTOCOL_ERROR, reason);
            return None;
        }

        let control = frame.opcode & 0x08 != 0;
        match self.state {
            State::Open => {}
            State::ClosingServer if control => {}
            _ => return Some(total),
        }

        let invalid = match frame.opcode {
            CONTINUATION if self.in_fragments && frame.rsv1 => {
                Some("RSV1 bit set on continuation frame")
            }
            CONTINUATION if !self.in_fragments => Some("Continuation frame without initial frame"),
            TEXT | BINARY if self.in_fragments => Some("New data frame during fragmented message"),
            CLOSE | PING | PONG if !frame.fin => Some("Fragmented control frame"),
            CLOSE | PING | PONG if payload_len > 125 => Some("Control frame payload too large"),
            CONTINUATION | TEXT | BINARY | CLOSE | PING | PONG => None,
            _ => Some("Unknown opcode"),
        };
        if let Some(reason) = invalid {
            self.frame_error(close_code::PROTOCOL_ERROR, reason);
            return None;
        }

        if control {
            let mut data = Vec::with_capacity(payload_len);
            append_unmasked(&mut data, payload, frame.mask);
            self.control(frame.opcode, &data);
            return Some(total);
        }

        if frame.opcode != CONTINUATION {
            self.message.clear();
            self.opcode = frame.opcode;
            self.compressed = frame.rsv1;
        }
        append_unmasked(&mut self.message, payload, frame.mask);
        self.in_fragments = !frame.fin;
        if frame.fin {
            self.message_ready();
        }
        Some(total)
    }

    fn control(&mut self, opcode: u8, data: &[u8]) {
        match opcode {
            CLOSE => self.close_received(data),
            PING if matches!(self.state, State::Open | State::ClosingServer) => {
                push_frame(&mut self.out, PONG, true, false, data);
            }
            _ => {}
        }
    }

    fn close_received(&mut self, data: &[u8]) {
        let mut code = close_code::NORMAL;
        let mut reason = String::new();
        if data.len() == 1 {
            self.exception(close_code::PROTOCOL_ERROR, "Invalid payload length");
            return;
        }
        if let [high, low, rest @ ..] = data {
            code = u16::from_be_bytes([*high, *low]);
            if !close_code::is_valid(code) {
                self.exception(close_code::PROTOCOL_ERROR, "Invalid close code");
                return;
            }
            match std::str::from_utf8(rest) {
                Ok(text) => reason = text.split('\0').next().unwrap_or_default().to_string(),
                Err(_) => {
                    code = close_code::INVALID_PAYLOAD;
                    reason = "Invalid UTF-8 in close reason".into();
                }
            }
        }
        if self.state == State::Open {
            self.send_close(code, &reason);
            self.state = State::ClosingClient;
        } else {
            self.state = State::Closed;
        }
        self.remove = true;
    }

    fn message_ready(&mut self) {
        let mut data = std::mem::take(&mut self.message);
        if self.compressed {
            let limit = self.limits.max_inbound_message;
            let Some(decompressor) = &mut self.decompressor else {
                return;
            };
            data = match decompressor.decompress(&data, limit) {
                Ok(data) => data,
                Err(InflateFailure::TooLarge) => {
                    self.exception(close_code::MESSAGE_TOO_BIG, "Message too large");
                    return;
                }
                Err(InflateFailure::Corrupt) => {
                    self.exception(close_code::INTERNAL_ERROR, "Decompression failed");
                    return;
                }
            };
        }
        let message = if self.opcode == TEXT {
            match String::from_utf8(data) {
                Ok(text) => Message::Text(text),
                Err(_) => {
                    self.exception(
                        close_code::INVALID_PAYLOAD,
                        "Invalid UTF-8 data in text message",
                    );
                    return;
                }
            }
        } else {
            Message::Binary(data)
        };
        if let Some(session) = &mut self.session {
            session.on_message(&self.sender, message);
        }
        self.drain();
    }

    /// The connection is going away, whatever the reason.
    pub fn disconnect(&mut self) {
        if let Some(session) = &mut self.session {
            session.on_disconnect();
        }
        self.send_close(close_code::NORMAL, "Connection closed by server");
        self.state = State::Closed;
        self.session = None;
    }

    pub fn has_session(&self) -> bool {
        self.session.is_some()
    }
}
