// SPDX-License-Identifier: GPL-3.0-or-later
//! The task of a host that is sent: it finds a parent, connects, and carries the buffer to the socket. It holds no thread
//! while it waits, so a proxy can send thousands of hosts.

use std::{
    io,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use nd_log::msgid;
use nd_model::{Host, LabelSource};
use nd_stream_proto::{
    Capabilities,
    compression::{CompressionAlgorithm, StreamEncoder},
    handshake::{ChildRequest, HandshakeReason, parse_reply},
};
use nd_sys::since_boot;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout, timeout_at},
};
use tracing::Instrument as _;

use super::{
    Shared,
    commands::{Commands, replication_steps},
    connect::{Connection, Stream},
    host::{HostStream, Session},
    outbox::{ByTraffic, Chunk},
    parents::Place,
    probe,
    sending::{Facts, Run, Step},
};
use crate::system;
use nd_base::unless_panicked;

/// For each step of asking a parent what it has.
const PROBE_LIMIT: Duration = Duration::from_secs(5);
/// Parents let new children wait for some seconds.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(60);
/// For the rest of a reply that began.
const REPLY_LIMIT: Duration = Duration::from_secs(5);
/// Nothing marks the end of a reply. One that makes sense ends when nothing follows for so long.
const REPLY_ENDS: Duration = Duration::from_millis(200);
const REPLY_MAX: usize = 4095;
/// Replication without any progress for so long is broken.
const REPLICATION_LIMIT: Duration = Duration::from_secs(600);
/// Compressed in one go, before other tasks get their turn.
const SLICE: usize = 64 * 1024;
/// An empty buffer that is larger gives its memory back.
const KEEP: usize = 256 * 1024;
/// How often to look whether the connection still works.
const CHECK_EVERY: Duration = Duration::from_secs(1);

pub(crate) fn spawn(stream: Arc<HostStream>, run: Arc<Run>) {
    let runtime = stream.shared.runtime.clone();
    let node = stream
        .host
        .upgrade()
        .map(|host| host.info().hostname.clone());
    // as a span, so that every line of the task has the id the journal is searched by. Not inside that of the collector whose
    // chart may have started this
    let span = tracing::info_span!(
        parent: None,
        "stream",
        msg_id = msgid::STREAMING_TO_PARENT,
        node = node.as_deref().unwrap_or_default()
    );
    let work = async move {
        let _turn = stream.turn.lock().await;
        let mut task = Task {
            stream: &stream,
            run: &run,
            is_connected: false,
        };
        let reason = tokio::select! {
            biased;
            reason = run.stopped() => reason,
            () = task.keep_working() => HandshakeReason::HOST_CLEANUP,
        };
        stream.retire(&run, reason);
        task.leave(reason);
    };
    runtime.spawn(work.instrument(span));
}

struct Task<'a> {
    stream: &'a Arc<HostStream>,
    run: &'a Arc<Run>,
    /// There is a connection, or one whose end is not told yet.
    is_connected: bool,
}

struct Refused {
    reason: HandshakeReason,
    retry_after: u32,
}

struct Accepted {
    connection: Connection,
    capabilities: Capabilities,
    /// What came with the answer.
    rest: Vec<u8>,
}

impl<'a> Task<'a> {
    fn shared(&self) -> &'a Shared {
        &self.stream.shared
    }

    fn looks(&self, step: Step, reason: HandshakeReason) {
        self.stream.looks(self.run, step, reason);
    }
    /// Ends the connection, if there is one.
    fn leave(&mut self, reason: HandshakeReason) {
        if std::mem::take(&mut self.is_connected) {
            tracing::info!(
                priority = "notice",
                "sender disconnected from parent, reason: {}",
                reason.name()
            );
            self.stream.lost(self.run, reason);
            self.stream.tell_end(reason);
        }
    }

    /// [`Self::work`], again after a bug stopped it.
    async fn keep_working(&mut self) {
        let mut has_failed = false;
        loop {
            let work = async {
                // Here, so that a bug in this is caught too. It has nothing to do the second time.
                if has_failed {
                    self.leave(HandshakeReason::INTERNAL_ERROR);
                }
                // it waits the usual pause before it connects
                self.work().await;
            };
            if unless_panicked(work).await.is_some() {
                return;
            }
            let host = self.stream.host.upgrade();
            tracing::error!(
                host = host.map(|host| host.info().hostname.to_string()),
                "streaming of a host stopped by a bug: connecting again"
            );
            has_failed = true;
        }
    }

    /// Until the host is gone.
    async fn work(&mut self) {
        let delay = self.shared().reconnect_delay();
        let parents = &self.run.parents;
        let preparing = HandshakeReason::PREPARING;
        parents.lock().reset(preparing, delay);
        self.looks(Step::Offline, preparing);
        loop {
            self.wait_for_a_parent().await;
            let Some(host) = self.stream.host.upgrade() else {
                return;
            };
            self.looks(Step::Pending, HandshakeReason::CONNECTING);
            let connected = {
                // names, probes and connections of many hosts at once would starve each other
                let _permit = self.shared().connecting.acquire().await;
                self.connect(&host).await
            };
            let Some((connection, destination)) = connected else {
                continue;
            };
            match self.shake_hands(&host, connection).await {
                Err(refused) => {
                    self.shared().reasons.count(refused.reason);
                    self.looks(Step::Offline, refused.reason);
                    parents.lock().conclude(refused.reason, refused.retry_after);
                }
                Ok(accepted) => {
                    parents.lock().conclude(HandshakeReason::CONNECTED, delay);
                    let reason = self.serve(host, accepted, destination).await;
                    self.leave(reason);
                    parents.lock().lost(reason, delay);
                }
            }
        }
    }

    async fn wait_for_a_parent(&self) {
        loop {
            let next = self
                .run
                .parents
                .lock()
                .next_check(&self.shared().known_parents);
            let Some(next) = next else {
                // all of them are where the host comes from, or on its way here
                self.looks(Step::NoDestination, HandshakeReason::NO_DESTINATION);
                std::future::pending::<()>().await;
                return;
            };
            let next = Instant::from_std(next);
            if next <= Instant::now() {
                return;
            }
            sleep_until(next).await;
        }
    }

    /// Asks all candidates what they have, and connects to the first that takes the connection.
    async fn connect(&self, host: &Arc<Host>) -> Option<(Connection, String)> {
        let shared = self.shared();
        let known = &shared.known_parents;
        let to_ask = self.run.parents.lock().begin(known);
        let asks_nobody = to_ask.is_empty();
        self.looks(Step::Connecting, HandshakeReason::CONNECTING);
        self.probe(host, to_ask).await;

        let ranked = self.run.parents.lock().rank();
        if asks_nobody && ranked.is_empty() {
            // others found out meanwhile that nobody is there
            sleep(shared.waits.seconds(1)).await;
            return None;
        }
        for id in ranked {
            let address = {
                let mut parents = self.run.parents.lock();
                parents.attempt(id);
                parents.address(id)
            };
            let Some(address) = address else {
                continue;
            };
            let attempts = &shared.counters.connection_attempts;
            attempts.fetch_add(1, Ordering::Relaxed);
            match shared.connector.connect(&address, shared.timeout()).await {
                Ok(connection) => {
                    self.run.parents.lock().connected(id);
                    return Some((connection, address.full()));
                }
                Err(error) => {
                    let mut parents = self.run.parents.lock();
                    parents.connect_failed(id, error, known);
                }
            }
        }
        let reason = self.run.parents.lock().reason();
        let reason = reason.unwrap_or(HandshakeReason::NO_DESTINATION);
        shared.reasons.count(reason);
        self.looks(Step::Failed, reason);
        None
    }

    async fn probe(&self, host: &Arc<Host>, candidates: Vec<usize>) {
        let shared = self.shared();
        let localhost = host.hosts.upgrade().and_then(|hosts| hosts.localhost());
        let localhost = localhost.unwrap_or_else(|| host.clone());
        let agent = localhost.info();
        let user_agent = format!("{}/{}", agent.program_name, agent.program_version);
        let (own_id, hops) = (localhost.machine_guid, hops(host, shared));
        let link = self.stream.link.clone();
        let place = Place {
            is_virtual: host.is_virtual(),
            is_before_us: Box::new(move |id| link.path(|path| path.is_before_us(id, own_id, hops))),
        };

        let mut probes = JoinSet::new();
        for id in candidates {
            let Some(address) = self.run.parents.lock().address(id) else {
                continue;
            };
            let connector = shared.connector.clone();
            let guid = host.machine_guid_text.to_string();
            let user_agent = user_agent.clone();
            shared
                .counters
                .info_requests
                .fetch_add(1, Ordering::Relaxed);
            probes.spawn(async move {
                let answer =
                    probe::fetch(&connector, &address, &guid, &user_agent, PROBE_LIMIT).await;
                (id, answer)
            });
        }
        while let Some(done) = probes.join_next().await {
            if let Ok((id, answer)) = done {
                let is_useful = answer.is_ok();
                let mut parents = self.run.parents.lock();
                let is_candidate = parents.answered(id, answer, &place, &shared.known_parents);
                if !(is_useful && is_candidate)
                    && let Some(reason) = parents.reason_of(id)
                {
                    shared.counters.info_failed(reason);
                }
            }
        }
    }

    async fn shake_hands(
        &self,
        host: &Arc<Host>,
        mut connection: Connection,
    ) -> Result<Accepted, Refused> {
        if host.is_localhost
            && let Some(ends) = connection.ends
            && let Some(interface) = system::interface_of(ends.local.ip())
        {
            host.change_labels(|labels| {
                labels.add("_stream_egress_iface", &interface, LabelSource::AUTO);
            });
        }
        let ours = self.our_capabilities(host);
        let request = self.request(host, ours);
        let send = async {
            connection.stream.write_all(request.as_bytes()).await?;
            connection.stream.flush().await
        };
        let Ok(Ok(())) = timeout(HANDSHAKE_LIMIT, send).await else {
            return Err(Refused {
                reason: HandshakeReason::SEND_TIMEOUT,
                retry_after: 60,
            });
        };
        let mut reply = read_reply(&mut connection.stream).await;
        self.stream.count_received(reply.len());
        if reply.is_empty() {
            return Err(Refused {
                reason: HandshakeReason::RECEIVE_TIMEOUT,
                retry_after: 30,
            });
        }
        // the first commands of the parent may have come together with it
        let rest = reply.split_off(end_of_prompt(&reply));
        match parse_reply(&reply) {
            Ok(version) => Ok(Accepted {
                connection,
                capabilities: Capabilities::negotiate(version, ours),
                rest,
            }),
            Err(error) => {
                tracing::warn!(
                    host = &*host.info().hostname,
                    "the parent refused the host: {} ({})",
                    error.message,
                    error.reason.name()
                );
                Err(Refused {
                    reason: error.reason,
                    retry_after: error.retry_after_s,
                })
            }
        }
    }

    fn our_capabilities(&self, host: &Host) -> Capabilities {
        let shared = self.shared();
        let mut disabled = *self.stream.disabled.lock();
        if !shared.settings.stream.compression_enabled {
            disabled |= Capabilities::COMPRESSIONS;
        }
        if !shared.environment.features(host).ml {
            disabled |= Capabilities::ML_MODELS;
        }
        Capabilities::ours(disabled)
    }

    fn request(&self, host: &Host, capabilities: Capabilities) -> String {
        let info = host.info();
        ChildRequest {
            api_key: &self.run.route.api_key,
            hostname: &info.hostname,
            registry_hostname: &info.registry_hostname,
            machine_guid: &host.machine_guid_text,
            update_every: i32::try_from(info.update_every).unwrap_or(1),
            os: &info.os,
            timezone: &info.timezone,
            abbrev_timezone: &info.abbreviated_timezone,
            utc_offset: info.utc_offset,
            hops: hops(host, self.shared()),
            capabilities,
            program_name: &info.program_name,
            program_version: &info.program_version,
        }
        .render(&info.system)
    }

    /// Until the connection ends.
    async fn serve(
        &mut self,
        host: Arc<Host>,
        accepted: Accepted,
        destination: String,
    ) -> HandshakeReason {
        let shared = self.shared();
        let session = Session {
            id: shared.next_session(),
            capabilities: accepted.capabilities,
        };
        let levels = &shared.settings.stream.compression_levels;
        let Ok(encoder) = StreamEncoder::new(session.capabilities, levels) else {
            self.disable_compression(session.capabilities);
            return HandshakeReason::COMPRESSION_FAILED;
        };
        let connection = accepted.connection;
        let facts = Facts {
            hops: hops(&host, shared),
            ends: connection.ends,
            destination,
            tls: connection.tls,
        };
        self.is_connected = self.stream.connected(self.run, session, facts);
        if !self.is_connected {
            // it was stopped, so this task ends at its next pause
            return HandshakeReason::PREPARING;
        }
        tracing::info!(
            host = &*host.info().hostname,
            "streaming to a parent, with {}",
            session.capabilities.names().collect::<Vec<_>>().join(" ")
        );
        self.stream.introduce(&host, session);
        drop(host);
        let mut commands = Commands::new(self.stream.clone(), session);
        let _requests = Requests { shared, session };
        if commands.receive(&accepted.rest).is_err() {
            return HandshakeReason::PARSER_FAILED;
        }
        let (reader, writer) = tokio::io::split(connection.stream);
        let mut wire = Wire::new(self.stream, session, encoder, writer);
        let reason = wire.carry(reader, &mut commands).await;
        if reason == HandshakeReason::COMPRESSION_FAILED {
            self.disable_compression(session.capabilities);
        }
        reason
    }

    fn disable_compression(&self, capabilities: Capabilities) {
        if let Some(used) = CompressionAlgorithm::from_capabilities(capabilities) {
            tracing::error!(
                "compression with {} failed: going on without it",
                used.name()
            );
            *self.stream.disabled.lock() |= used.capability();
        }
    }
}

/// Takes back what a session asked for, also when its task is stopped.
struct Requests<'a> {
    shared: &'a Shared,
    session: Session,
}

impl Drop for Requests<'_> {
    fn drop(&mut self) {
        self.shared.replicator.discard(self.session);
    }
}

/// How many agents the samples have passed when they are at the parent.
fn hops(host: &Host, shared: &Shared) -> i16 {
    let started = shared.environment.agent().started;
    host.status(nd_base::now_s(), started)
        .hops
        .saturating_add(1)
}

/// All that the parent answers, or what came until it closed the connection or the time was over.
async fn read_reply(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut reply = Vec::with_capacity(256);
    let mut until = Instant::now() + HANDSHAKE_LIMIT;
    let mut has_begun = false;
    while reply.len() < REPLY_MAX {
        let mut limited = (&mut *stream).take((REPLY_MAX - reply.len()) as u64);
        match timeout_at(until, limited.read_buf(&mut reply)).await {
            Ok(Ok(length)) if length > 0 => {}
            Ok(_) | Err(_) => break,
        }
        if !std::mem::replace(&mut has_begun, true) {
            until = Instant::now() + REPLY_LIMIT;
        }
        let end = end_of_prompt(&reply);
        if end < reply.len() {
            // the next command follows the version
            break;
        }
        let is_known = match parse_reply(&reply) {
            Ok(_) => true,
            Err(error) => error.reason != HandshakeReason::HANDSHAKE_FAILED,
        };
        if is_known {
            until = until.min(Instant::now() + REPLY_ENDS);
        }
    }
    reply
}

/// The version of an acceptance ends with its last digit; every other reply is one text.
fn end_of_prompt(reply: &[u8]) -> usize {
    const VERSION: &[u8] = b"version=";
    let Some(at) = reply
        .windows(VERSION.len())
        .position(|part| part == VERSION)
    else {
        return reply.len();
    };
    let start = at + VERSION.len();
    let number = reply.get(start..).unwrap_or_default().iter();
    start
        + number
            .take_while(|b| b.is_ascii_digit() || **b == b'-')
            .count()
}

/// The way from the buffer to the socket.
struct Wire<'a> {
    stream: &'a Arc<HostStream>,
    session: Session,
    encoder: Option<StreamEncoder>,
    writer: WriteHalf<Box<dyn Stream>>,
    /// Taken from the buffer, and how much of it is encoded.
    chunk: Chunk,
    encoded: usize,
    /// Ready to be sent: `front` first, from `sent` on.
    front: Vec<u8>,
    sent: usize,
    back: Vec<u8>,
    needs_flush: bool,
}

impl<'a> Wire<'a> {
    fn new(
        stream: &'a Arc<HostStream>,
        session: Session,
        encoder: Option<StreamEncoder>,
        writer: WriteHalf<Box<dyn Stream>>,
    ) -> Self {
        Self {
            stream,
            session,
            encoder,
            writer,
            chunk: Chunk::default(),
            encoded: 0,
            front: Vec::new(),
            sent: 0,
            back: Vec::new(),
            needs_flush: false,
        }
    }

    fn unsent(&self) -> usize {
        (self.chunk.text.len() - self.encoded) + (self.front.len() - self.sent) + self.back.len()
    }
    fn update_unsent(&self) {
        if self.stream.outbox.set_unsent(self.unsent()) {
            self.stream.shared.replicator.resume(self.session);
        }
    }

    /// Encodes some of the text that waits, also while the socket takes nothing: compressed it needs less of the buffer.
    /// False when nothing waits.
    fn encode(&mut self) -> Result<bool, HandshakeReason> {
        if self.encoded == self.chunk.text.len() {
            match self.stream.outbox.take() {
                Some(chunk) => (self.chunk, self.encoded) = (chunk, 0),
                None => return Ok(false),
            }
        }
        let end = (self.encoded + SLICE).min(self.chunk.text.len());
        let slice = self.chunk.text.get(self.encoded..end).unwrap_or_default();
        let before = self.back.len();
        match &mut self.encoder {
            Some(encoder) => encoder
                .encode(slice, &mut self.back)
                .map_err(|_| HandshakeReason::COMPRESSION_FAILED)?,
            None => self.back.extend_from_slice(slice),
        }
        let on_wire = self.back.len() - before;
        self.stream
            .count_traffic(share(self.chunk.by_traffic, on_wire));
        self.encoded = end;
        if self.encoded == self.chunk.text.len() {
            (self.chunk, self.encoded) = (Chunk::default(), 0);
        }
        self.update_unsent();
        Ok(true)
    }

    fn turn_buffers(&mut self) {
        if self.sent == self.front.len() {
            self.front.clear();
            self.sent = 0;
            if self.front.capacity() > KEEP {
                self.front = Vec::new();
            }
            std::mem::swap(&mut self.front, &mut self.back);
        }
    }

    async fn carry(
        &mut self,
        mut reader: ReadHalf<Box<dyn Stream>>,
        commands: &mut Commands,
    ) -> HandshakeReason {
        let mut input = vec![0; 4096];
        let mut checks = interval(CHECK_EVERY);
        checks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // with the time that the machine slept: after a long sleep the parent has given up the connection
        let mut last_sent = since_boot();
        let mut progress = (0, Instant::now());
        let mut has_text = true;
        loop {
            let outbox = &self.stream.outbox;
            if let Some(reason) = outbox.closed(self.session.id) {
                return reason;
            }
            if has_text {
                match self.encode() {
                    Ok(more) => has_text = more,
                    Err(reason) => return reason,
                }
            }
            self.turn_buffers();
            let ready = self.front.get(self.sent..).unwrap_or_default();
            let must_write = !ready.is_empty() || self.needs_flush;
            tokio::select! {
                biased;
                read = reader.read(&mut input) => match read {
                    Ok(0) => return HandshakeReason::CLOSED_BY_REMOTE,
                    Ok(length) => {
                        self.stream.count_received(length);
                        if commands.receive(input.get(..length).unwrap_or_default()).is_err() {
                            return HandshakeReason::PARSER_FAILED;
                        }
                    }
                    Err(error) => return match error.kind() {
                        io::ErrorKind::UnexpectedEof => HandshakeReason::CLOSED_BY_REMOTE,
                        _ => HandshakeReason::SOCKET_READ_FAILED,
                    },
                },
                written = write_or_flush(&mut self.writer, ready), if must_write => match written {
                    Ok(length) => {
                        last_sent = since_boot();
                        self.sent += length;
                        self.needs_flush = length > 0;
                        self.update_unsent();
                    }
                    Err(_) => return HandshakeReason::SOCKET_WRITE_FAILED,
                },
                () = tokio::task::yield_now(), if has_text => {}
                () = outbox.changed(), if !has_text => has_text = true,
                _ = checks.tick() => {
                    if self.unsent() == 0 && !self.needs_flush {
                        last_sent = since_boot();
                    }
                    if let Err(reason) = self.check(since_boot().saturating_sub(last_sent), &mut progress) {
                        return reason;
                    }
                }
            }
        }
    }

    /// `stuck` is for how long there was something to send and the parent took nothing.
    fn check(&self, stuck: Duration, progress: &mut (u32, Instant)) -> Result<(), HandshakeReason> {
        let shared = &self.stream.shared;
        if self.stream.host.strong_count() == 0 {
            return Err(HandshakeReason::HOST_CLEANUP);
        }
        // whatever it asks for: requests that wait for room in the buffer wait for the parent
        if stuck > shared.timeout() {
            return Err(HandshakeReason::TIMEOUT);
        }
        let replicating = self.stream.replication.now.load(Ordering::Relaxed);
        let steps = replication_steps(self.stream);
        if replicating == 0 || steps == 0 || steps != progress.0 {
            *progress = (steps, Instant::now());
        }
        let has_requests = || shared.replicator.has_requests(self.session);
        if progress.1.elapsed() > REPLICATION_LIMIT && !has_requests() {
            tracing::error!("{replicating} charts do not finish replication: connecting again");
            return Err(HandshakeReason::REPLICATION_STALLED);
        }
        Ok(())
    }
}

/// TLS keeps the end of what it encrypted until it is flushed. This does one or the other, so it can be dropped at any time
/// without losing count.
async fn write_or_flush(
    writer: &mut WriteHalf<Box<dyn Stream>>,
    ready: &[u8],
) -> io::Result<usize> {
    if ready.is_empty() {
        return writer.flush().await.map(|()| 0);
    }
    match writer.write(ready).await? {
        0 => Err(io::ErrorKind::WriteZero.into()),
        length => Ok(length),
    }
}

/// Several kinds are compressed together, so the bytes on the wire are shared by the size of the texts.
fn share(texts: ByTraffic, on_wire: usize) -> ByTraffic {
    let all = u128::from(texts.iter().sum::<u64>()).max(1);
    texts.map(|text| (u128::from(text) * on_wire as u128 / all) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_after_the_prompt() {
        let split = |reply: &'static str| reply.split_at(end_of_prompt(reply.as_bytes()));
        let prompt = "Hit me baby, push them over with the version=123";
        assert_eq!(split(prompt), (prompt, ""));
        let more = "Hit me baby, push them over with the version=123NODE_ID 'a'\n";
        assert_eq!(split(more), (prompt, "NODE_ID 'a'\n"));
        assert_eq!(split("something else").1, "");
    }

    #[test]
    fn bytes_are_shared_by_the_kinds_that_wrote_them() {
        assert_eq!(share([300, 100, 0, 0], 40), [30, 10, 0, 0]);
        assert_eq!(share([0; 4], 40), [0; 4]);
    }
}
