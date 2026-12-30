// SPDX-License-Identifier: GPL-3.0-or-later
//! The task of one child. It reads, stores, and sends what waits for the child; [`Attached`] is its hold on the host, and
//! dropping that is the only way a connection ends.

use std::{
    io,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use nd_functions::Remote;
use nd_http::Connection;
use nd_ingest::{Child, Outcome, Replication, Session};
use nd_log::msgid;
use nd_model::{ChartFlags, Host};
use nd_plugin_proto::LineBuffer;
use nd_stream_proto::{
    COMPRESSION_MAX_CHUNK, Capabilities,
    compression::StreamDecoder,
    conf::{HealthMode, ReceiverConf},
    handshake::HandshakeReason,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, WriteHalf},
    time::{Instant, MissedTickBehavior, interval, timeout},
};

use super::{
    Shared,
    daemon::Departure,
    gate::Turn,
    live::{ChildLink, Live, Received},
    outbox::Outbox,
    outward::ChildOutward,
    socket, wall_seconds,
};
use crate::Link;

const REPLY_LIMIT: Duration = Duration::from_secs(60);
/// How often the number of replicating charts is counted anew.
const COUNT_EVERY: Duration = Duration::from_secs(60);
/// When nothing can be sent any more, what the child sent before is still read, but not for longer.
const READ_AFTER_WRITE_FAILED: Duration = Duration::from_secs(5);
/// The longest that Cloud is not told of a child that left.
const TELL_CLOUD_LIMIT_MS: u64 = 30_000;

/// The hold of a child on its host.
pub(super) struct Attached {
    pub shared: Arc<Shared>,
    pub host: Arc<Host>,
    pub link: Arc<Link>,
    pub received: Arc<Received>,
    pub live: Arc<Live>,
    pub remote: Arc<Remote<ChildLink>>,
    pub conf: ReceiverConf,
    /// Seconds between samples, as the child announced it.
    pub handshake_interval: Option<u32>,
    /// None until the child may send.
    pub session: Option<Session<ChildOutward>>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        // the task was dropped, or it panicked
        let is_panic = std::thread::panicking();
        if is_panic {
            tracing::error!(
                host = %self.host.info().hostname,
                "the connection of a child stopped by a bug: it can connect again"
            );
        }
        self.live.end(if is_panic {
            HandshakeReason::INTERNAL_ERROR
        } else {
            HandshakeReason::SHUTDOWN
        });
        let reason = self.live.reason();
        let turn = self.received.turn.lock();
        self.live.outbox.close();
        let refused = self.session.take().map(Session::close);
        self.remote.close();
        let restart = self
            .link
            .path(|path| path.reboot_time_ms(self.host.machine_guid));
        let restart = restart.min(TELL_CLOUD_LIMIT_MS) * 5 / 4;
        // a parent further up is told that the child left, not why
        self.shared
            .sender
            .stop(&self.host, HandshakeReason::RECEIVER_LEFT);
        self.link.path(|path| path.clear());
        let now = wall_seconds();
        self.host.detach(self.live.attachment, now);

        let received = &self.received;
        received.reason.store(reason.0, Relaxed);
        let (bytes_in, bytes_out) = (
            self.live.bytes_in.load(Relaxed),
            self.live.bytes_out.load(Relaxed),
        );
        {
            let mut current = received.current.lock();
            received.bytes_in.fetch_add(bytes_in, Relaxed);
            received.bytes_out.fetch_add(bytes_out, Relaxed);
            *received.refused.lock() += refused.unwrap_or_default();
            *current = None;
        }
        self.shared.reasons.count(reason);
        let departure = Departure {
            reason,
            stop_health: self.conf.health != HealthMode::Disabled,
            tell_cloud_after: Duration::from_millis(restart.min(TELL_CLOUD_LIMIT_MS)),
        };
        self.shared.daemon.disconnected(&self.host, departure);
        self.shared.remove(&self.live);
        self.shared.count_children();
        tracing::warn!(
            msg_id = msgid::STREAMING_FROM_CHILD,
            node = %self.host.info().hostname,
            peer = self.live.peer,
            reason = reason.name(),
            bytes_in,
            bytes_out,
            connected_s = now - self.live.since,
            idle_s = self.live.idle().as_secs(),
            "a child is disconnected"
        );
        drop(turn);
        self.live.set_gone();
    }
}

pub(super) async fn run(mut attached: Attached, connection: Connection, reply: String) {
    let reason = serve(&mut attached, connection, &reply).await;
    // The first reason counts, so one that somebody gave to stop this connection stays.
    attached.live.end(reason);
    // it waits for the work of others on the host
    tokio::task::block_in_place(|| drop(attached));
}

async fn serve(
    attached: &mut Attached,
    mut connection: Connection,
    reply: &str,
) -> HandshakeReason {
    let live = attached.live.clone();
    let shared = attached.shared.clone();
    if let Some(ends) = socket::ends(&connection) {
        let _ = live.ends.set(ends);
    }
    let mut keepalive = attached.keepalive();
    attached.set_keepalive(&connection, keepalive);

    let answer = async {
        connection.write_all(reply.as_bytes()).await?;
        connection.flush().await
    };
    let answered = tokio::select! {
        () = live.stop.cancelled() => return live.reason(),
        answered = timeout(REPLY_LIMIT, answer) => answered,
    };
    match answered {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return HandshakeReason::SOCKET_WRITE_FAILED,
        Err(_) => return HandshakeReason::SEND_TIMEOUT,
    }
    live.bytes_out.fetch_add(reply.len() as u64, Relaxed);
    let turn = tokio::select! {
        () = live.stop.cancelled() => return live.reason(),
        turn = shared.gate.enter() => turn,
    };
    live.has_started.store(true, Relaxed);
    // the wait does not count
    live.touch();
    let Ok(mut input) = Input::new(live.capabilities) else {
        return HandshakeReason::DECOMPRESSION_FAILED;
    };
    attached.open_session();
    shared.send_node_id(&attached.host);

    let mut feeder = Feeder {
        lines: LineBuffer::new(),
        reply: Vec::new(),
        turn,
        progress: Instant::now(),
        counted: Instant::now(),
    };
    let mut tick = interval(shared.times.check);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut is_introduced = false;
    let (mut reader, writer) = tokio::io::split(connection);
    let mut writer = Writer::new(writer);
    loop {
        tokio::select! {
            // stopping first, then what the child waits for
            biased;
            () = live.stop.cancelled() => return live.reason(),
            _ = tick.tick() => {
                if let Err(reason) = attached.check(&mut feeder, &writer) {
                    return reason;
                }
                let wanted = attached.keepalive();
                if wanted != keepalive {
                    keepalive = wanted;
                    // the two halves are one connection again for a moment
                    let connection = reader.unsplit(writer.half);
                    attached.set_keepalive(&connection, keepalive);
                    let half;
                    (reader, half) = tokio::io::split(connection);
                    writer.half = half;
                }
            }
            // A child takes the answer to its request with one read, and nothing may follow it in there. It has read
            // the answer when it begins to send.
            sent = writer.step(&live.outbox), if is_introduced && writer.failed.is_none() => match sent {
                Ok(0) => {}
                Ok(bytes) => {
                    live.bytes_out.fetch_add(bytes as u64, Relaxed);
                    live.touch();
                }
                // It may have sent a lot before it closed: that is still there to be read.
                Err(_) => writer.failed = Some(Instant::now()),
            },
            read = reader.read(input.spare()) => match read {
                Ok(0) => return HandshakeReason::CLOSED_BY_REMOTE,
                Ok(bytes) => {
                    is_introduced = true;
                    live.bytes_in.fetch_add(bytes as u64, Relaxed);
                    live.touch();
                    if let Err(reason) = attached.take(&mut feeder, &mut input, bytes).await {
                        return reason;
                    }
                }
                Err(error) => return read_failure(&error),
            },
        }
    }
}

fn read_failure(error: &io::Error) -> HandshakeReason {
    match error.kind() {
        // a peer that ends TLS without saying so, which most do
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset => {
            HandshakeReason::CLOSED_BY_REMOTE
        }
        // the kernel got no answer from the machine of the child
        io::ErrorKind::TimedOut => HandshakeReason::SOCKET_ERROR,
        _ => HandshakeReason::SOCKET_READ_FAILED,
    }
}

enum Input {
    Plain { buffer: Box<[u8]>, filled: usize },
    Compressed(StreamDecoder),
}

impl Input {
    fn new(
        capabilities: Capabilities,
    ) -> Result<Self, nd_stream_proto::compression::CompressionError> {
        Ok(StreamDecoder::new(capabilities)?.map_or_else(
            || Self::Plain {
                buffer: vec![0; COMPRESSION_MAX_CHUNK].into(),
                filled: 0,
            },
            Self::Compressed,
        ))
    }
    fn spare(&mut self) -> &mut [u8] {
        match self {
            Self::Plain { buffer, .. } => buffer,
            Self::Compressed(decoder) => decoder.spare(),
        }
    }
    fn filled(&mut self, bytes: usize) {
        match self {
            Self::Plain { filled, .. } => *filled = bytes,
            Self::Compressed(decoder) => decoder.filled(bytes),
        }
    }
    /// The next piece of plain text.
    fn next(&mut self) -> Result<Option<&[u8]>, HandshakeReason> {
        match self {
            Self::Plain { buffer, filled } => {
                let text = buffer.get(..std::mem::take(filled)).unwrap_or_default();
                Ok((!text.is_empty()).then_some(text))
            }
            Self::Compressed(decoder) => decoder.next_message().map_err(|error| {
                tracing::error!("a child sends what cannot be decompressed: {error}");
                HandshakeReason::DECOMPRESSION_FAILED
            }),
        }
    }
}

/// What goes to the child.
struct Writer {
    half: WriteHalf<Connection>,
    text: Vec<u8>,
    written: usize,
    is_flushed: bool,
    failed: Option<Instant>,
}

impl Writer {
    fn new(half: WriteHalf<Connection>) -> Self {
        Self {
            half,
            text: Vec::new(),
            written: 0,
            is_flushed: true,
            failed: None,
        }
    }
    /// Waits for something to send and sends some of it. Nothing is lost or sent twice when it is dropped while it waits.
    async fn step(&mut self, outbox: &Outbox) -> io::Result<usize> {
        if self.written == self.text.len() && self.is_flushed {
            self.text = outbox.take().await;
            self.written = 0;
        }
        let rest = self.text.get(self.written..).unwrap_or_default();
        if rest.is_empty() {
            self.half.flush().await?;
            self.is_flushed = true;
            return Ok(0);
        }
        let bytes = self.half.write(rest).await?;
        if bytes == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.written += bytes;
        self.is_flushed = false;
        Ok(bytes)
    }
}

/// The way of the lines into the session.
struct Feeder {
    lines: LineBuffer,
    reply: Vec<u8>,
    turn: Turn,
    /// The last answer to a request for history.
    progress: Instant,
    counted: Instant,
}

impl Attached {
    fn open_session(&mut self) {
        let has = |capability| self.live.has(capability);
        let replication = &self.conf.replication;
        let child = Child {
            update_every: u32::try_from(self.conf.update_every).unwrap_or(1).max(1),
            float_baseline: has(Capabilities::FLOAT_BASELINE),
            ml_models: has(Capabilities::ML_MODELS),
            replication: Replication {
                enabled: replication.enabled,
                period: replication.period,
                step: replication.step,
            },
        };
        let out = ChildOutward {
            shared: self.shared.clone(),
            link: self.link.clone(),
            remote: self.remote.clone(),
        };
        let hosts = self.shared.hosts.clone();
        self.session = Some(Session::child(hosts, self.host.clone(), child, out));
    }

    /// Stores what was read.
    async fn take(
        &mut self,
        feeder: &mut Feeder,
        input: &mut Input,
        bytes: usize,
    ) -> Result<(), HandshakeReason> {
        input.filled(bytes);
        while let Some(text) = input.next()? {
            let mut text = text;
            loop {
                match feeder.lines.next_line(&mut text) {
                    Ok(Some(line)) => {
                        let session = self.session.as_mut();
                        let session = session.ok_or(HandshakeReason::INTERNAL_ERROR)?;
                        feed(
                            &self.live,
                            session,
                            line,
                            &mut feeder.reply,
                            &mut feeder.turn,
                            &mut feeder.progress,
                        )
                        .map_err(|why| {
                            tracing::error!(host = %self.host.info().hostname, "disconnecting a child: {why}");
                            HandshakeReason::PARSER_FAILED
                        })?;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        tracing::error!(host = %self.host.info().hostname, "disconnecting a child: {error}");
                        return Err(HandshakeReason::PARSER_FAILED);
                    }
                }
            }
            // for those who look; the end of the connection has the last count
            if let Some(session) = &self.session {
                *self.live.refused.lock() = session.refused();
            }
            if !feeder.reply.is_empty() {
                self.live.send(&feeder.reply);
                feeder.reply.clear();
            }
            if self.live.stop.is_cancelled() {
                return Err(self.live.reason());
            }
            // a few bytes can become a lot of text, and others wait for this thread
            tokio::task::consume_budget().await;
        }
        Ok(())
    }

    fn interval(&self) -> Option<u32> {
        self.host.shortest_interval().or(self.handshake_interval)
    }
    fn keepalive(&self) -> Option<u32> {
        socket::keepalive_idle(self.conf.keepalive, self.interval())
    }
    fn set_keepalive(&self, connection: &Connection, idle: Option<u32>) {
        // a local socket has none
        if self.live.ends.get().is_some()
            && let Err(error) = socket::set_keepalive(connection, idle)
        {
            tracing::warn!(host = %self.host.info().hostname, "cannot set the TCP keepalive: {error}");
        }
    }

    /// Whether the connection still works.
    fn check(&self, feeder: &mut Feeder, writer: &Writer) -> Result<(), HandshakeReason> {
        feeder.turn.check();
        if writer
            .failed
            .is_some_and(|since| since.elapsed() > READ_AFTER_WRITE_FAILED)
        {
            return Err(HandshakeReason::SOCKET_WRITE_FAILED);
        }
        let replication = &self.live.replication;
        if replication.is_running() {
            let is_stalled = feeder.progress.elapsed() > self.shared.times.replication;
            if is_stalled || feeder.counted.elapsed() > COUNT_EVERY {
                feeder.counted = Instant::now();
                replication.correct(replicating_charts(&self.host));
            }
            if is_stalled && replication.is_running() {
                return Err(HandshakeReason::REPLICATION_STALLED);
            }
            return Ok(());
        }
        let intervals = Duration::from_secs(u64::from(self.interval().unwrap_or(0)) * 2);
        if self.live.idle() > self.shared.times.idle.max(intervals) {
            return Err(HandshakeReason::TIMEOUT);
        }
        Ok(())
    }
}

fn replicating_charts(host: &Host) -> u32 {
    let charts = host.charts();
    let is_replicating = |chart: &&Arc<nd_model::Chart>| {
        let flags = chart.flags();
        flags.contains(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS)
            && !flags.contains(ChartFlags::OBSOLETE)
    };
    u32::try_from(charts.iter().filter(is_replicating).count()).unwrap_or(u32::MAX)
}

/// Applies one line and counts what it means for replication.
fn feed(
    live: &Live,
    session: &mut Session<ChildOutward>,
    line: &[u8],
    reply: &mut Vec<u8>,
    turn: &mut Turn,
    progress: &mut Instant,
) -> Result<(), nd_ingest::Stop> {
    let outcome = session.feed(line, reply)?;
    let replication = &live.replication;
    let is_asked = match outcome {
        Outcome::Nothing => return Ok(()),
        Outcome::Defined { asked } => {
            turn.defined();
            if asked {
                replication.begin();
            }
            asked
        }
        Outcome::Answered { asked } => {
            replication.answers.fetch_add(1, Relaxed);
            if !asked {
                replication.finish();
            }
            asked
        }
    };
    *progress = Instant::now();
    if is_asked {
        replication.requests.fetch_add(1, Relaxed);
    }
    Ok(())
}
